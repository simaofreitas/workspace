//! The daemon's state: the store, the live feed every client subscribes to, the gates waiting on a person, and the
//! inbox of each running session. Threads run in `engine`; one agent session runs in `runner`.

use crate::config::Config;
use crate::engine;
use crate::pipeline;
use crate::schema::{
    Actor, ActorKind, Artifact, Event, EventType, NewEvent, Origin, SCHEMA_VERSION, SessionStatus,
    StageState, StageStatus, Thread, ThreadStatus, new_id,
};
use crate::store::Store;
use crate::worktree::{self, Base};
use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, mpsc, oneshot};

pub struct Daemon {
    pub store: Store,
    pub config: Config,
    feed: broadcast::Sender<Event>,
    gates: Mutex<HashMap<String, PendingGate>>,
    inboxes: Mutex<HashMap<String, mpsc::UnboundedSender<Input>>>,
    stopping: Mutex<HashSet<String>>,
    pub target: String,
    pub pipeline: pipeline::Client,
}

/// What a person sends to a running session.
#[derive(Debug)]
pub enum Input {
    Say(String),
    Stop,
}

/// A question waiting for a person: an agent's permission request, or a gate between stages.
pub struct PendingGate {
    pub thread: String,
    /// The asking session; empty for a gate between stages.
    pub session: String,
    /// Each option offered: its id and kind (`allow_once`, `allow_always`, `reject_once`, ...).
    pub options: Vec<(String, String)>,
    pub answer: oneshot::Sender<Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartThread {
    /// What to do, in the person's words. It becomes the prompt and, shortened, the title.
    pub task: String,
    /// A path inside the git repository to work in. Without one the agents work in a scratch folder.
    #[serde(default)]
    pub repo: Option<String>,
    /// Use this agent wherever the thread type says `default`.
    #[serde(default)]
    pub agent: Option<String>,
    /// Where the thread's branch starts: the fetched default branch unless asked otherwise.
    #[serde(default)]
    pub base: Base,
    /// A thread type from the config: `task` (one agent you talk to) unless asked otherwise.
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    /// The piece of work this thread picks up: an issue such as `SOL-1234`, a pull request (`owner/repo#12` or its
    /// link), or a link to a pipeline change, Opportunity, Proposal or Signal. Its brief is read from the pipeline
    /// and given to the agents with the task.
    #[serde(default)]
    pub work: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Shipped {
    pub url: String,
    /// The branch this pull request is stacked on, when it is part of a stack.
    pub stacked_on: Option<String>,
}

impl Daemon {
    pub fn new(config: Config, store: Store) -> Arc<Self> {
        let (feed, _) = broadcast::channel(4096);
        let pipeline = pipeline::Client::new(config.home.clone(), &config.pipeline.url);
        Arc::new(Self {
            pipeline,
            store,
            config,
            feed,
            gates: Mutex::new(HashMap::new()),
            inboxes: Mutex::new(HashMap::new()),
            stopping: Mutex::new(HashSet::new()),
            target: "tgt_localmachine00".into(),
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.feed.subscribe()
    }

    /// Append an event and tell every subscriber.
    pub fn emit(&self, thread: &str, event: NewEvent) -> Result<Event> {
        let event = self.store.append(thread, event)?;
        let _ = self.feed.send(event.clone());
        Ok(event)
    }

    /// Set a session's status and its thread's. `session_status` on the event tells clients why a thread waits:
    /// `idle` is an agent whose turn is over, `waiting` a question for the person.
    pub fn set_status(
        &self,
        thread: &str,
        session: &str,
        thread_status: ThreadStatus,
        status: SessionStatus,
    ) {
        if !session.is_empty() {
            let _ = self.store.update_session(session, |s| s.status = status);
        }
        self.set_thread_status(thread, thread_status, Some(session), json!(status));
    }

    pub fn set_thread_status(
        &self,
        thread: &str,
        status: ThreadStatus,
        session: Option<&str>,
        session_status: serde_json::Value,
    ) {
        let changed = self
            .store
            .get_thread(thread)
            .ok()
            .flatten()
            .is_some_and(|t| t.status != status);
        let _ = self.store.update_thread(thread, |t| t.status = status);
        if changed {
            let mut event = NewEvent::new(EventType::ThreadStatus, Actor::system())
                .data(json!({ "status": status, "session_status": session_status }));
            if let Some(session) = session.filter(|s| !s.is_empty()) {
                event = event.session(session);
            }
            let _ = self.emit(thread, event);
        }
    }

    pub fn set_stage(&self, thread: &str, index: usize, status: StageStatus) {
        let Ok(updated) = self.store.update_thread(thread, |t| {
            if let Some(stage) = t.stages.get_mut(index) {
                stage.status = status;
            }
        }) else {
            return;
        };
        if let Some(stage) = updated.stages.get(index) {
            let _ = self.emit(
                thread,
                NewEvent::new(EventType::StageStatus, Actor::system())
                    .summary(format!(
                        "{} {}",
                        stage.name,
                        json!(status).as_str().unwrap_or("")
                    ))
                    .data(json!({ "stage": stage.name, "index": index, "status": status })),
            );
        }
    }

    /// Start a thread of the given type and run it in the background.
    pub fn start_thread(self: &Arc<Self>, request: StartThread) -> Result<Thread> {
        let work = request
            .work
            .as_deref()
            .map(str::trim)
            .filter(|w| !w.is_empty())
            .map(str::to_string);
        let task = match (&work, request.task.trim()) {
            (_, task) if !task.is_empty() => task.to_string(),
            (Some(work), _) => format!("Pick up {work}: do what its brief asks."),
            (None, _) => bail!("say what the agents should do"),
        };
        let kind = request.kind.clone().unwrap_or_else(|| "task".into());
        let plan = self
            .config
            .threads
            .get(&kind)
            .with_context(|| {
                let known: Vec<_> = self.config.threads.keys().cloned().collect();
                format!(
                    "no thread type called {kind}; there are {}",
                    known.join(", ")
                )
            })?
            .clone();
        let default_agent = request
            .agent
            .clone()
            .unwrap_or_else(|| self.config.default_agent.clone());
        for stage in &plan.stages {
            for (role, spec) in &stage.roles {
                let agent = engine::agent_for(&spec.config().agent, &default_agent);
                if !self.config.agents.contains_key(&agent) {
                    bail!("role {role} in {kind} needs agent {agent}, which isn't in the config");
                }
            }
        }

        let now = Utc::now();
        let mut thread = Thread {
            schema_version: SCHEMA_VERSION,
            id: new_id("thr"),
            kind: kind.clone(),
            title: title_of(&task),
            owner: self.config.owner.clone(),
            origin: work
                .as_deref()
                .map_or_else(Origin::manual, pipeline::origin_of),
            status: ThreadStatus::Queued,
            repo: None,
            branch: None,
            base_sha: None,
            base_ref: None,
            stages: plan
                .stages
                .iter()
                .map(|s| StageState {
                    name: s.name.clone(),
                    status: StageStatus::Pending,
                })
                .collect(),
            sessions: vec![],
            watches: vec![],
            seq: 0,
            created_at: now,
            updated_at: now,
        };
        if let Some(path) = &request.repo {
            let root = worktree::repo_root(Path::new(path))?;
            let (sha, from) = worktree::resolve_base(&root, &request.base)?;
            let branch = format!("wb/{}", thread.id);
            worktree::set_branch(&root, &branch, &sha)?;
            thread.repo = Some(root.to_string_lossy().into());
            thread.branch = Some(branch);
            thread.base_sha = Some(sha);
            thread.base_ref = Some(from);
        }
        if !thread.origin.reference.is_empty() {
            thread.watches.push(thread.origin.reference.clone());
        }
        self.store.put_thread(&thread)?;
        self.emit(
            &thread.id,
            NewEvent::new(EventType::ThreadCreated, Actor::person(&thread.owner))
                .summary(&thread.title)
                .data(json!({ "task": task, "type": kind, "base": thread.base_ref, "work": work })),
        )?;
        let daemon = self.clone();
        let id = thread.id.clone();
        let brief_on_start = self.config.pipeline.brief_on_start;
        tokio::spawn(async move {
            let task = match work.filter(|_| brief_on_start) {
                Some(work) => daemon.with_brief(&id, &work, task).await,
                None => task,
            };
            engine::run(daemon, id, plan, task, default_agent).await
        });
        Ok(thread)
    }

    /// Read the work's brief from the pipeline and keep it on the thread as a `brief` artifact, which every session's
    /// prompt opens with. When the pipeline can't be read the thread goes on with the task alone, and the feed says
    /// why.
    async fn with_brief(&self, thread: &str, work: &str, task: String) -> String {
        let read = tokio::time::timeout(
            std::time::Duration::from_secs(45),
            self.pipeline.work_brief(Some(work)),
        )
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("the pipeline took longer than 45 seconds")));
        let brief = match read {
            Ok(brief) => brief,
            Err(error) => {
                let _ = self.emit(
                    thread,
                    NewEvent::new(EventType::IntegrationEvent, Actor::system())
                        .summary(format!("Couldn't read the brief for {work}: {error:#}"))
                        .data(json!({ "source": "pipeline", "kind": "brief", "ref": work, "state": "failed" })),
                );
                return task;
            }
        };
        if let Err(error) = self.keep_brief(thread, work, &brief) {
            tracing::warn!("keeping the brief failed: {error:#}");
        }
        task
    }

    fn keep_brief(&self, thread: &str, work: &str, brief: &serde_json::Value) -> Result<Artifact> {
        let title = pipeline::brief_title(brief).unwrap_or_else(|| work.to_string());
        let artifact = Artifact {
            schema_version: SCHEMA_VERSION,
            id: new_id("art"),
            thread: thread.into(),
            produced_by: "pipeline".into(),
            stage: String::new(),
            role: "pipeline".into(),
            kind: "brief".into(),
            title: title.clone(),
            body: serde_json::to_string_pretty(brief)?,
            created_at: Utc::now(),
        };
        self.store.put_artifact(&artifact)?;
        let generic = format!("Pick up {work}: do what its brief asks.");
        self.store.update_thread(thread, |t| {
            if t.title == title_of(&generic) {
                t.title = title_of(&title);
            }
        })?;
        self.emit(
            thread,
            NewEvent::new(
                EventType::ArtifactCreated,
                Actor {
                    kind: ActorKind::Integration,
                    id: "pipeline".into(),
                },
            )
            .summary(format!("brief: {title}"))
            .data(json!({ "artifact": artifact.id, "kind": "brief", "role": "pipeline" })),
        )?;
        Ok(artifact)
    }

    pub fn register_inbox(&self, session: &str) -> mpsc::UnboundedReceiver<Input> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.inboxes.lock().unwrap().insert(session.into(), tx);
        rx
    }

    /// Record how a session ended.
    pub fn finish_session(&self, thread: &str, session: &str, outcome: &Result<String>) {
        self.inboxes.lock().unwrap().remove(session);
        self.cancel_gates(session);
        let (status, reason) = match outcome {
            Ok(reason) if reason == "stopped" => (SessionStatus::Stopped, reason.clone()),
            Ok(reason) => (SessionStatus::Done, reason.clone()),
            Err(error) => (SessionStatus::Failed, format!("{error:#}")),
        };
        let _ = self.store.update_session(session, |s| {
            s.status = status;
            s.stop_reason = Some(reason.clone());
            s.ended_at = Some(Utc::now());
        });
        let _ = self.emit(
            thread,
            NewEvent::new(EventType::SessionEnded, Actor::system())
                .session(session)
                .summary(&reason)
                .data(json!({ "status": status })),
        );
    }

    /// Send a person's message to one of the thread's running sessions: the one with `role`, or the newest.
    pub fn say(&self, thread: &str, role: Option<&str>, text: &str) -> Result<()> {
        let session = self.live_session(thread, role)?;
        self.emit(
            thread,
            NewEvent::new(EventType::UserMessage, Actor::person(&self.config.owner))
                .session(&session)
                .data(json!({ "text": text })),
        )?;
        self.send(&session, Input::Say(text.into()))
    }

    /// Stop every running session of the thread, and the stages after them.
    pub fn stop(&self, thread: &str) -> Result<()> {
        self.stopping.lock().unwrap().insert(thread.into());
        for session in self.live_sessions(thread)? {
            let _ = self.send(&session, Input::Stop);
        }
        self.gates.lock().unwrap().retain(|_, g| g.thread != thread);
        Ok(())
    }

    pub fn is_stopping(&self, thread: &str) -> bool {
        self.stopping.lock().unwrap().contains(thread)
    }

    fn send(&self, session: &str, input: Input) -> Result<()> {
        let inboxes = self.inboxes.lock().unwrap();
        let inbox = inboxes.get(session).context("that session has ended")?;
        inbox.send(input).ok().context("that session has ended")
    }

    fn live_sessions(&self, thread: &str) -> Result<Vec<String>> {
        let sessions = self.store.sessions_of(thread)?;
        let inboxes = self.inboxes.lock().unwrap();
        Ok(sessions
            .into_iter()
            .map(|s| s.id)
            .filter(|id| inboxes.contains_key(id))
            .collect())
    }

    fn live_session(&self, thread: &str, role: Option<&str>) -> Result<String> {
        let sessions = self.store.sessions_of(thread)?;
        let inboxes = self.inboxes.lock().unwrap();
        sessions
            .into_iter()
            .rev()
            .filter(|s| role.is_none_or(|r| s.role == r))
            .map(|s| s.id)
            .find(|id| inboxes.contains_key(id))
            .with_context(|| match role {
                Some(role) => format!("{thread} has no running {role}"),
                None => format!("{thread} has no running session"),
            })
    }

    /// Drop a session's open questions, which answers each with "cancelled".
    pub fn cancel_gates(&self, session: &str) {
        self.gates
            .lock()
            .unwrap()
            .retain(|_, gate| gate.session != session);
    }

    pub fn open_gate(&self, gate: String, pending: PendingGate) {
        self.gates.lock().unwrap().insert(gate, pending);
    }

    /// Ask the person to approve a stage before the thread goes on. Resolves to whether they did.
    pub async fn stage_gate(&self, thread: &str, stage: &str, question: &str) -> bool {
        let gate = new_id("gat");
        let (tx, rx) = oneshot::channel();
        self.open_gate(
            gate.clone(),
            PendingGate {
                thread: thread.into(),
                session: String::new(),
                options: vec![
                    ("approve".into(), "allow_once".into()),
                    ("reject".into(), "reject_once".into()),
                ],
                answer: tx,
            },
        );
        let _ = self.emit(
            thread,
            NewEvent::new(EventType::GateOpened, Actor::system())
                .summary(question)
                .data(json!({
                    "gate": gate,
                    "stage": stage,
                    "options": [
                        { "id": "approve", "name": "Approve", "kind": "allow_once" },
                        { "id": "reject", "name": "Reject", "kind": "reject_once" },
                    ],
                })),
        );
        self.set_thread_status(thread, ThreadStatus::Waiting, None, json!("gate"));
        matches!(rx.await, Ok(Some(option)) if option == "approve")
    }

    /// Answer a question: `allow`, `always`, `deny`, or one of the option ids offered.
    pub fn decide(&self, gate: &str, choice: &str) -> Result<()> {
        let pending = self
            .gates
            .lock()
            .unwrap()
            .remove(gate)
            .with_context(|| format!("no open gate {gate}"))?;
        let pick = |kinds: &[&str]| {
            kinds.iter().find_map(|kind| {
                pending
                    .options
                    .iter()
                    .find(|(_, k)| k == kind)
                    .map(|(id, _)| id.clone())
            })
        };
        let option = match choice {
            "allow" | "approve" | "yes" => pick(&["allow_once", "allow_always"]),
            "always" => pick(&["allow_always", "allow_once"]),
            "deny" | "reject" | "no" => pick(&["reject_once", "reject_always"]),
            id => pending
                .options
                .iter()
                .find(|(option, _)| option == id)
                .map(|(option, _)| option.clone()),
        };
        let (thread, session) = (pending.thread.clone(), pending.session.clone());
        let _ = pending.answer.send(option.clone());
        self.set_status(
            &thread,
            &session,
            ThreadStatus::Running,
            SessionStatus::Working,
        );
        let mut event = NewEvent::new(EventType::GateDecided, Actor::person(&self.config.owner))
            .summary(choice)
            .data(json!({ "gate": gate, "option": option }));
        if !session.is_empty() {
            event = event.session(&session);
        }
        self.emit(&thread, event)?;
        Ok(())
    }

    /// Publish an artifact from a session, for the sessions after it to read.
    pub fn publish(&self, session: &str, kind: &str, title: &str, body: &str) -> Result<Artifact> {
        let s = self
            .store
            .get_session(session)?
            .with_context(|| format!("no session {session}"))?;
        let artifact = Artifact {
            schema_version: SCHEMA_VERSION,
            id: new_id("art"),
            thread: s.thread.clone(),
            produced_by: s.id.clone(),
            stage: s.stage.clone(),
            role: s.role.clone(),
            kind: kind.into(),
            title: title.into(),
            body: body.into(),
            created_at: Utc::now(),
        };
        self.store.put_artifact(&artifact)?;
        self.emit(
            &s.thread,
            NewEvent::new(EventType::ArtifactCreated, Actor::session(&s.id))
                .session(&s.id)
                .summary(format!("{}: {}", artifact.kind, artifact.title))
                .data(json!({ "artifact": artifact.id, "kind": artifact.kind, "role": artifact.role })),
        )?;
        Ok(artifact)
    }

    /// The thread's artifacts a session may read: all of them, except those of the sessions it is blind to.
    pub fn visible_artifacts(&self, session: &str) -> Result<Vec<Artifact>> {
        let s = self
            .store
            .get_session(session)?
            .with_context(|| format!("no session {session}"))?;
        Ok(self
            .store
            .artifacts_of(&s.thread)?
            .into_iter()
            .filter(|a| !s.blind_to.contains(&a.produced_by))
            .collect())
    }

    /// Open the thread's pull request: a draft against the default branch, or, when the thread started on another
    /// branch, a pull request stacked on that branch's with `gh stack link`.
    pub fn ship(&self, thread_id: &str, ready: bool) -> Result<Shipped> {
        let thread = self
            .store
            .get_thread(thread_id)?
            .with_context(|| format!("no thread {thread_id}"))?;
        let (Some(repo), Some(branch)) = (thread.repo.clone(), thread.branch.clone()) else {
            bail!("{thread_id} didn't run in a repository, so there's nothing to ship");
        };
        let repo = PathBuf::from(repo);
        // Work the agents left uncommitted counts too, a running session's included.
        let merge = self.config.worktrees().join(thread_id).join("_merge");
        for session in self.store.sessions_of(thread_id)? {
            if let Some(tree) = &session.worktree {
                let path = Path::new(&tree.path);
                if path.exists() {
                    worktree::commit_all(
                        path,
                        &format!("{}: {} work", session.stage, session.role),
                    )?;
                    worktree::integrate(&repo, &branch, &tree.branch, &merge)?;
                }
            }
        }
        if Some(worktree::branch_head(&repo, &branch)?) == thread.base_sha {
            bail!("{thread_id} has no commits yet");
        }
        let trunk = worktree::trunk(&repo)
            .context("the repository has no origin remote to open a pull request on")?;
        let stacked_on = thread
            .base_ref
            .as_deref()
            .map(|r| r.strip_prefix("origin/").unwrap_or(r))
            .filter(|r| *r != trunk && *r != "HEAD")
            .map(str::to_string);
        let body = self.pr_body(&thread)?;
        let output = match &stacked_on {
            Some(below) => {
                let mut args = vec![
                    "stack",
                    "link",
                    "--base",
                    trunk.as_str(),
                    below.as_str(),
                    branch.as_str(),
                ];
                if ready {
                    args.push("--open");
                }
                let out = self.gh(&repo, &args)?;
                // `link` titles the new pull request itself; give it the thread's title and story.
                let _ = self.gh(
                    &repo,
                    &[
                        "pr",
                        "edit",
                        &branch,
                        "--title",
                        &thread.title,
                        "--body",
                        &body,
                    ],
                );
                out
            }
            None => {
                worktree::push(&repo, &branch)?;
                let mut args = vec![
                    "pr",
                    "create",
                    "--base",
                    trunk.as_str(),
                    "--head",
                    branch.as_str(),
                    "--title",
                    &thread.title,
                    "--body",
                    &body,
                ];
                if !ready {
                    args.push("--draft");
                }
                self.gh(&repo, &args)?
            }
        };
        let url = output
            .split_whitespace()
            .rev()
            .find(|w| w.starts_with("https://"))
            .map(str::to_string)
            .with_context(|| format!("gh didn't print a pull request link: {output}"))?;
        self.store.update_thread(thread_id, |t| {
            if !t.watches.contains(&url) {
                t.watches.push(url.clone());
            }
        })?;
        self.emit(
            thread_id,
            NewEvent::new(EventType::ThreadShipped, Actor::person(&self.config.owner))
                .summary(match &stacked_on {
                    Some(below) => format!("{url} (stacked on {below})"),
                    None => url.clone(),
                })
                .data(json!({ "url": url, "stacked_on": stacked_on, "branch": branch })),
        )?;
        Ok(Shipped { url, stacked_on })
    }

    fn pr_body(&self, thread: &Thread) -> Result<String> {
        let task = self
            .store
            .events_after(&thread.id, 0, 1)?
            .first()
            .and_then(|e| e.data["task"].as_str().map(str::to_string))
            .unwrap_or_default();
        let mut body = format!("{task}\n");
        let artifacts = self.store.artifacts_of(&thread.id)?;
        if !artifacts.is_empty() {
            body.push_str("\n### From the agents\n");
            for a in artifacts {
                body.push_str(&format!(
                    "\n<details><summary>{} · {} ({})</summary>\n\n{}\n\n</details>\n",
                    a.kind, a.title, a.role, a.body
                ));
            }
        }
        body.push_str(&format!(
            "\n---\nOpened with `wb` from thread `{}`.\n",
            thread.id
        ));
        Ok(body)
    }

    fn gh(&self, repo: &Path, args: &[&str]) -> Result<String> {
        let out = Command::new(&self.config.gh)
            .current_dir(repo)
            .args(args)
            .output()
            .with_context(|| format!("running {}; is the GitHub CLI installed?", self.config.gh))?;
        if !out.status.success() {
            bail!(
                "gh {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Sessions die with the daemon, so threads it left running are marked stopped when it starts again.
    pub fn recover(&self) -> Result<usize> {
        let mut stopped = 0;
        for thread in self.store.list_threads(10_000)? {
            if !matches!(
                thread.status,
                ThreadStatus::Queued | ThreadStatus::Running | ThreadStatus::Waiting
            ) {
                continue;
            }
            for session in self.store.sessions_of(&thread.id)? {
                if matches!(
                    session.status,
                    SessionStatus::Done | SessionStatus::Failed | SessionStatus::Stopped
                ) {
                    continue;
                }
                self.finish_session(&thread.id, &session.id, &Ok("stopped".into()));
            }
            self.set_thread_status(
                &thread.id,
                ThreadStatus::Stopped,
                None,
                json!("daemon restarted"),
            );
            stopped += 1;
        }
        Ok(stopped)
    }

    pub fn home(&self) -> PathBuf {
        self.config.home.clone()
    }
}

/// The first line of a task, cut to a length that fits a list.
fn title_of(task: &str) -> String {
    let line = task
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    if line.chars().count() <= 72 {
        line.to_string()
    } else {
        format!("{}…", line.chars().take(71).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_the_first_line_cut_short() {
        assert_eq!(title_of("\n  Fix the sort  \nmore"), "Fix the sort");
        assert_eq!(title_of(&"x".repeat(100)).chars().count(), 72);
    }
}
