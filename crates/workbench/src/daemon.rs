//! The daemon's state: the store, the live feed every client subscribes to, the permission requests waiting on a
//! person, and the inbox of each running session.

use crate::config::Config;
use crate::runner;
use crate::schema::{
    Actor, Agent, AgentKind, Billing, Event, EventType, NewEvent, Origin, SCHEMA_VERSION, Session,
    SessionStatus, Thread, ThreadStatus, new_id,
};
use crate::store::Store;
use crate::worktree;
use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, mpsc, oneshot};

/// The only role in a one-agent thread, until thread types come from config.
pub const DEFAULT_ROLE: &str = "agent";
pub const DEFAULT_STAGE: &str = "work";

pub struct Daemon {
    pub store: Store,
    pub config: Config,
    feed: broadcast::Sender<Event>,
    gates: Mutex<HashMap<String, PendingGate>>,
    inboxes: Mutex<HashMap<String, mpsc::UnboundedSender<Input>>>,
    pub target: String,
}

/// What a person sends to a running session.
#[derive(Debug)]
pub enum Input {
    Say(String),
    Stop,
}

/// A permission request from an agent, waiting for a person's answer.
pub struct PendingGate {
    pub thread: String,
    pub session: String,
    /// Each option the agent offered: its id and kind (`allow_once`, `allow_always`, `reject_once`, ...).
    pub options: Vec<(String, String)>,
    pub answer: oneshot::Sender<Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartThread {
    /// What to do, in the person's words. It becomes the first prompt and, shortened, the title.
    pub task: String,
    /// A path inside the git repository to work in. Without one the agent works in a scratch folder.
    #[serde(default)]
    pub repo: Option<String>,
    /// An agent name from the config, such as `claude`, `codex` or `agy`.
    #[serde(default)]
    pub agent: Option<String>,
    /// Where the worktree starts: the fetched default branch unless asked otherwise.
    #[serde(default)]
    pub base: worktree::Base,
}

impl Daemon {
    pub fn new(config: Config, store: Store) -> Arc<Self> {
        let (feed, _) = broadcast::channel(1024);
        Arc::new(Self {
            store,
            config,
            feed,
            gates: Mutex::new(HashMap::new()),
            inboxes: Mutex::new(HashMap::new()),
            target: "tgt_localmachine00".into(),
        })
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
                self.store.update_session(&session.id, |s| {
                    s.status = SessionStatus::Stopped;
                    s.stop_reason = Some("daemon restarted".into());
                    s.ended_at = Some(Utc::now());
                })?;
                self.emit(
                    &thread.id,
                    NewEvent::new(EventType::SessionEnded, Actor::system())
                        .session(&session.id)
                        .summary("daemon restarted")
                        .data(json!({ "status": SessionStatus::Stopped })),
                )?;
                self.set_status(
                    &thread.id,
                    &session.id,
                    ThreadStatus::Stopped,
                    SessionStatus::Stopped,
                );
            }
            stopped += 1;
        }
        Ok(stopped)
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

    pub fn set_status(
        &self,
        thread: &str,
        session: &str,
        thread_status: ThreadStatus,
        status: SessionStatus,
    ) {
        let changed = self
            .store
            .get_thread(thread)
            .ok()
            .flatten()
            .is_some_and(|t| t.status != thread_status);
        let _ = self.store.update_session(session, |s| s.status = status);
        let _ = self
            .store
            .update_thread(thread, |t| t.status = thread_status);
        if changed {
            let _ = self.emit(
                thread,
                NewEvent::new(EventType::ThreadStatus, Actor::system())
                    .session(session)
                    .data(json!({ "status": thread_status, "session_status": status })),
            );
        }
    }

    /// Start a thread with one agent session working on the task.
    pub fn start_thread(self: &Arc<Self>, request: StartThread) -> Result<Thread> {
        let agent_name = request
            .agent
            .clone()
            .unwrap_or_else(|| self.config.default_agent.clone());
        let command = self
            .config
            .agents
            .get(&agent_name)
            .with_context(|| format!("no agent called {agent_name} in the config"))?
            .clone();
        let kind = AgentKind::parse(&agent_name).unwrap_or(AgentKind::Custom);
        if request.task.trim().is_empty() {
            bail!("say what the agent should do");
        }

        let now = Utc::now();
        let mut thread = Thread {
            schema_version: SCHEMA_VERSION,
            id: new_id("thr"),
            kind: "task".into(),
            title: title_of(&request.task),
            owner: self.config.owner.clone(),
            origin: Origin::manual(),
            status: ThreadStatus::Queued,
            repo: None,
            branch: None,
            base_sha: None,
            sessions: vec![],
            watches: vec![],
            seq: 0,
            created_at: now,
            updated_at: now,
        };
        let session_id = new_id("ses");
        let mut base_name = None;
        let (cwd, tree) = match &request.repo {
            Some(path) => {
                let root = worktree::repo_root(Path::new(path))?;
                let (sha, from) = worktree::resolve_base(&root, &request.base)?;
                base_name = Some(from);
                let branch = format!("wb/{}", thread.id);
                let place = self.config.worktrees().join(&thread.id).join(DEFAULT_ROLE);
                let tree =
                    worktree::create(&root, &place, &format!("{branch}/{DEFAULT_ROLE}"), &sha)?;
                thread.repo = Some(root.to_string_lossy().into());
                thread.branch = Some(branch);
                thread.base_sha = Some(sha);
                (place, Some(tree))
            }
            None => {
                let place = self.config.scratch().join(&thread.id);
                std::fs::create_dir_all(&place)?;
                (place, None)
            }
        };
        thread.sessions.push(session_id.clone());
        self.store.put_thread(&thread)?;
        self.emit(
            &thread.id,
            NewEvent::new(EventType::ThreadCreated, Actor::person(&thread.owner))
                .summary(&thread.title)
                .data(json!({ "task": request.task })),
        )?;

        let session = Session {
            schema_version: SCHEMA_VERSION,
            id: session_id.clone(),
            thread: thread.id.clone(),
            stage: DEFAULT_STAGE.into(),
            role: DEFAULT_ROLE.into(),
            agent: Agent {
                kind,
                model: String::new(),
                billing: Billing::Subscription,
            },
            target: self.target.clone(),
            status: SessionStatus::Starting,
            worktree: tree,
            acp_session: None,
            stop_reason: None,
            started_at: now,
            ended_at: None,
        };
        self.store.put_session(&session)?;
        self.emit(
            &thread.id,
            NewEvent::new(EventType::SessionStarted, Actor::system())
                .session(&session_id)
                .summary(match &base_name {
                    Some(from) => format!("{} started from {from} in {}", kind.label(), cwd.display()),
                    None => format!("{} started in {}", kind.label(), cwd.display()),
                })
                .data(json!({ "agent": agent_name, "role": DEFAULT_ROLE, "cwd": cwd, "base": base_name })),
        )?;

        let (tx, rx) = mpsc::unbounded_channel();
        self.inboxes.lock().unwrap().insert(session_id.clone(), tx);
        let daemon = self.clone();
        let (thread_id, task) = (thread.id.clone(), request.task.clone());
        tokio::spawn(async move {
            let outcome = runner::run(
                daemon.clone(),
                &thread_id,
                &session_id,
                &command,
                &cwd,
                &task,
                rx,
            )
            .await;
            daemon.finish(&thread_id, &session_id, outcome);
        });
        Ok(self
            .store
            .get_thread(&thread.id)?
            .expect("thread just written"))
    }

    fn finish(&self, thread: &str, session: &str, outcome: Result<String>) {
        self.inboxes.lock().unwrap().remove(session);
        self.cancel_gates(session);
        let (status, thread_status, reason) = match &outcome {
            Ok(reason) if reason == "stopped" => (
                SessionStatus::Stopped,
                ThreadStatus::Stopped,
                reason.clone(),
            ),
            Ok(reason) => (SessionStatus::Done, ThreadStatus::Done, reason.clone()),
            Err(error) => (
                SessionStatus::Failed,
                ThreadStatus::Failed,
                format!("{error:#}"),
            ),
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
        self.set_status(thread, session, thread_status, status);
    }

    /// Send a person's message to the thread's running session.
    pub fn say(&self, thread: &str, text: &str) -> Result<()> {
        let session = self.live_session(thread)?;
        self.emit(
            thread,
            NewEvent::new(EventType::UserMessage, Actor::person(&self.config.owner))
                .session(&session)
                .data(json!({ "text": text })),
        )?;
        self.send(&session, Input::Say(text.into()))
    }

    pub fn stop(&self, thread: &str) -> Result<()> {
        let session = self.live_session(thread)?;
        self.send(&session, Input::Stop)
    }

    fn send(&self, session: &str, input: Input) -> Result<()> {
        let inboxes = self.inboxes.lock().unwrap();
        let inbox = inboxes.get(session).context("that session has ended")?;
        inbox.send(input).ok().context("that session has ended")
    }

    fn live_session(&self, thread: &str) -> Result<String> {
        let sessions = self.store.sessions_of(thread)?;
        let inboxes = self.inboxes.lock().unwrap();
        sessions
            .into_iter()
            .rev()
            .map(|s| s.id)
            .find(|id| inboxes.contains_key(id))
            .with_context(|| format!("{thread} has no running session"))
    }

    /// Drop a session's open permission requests, which answers each with "cancelled".
    pub fn cancel_gates(&self, session: &str) {
        self.gates
            .lock()
            .unwrap()
            .retain(|_, gate| gate.session != session);
    }

    pub fn open_gate(&self, gate: String, pending: PendingGate) {
        self.gates.lock().unwrap().insert(gate, pending);
    }

    /// Answer a permission request: `allow`, `deny`, or one of the option ids the agent offered.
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
            "allow" => pick(&["allow_once", "allow_always"]),
            "always" => pick(&["allow_always", "allow_once"]),
            "deny" => pick(&["reject_once", "reject_always"]),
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
        self.emit(
            &thread,
            NewEvent::new(EventType::GateDecided, Actor::person(&self.config.owner))
                .session(&session)
                .summary(choice)
                .data(json!({ "gate": gate, "option": option })),
        )?;
        Ok(())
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
