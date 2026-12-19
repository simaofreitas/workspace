//! One agent session over ACP: start the agent in its worktree with the workbench MCP server, send the prompt, turn
//! its updates into events, and put its permission requests to a person. After a turn the session either ends (one-turn
//! roles) or waits for the person's next message or a stop.

use crate::daemon::{Daemon, Input, PendingGate};
use crate::schema::{Actor, EventType, NewEvent, SessionStatus, ThreadStatus, new_id};
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    CancelNotification, ContentBlock, InitializeRequest, McpServer, McpServerStdio,
    NewSessionRequest, PromptRequest, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, SelectedPermissionOutcome, SessionNotification, SessionUpdate,
    TextContent, ToolCallStatus,
};
use agent_client_protocol::{AcpAgent, AcpAgentConfig, Agent, Client};
use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

/// Text this long or longer, or ending a paragraph, is filed as one event rather than held for more.
const FLUSH_AT: usize = 600;

/// Starts the agent with `sh` so it runs in the worktree and never sees `ANTHROPIC_API_KEY`: with that set, Claude
/// Code bills the API instead of the person's plan.
const LAUNCH: &str = "unset ANTHROPIC_API_KEY; cd \"$1\" || exit 1; shift; exec \"$@\"";

/// How a session runs.
#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    /// End the session when the agent's first turn ends, unless a person's message is waiting. Otherwise it stays open
    /// for `wb say` until stopped.
    pub one_turn: bool,
    /// Answer permission requests with "allow once" without asking.
    pub auto_allow: bool,
    /// The workbench MCP server to give the agent, for publishing and reading artifacts.
    pub mcp: Option<McpLaunch>,
}

#[derive(Debug, Clone)]
pub struct McpLaunch {
    pub command: PathBuf,
    pub args: Vec<String>,
}

/// Run the session until the agent's process ends, its one turn ends, or a person stops it. Returns the last stop
/// reason, or `stopped`.
#[allow(clippy::too_many_arguments)]
pub async fn run(
    daemon: Arc<Daemon>,
    thread: &str,
    session: &str,
    command: &str,
    cwd: &Path,
    prompt: &str,
    mut inbox: mpsc::UnboundedReceiver<Input>,
    options: RunOptions,
) -> Result<String> {
    let words = shell_words(command)?;
    let agent = AcpAgent::new(
        AcpAgentConfig::new("sh")
            .arg("-c")
            .arg(LAUNCH)
            .arg("wb-agent")
            .arg(cwd.to_string_lossy())
            .args(words),
    );
    let recorder = Recorder {
        daemon: daemon.clone(),
        thread: thread.into(),
        session: session.into(),
        text: Arc::new(Mutex::new(Pending::default())),
        tools: Arc::default(),
        cwd: cwd.to_path_buf(),
        auto_allow: options.auto_allow,
    };
    let mcp_servers: Vec<McpServer> = options
        .mcp
        .iter()
        .map(|m| {
            McpServer::Stdio(
                McpServerStdio::new("workbench", m.command.clone()).args(m.args.clone()),
            )
        })
        .collect();
    let one_turn = options.one_turn;

    let on_update = recorder.clone();
    let on_permission = recorder.clone();
    let prompt = prompt.to_string();
    let cwd = cwd.to_path_buf();
    // Set when a person stops the session, so the agent's exit after its input closes doesn't count as a failure.
    let stopping = Arc::new(AtomicBool::new(false));
    let stop_flag = stopping.clone();
    let result = Client
        .v1()
        .name("workbench")
        .on_receive_notification(
            async move |note: SessionNotification, _cx| {
                on_update.update(note.update);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, cx| {
                if on_permission.auto_allow
                    && let Some(option) = on_permission.allow_once(&request)
                {
                    return responder.respond(RequestPermissionResponse::new(
                        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option)),
                    ));
                }
                let (tx, rx) = oneshot::channel();
                on_permission.open_gate(&request, tx);
                cx.spawn(async move {
                    let outcome = match rx.await.ok().flatten() {
                        Some(option) => RequestPermissionOutcome::Selected(
                            SelectedPermissionOutcome::new(option),
                        ),
                        None => RequestPermissionOutcome::Cancelled,
                    };
                    responder.respond(RequestPermissionResponse::new(outcome))
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(agent, async move |cx: ConnectionTo<Agent>| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let created = cx
                .send_request(NewSessionRequest::new(cwd).mcp_servers(mcp_servers))
                .block_task()
                .await?;
            let acp_session = created.session_id;
            let _ = recorder
                .daemon
                .store
                .update_session(&recorder.session, |s| {
                    s.acp_session = Some(acp_session.to_string());
                });

            let mut next = Some(prompt);
            let mut last = String::from("end_turn");
            while let Some(message) = next.take() {
                recorder.status(ThreadStatus::Running, SessionStatus::Working);
                let prompt = cx
                    .send_request(PromptRequest::new(
                        acp_session.clone(),
                        vec![ContentBlock::Text(TextContent::new(message))],
                    ))
                    .block_task();
                tokio::pin!(prompt);
                let response = loop {
                    tokio::select! {
                        response = &mut prompt => break response,
                        input = inbox.recv() => match input {
                            Some(Input::Stop) | None => {
                                stop_flag.store(true, Ordering::SeqCst);
                                recorder.daemon.cancel_gates(&recorder.session);
                                cx.send_notification(CancelNotification::new(acp_session.clone()))?;
                                recorder.flush();
                                return Ok("stopped".to_string());
                            }
                            Some(Input::Say(text)) => next = Some(text),
                        },
                    }
                };
                recorder.flush();
                last = stop_reason(&response?.stop_reason);
                if next.is_some() {
                    continue;
                }
                if one_turn {
                    if let Ok(Input::Say(text)) = inbox.try_recv() {
                        next = Some(text);
                        continue;
                    }
                    break;
                }
                recorder.status(ThreadStatus::Waiting, SessionStatus::Idle);
                next = match inbox.recv().await {
                    Some(Input::Say(text)) => Some(text),
                    Some(Input::Stop) | None => {
                        stop_flag.store(true, Ordering::SeqCst);
                        return Ok("stopped".to_string());
                    }
                };
            }
            Ok(last)
        })
        .await;
    match result {
        Err(_) if stopping.load(Ordering::SeqCst) => Ok("stopped".to_string()),
        other => other.map_err(|error| anyhow!("{error}")),
    }
}

#[derive(Default)]
struct Pending {
    message: String,
    thought: String,
}

/// Files a session's updates as events, holding streamed text until it makes a readable piece.
#[derive(Clone)]
struct Recorder {
    daemon: Arc<Daemon>,
    thread: String,
    session: String,
    text: Arc<Mutex<Pending>>,
    tools: Arc<Mutex<HashMap<String, ToolState>>>,
    cwd: PathBuf,
    auto_allow: bool,
}

/// What is known so far about a tool call: agents fill in the input and title after the first notice.
#[derive(Default)]
struct ToolState {
    title: String,
    kind: Value,
    input: Option<Value>,
    location: Option<PathBuf>,
    started: bool,
}

impl Recorder {
    fn status(&self, thread: ThreadStatus, session: SessionStatus) {
        self.daemon
            .set_status(&self.thread, &self.session, thread, session);
    }

    fn update(&self, update: SessionUpdate) {
        match update {
            SessionUpdate::AgentMessageChunk(chunk) => self.add(text_of(&chunk.content), false),
            SessionUpdate::AgentThoughtChunk(chunk) => self.add(text_of(&chunk.content), true),
            SessionUpdate::ToolCall(call) => {
                let state = ToolState {
                    title: call.title.clone(),
                    kind: to_value(&call.kind),
                    input: call.raw_input.clone(),
                    location: call.locations.first().map(|l| l.path.clone()),
                    started: false,
                };
                self.track(call.tool_call_id.to_string(), state, Some(call.status));
            }
            SessionUpdate::ToolCallUpdate(update) => {
                let id = update.tool_call_id.to_string();
                let fields = update.fields;
                let mut state = self.tools.lock().unwrap().remove(&id).unwrap_or_default();
                if let Some(title) = fields.title {
                    state.title = title;
                }
                if let Some(kind) = fields.kind {
                    state.kind = to_value(&kind);
                }
                if fields.raw_input.is_some() {
                    state.input = fields.raw_input;
                }
                if let Some(location) = fields.locations.and_then(|l| l.into_iter().next()) {
                    state.location = Some(location.path);
                }
                self.track(id, state, fields.status);
            }
            SessionUpdate::Plan(plan) => {
                self.flush();
                let entries: Vec<Value> = plan
                    .entries
                    .iter()
                    .map(|e| json!({ "content": e.content, "status": to_value(&e.status) }))
                    .collect();
                self.file(
                    NewEvent::new(EventType::SessionPlan, Actor::session(&self.session))
                        .summary(format!("Plan with {} steps", entries.len()))
                        .data(json!({ "entries": entries })),
                );
            }
            _ => {}
        }
    }

    /// Record a tool call once when it starts, as soon as there is something to say about it, and once when it ends.
    fn track(&self, id: String, mut state: ToolState, status: Option<ToolCallStatus>) {
        let ended = match status {
            Some(ToolCallStatus::Completed) => Some("done"),
            Some(ToolCallStatus::Failed) => Some("failed"),
            _ => None,
        };
        let detail = tool_detail(&state, &self.cwd);
        let ready = detail.is_some()
            || ended.is_some()
            || matches!(status, Some(ToolCallStatus::InProgress));
        if !state.started && ready {
            state.started = true;
            self.file_tool(&id, &state, detail.as_deref(), "running");
        }
        match ended {
            Some(end) => self.file_tool(&id, &state, detail.as_deref(), end),
            None => {
                self.tools.lock().unwrap().insert(id, state);
            }
        }
    }

    fn file_tool(&self, id: &str, state: &ToolState, detail: Option<&str>, status: &str) {
        self.flush();
        self.file(
            NewEvent::new(EventType::SessionTool, Actor::session(&self.session))
                .summary(tool_name(&state.title))
                .data(json!({ "tool_call": id, "kind": state.kind, "detail": detail, "status": status })),
        );
    }

    fn add(&self, text: String, thought: bool) {
        let ready = {
            let mut pending = self.text.lock().unwrap();
            let buffer = if thought {
                &mut pending.thought
            } else {
                &mut pending.message
            };
            buffer.push_str(&text);
            take_ready(buffer)
        };
        if let Some(piece) = ready {
            self.file_text(piece, thought);
        }
    }

    /// File whatever text is still held.
    fn flush(&self) {
        let (message, thought) = {
            let mut pending = self.text.lock().unwrap();
            (
                std::mem::take(&mut pending.message),
                std::mem::take(&mut pending.thought),
            )
        };
        if !thought.trim().is_empty() {
            self.file_text(thought, true);
        }
        if !message.trim().is_empty() {
            self.file_text(message, false);
        }
    }

    fn file_text(&self, text: String, thought: bool) {
        let kind = if thought {
            EventType::SessionThought
        } else {
            EventType::SessionMessage
        };
        self.file(NewEvent::new(kind, Actor::session(&self.session)).data(json!({ "text": text })));
    }

    fn file(&self, event: NewEvent) {
        if let Err(error) = self.daemon.emit(&self.thread, event.session(&self.session)) {
            tracing::warn!(thread = %self.thread, "could not record an event: {error:#}");
        }
    }

    /// The request's "allow once" option, recorded as decided by the role's config.
    fn allow_once(&self, request: &RequestPermissionRequest) -> Option<String> {
        let option = request
            .options
            .iter()
            .find(|o| to_value(&o.kind).as_str() == Some("allow_once"))
            .map(|o| o.option_id.to_string())?;
        self.flush();
        let title = request
            .tool_call
            .fields
            .title
            .clone()
            .unwrap_or_else(|| "permission".into());
        self.file(
            NewEvent::new(EventType::GateDecided, Actor::system())
                .summary(format!("auto-allowed: {title}"))
                .data(json!({ "option": option, "auto": true })),
        );
        Some(option)
    }

    fn open_gate(
        &self,
        request: &RequestPermissionRequest,
        answer: oneshot::Sender<Option<String>>,
    ) {
        self.flush();
        let gate = new_id("gat");
        let options: Vec<(String, String)> = request
            .options
            .iter()
            .map(|o| {
                (
                    o.option_id.to_string(),
                    to_value(&o.kind).as_str().unwrap_or("").to_string(),
                )
            })
            .collect();
        let title = request
            .tool_call
            .fields
            .title
            .clone()
            .unwrap_or_else(|| "The agent asks for permission".into());
        self.daemon.open_gate(
            gate.clone(),
            PendingGate {
                thread: self.thread.clone(),
                session: self.session.clone(),
                options,
                answer,
            },
        );
        self.file(NewEvent::new(EventType::GateOpened, Actor::session(&self.session)).summary(&title).data(json!({
            "gate": gate,
            "options": request.options.iter().map(|o| json!({ "id": o.option_id.to_string(), "name": o.name, "kind": to_value(&o.kind) })).collect::<Vec<_>>(),
        })));
        self.status(ThreadStatus::Waiting, SessionStatus::Waiting);
    }
}

/// The part of `buffer` that reads well on its own: up to the last paragraph break, or everything once it is long.
fn take_ready(buffer: &mut String) -> Option<String> {
    if let Some(end) = buffer.rfind("\n\n") {
        let rest = buffer.split_off(end + 2);
        return Some(std::mem::replace(buffer, rest));
    }
    if buffer.len() >= FLUSH_AT {
        return Some(std::mem::take(buffer));
    }
    None
}

fn text_of(content: &ContentBlock) -> String {
    match content {
        ContentBlock::Text(text) => text.text.clone(),
        _ => String::new(),
    }
}

fn to_value<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

fn stop_reason<T: serde::Serialize>(reason: &T) -> String {
    to_value(reason).as_str().unwrap_or("end_turn").to_string()
}

/// Split a command line the way a shell would, without running one.
fn shell_words(command: &str) -> Result<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for c in command.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => word.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            (None, c) => {
                word.push(c);
                started = true;
            }
        }
    }
    if quote.is_some() {
        return Err(anyhow!("unclosed quote in agent command: {command}"));
    }
    if started {
        words.push(word);
    }
    if words.is_empty() {
        return Err(anyhow!("empty agent command")).context("check the agents in config.yaml");
    }
    Ok(words)
}

/// The tool's name, without the command some agents put in the title.
fn tool_name(title: &str) -> String {
    let title = title.trim();
    if title.starts_with('`') || title.is_empty() {
        "Terminal".into()
    } else {
        title.to_string()
    }
}

/// The one thing worth showing about a tool call: its command, file, pattern, query or address, on one line.
fn tool_detail(state: &ToolState, cwd: &Path) -> Option<String> {
    let title = state.title.trim();
    let from_title = title
        .strip_prefix('`')
        .and_then(|t| t.strip_suffix('`'))
        .map(str::to_string);
    let from_input = state.input.as_ref().and_then(|input| {
        [
            "command",
            "file_path",
            "notebook_path",
            "path",
            "pattern",
            "query",
            "url",
            "skill",
            "id",
            "issueId",
            "description",
        ]
        .iter()
        .find_map(|key| {
            input
                .get(key)
                .and_then(Value::as_str)
                .filter(|v| !v.trim().is_empty())
        })
        .map(str::to_string)
    });
    let from_location = state
        .location
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());
    let detail = from_title.or(from_input).or(from_location)?;
    let detail = relative(&detail, cwd);
    let line = detail.lines().next().unwrap_or("").trim();
    let title_names_it = title.contains(' ') && !title.starts_with('`') && title.contains(line);
    if line.is_empty() || title_names_it {
        return None;
    }
    let mut short: String = line.chars().take(90).collect();
    if line.chars().count() > 90 || detail.lines().nth(1).is_some() {
        short.push('…');
    }
    Some(short)
}

fn relative(text: &str, cwd: &Path) -> String {
    let root = cwd.to_string_lossy();
    if root.is_empty() {
        return text.to_string();
    }
    text.replace(&format!("{root}/"), "")
        .replace(root.as_ref(), ".")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_split_like_a_shell() {
        assert_eq!(
            shell_words("npx -y '@a/b c' \"d e\"").unwrap(),
            vec!["npx", "-y", "@a/b c", "d e"]
        );
        assert!(shell_words("bad 'quote").is_err());
    }

    #[test]
    fn text_is_held_until_a_paragraph_ends() {
        let mut buffer = String::from("First line.\n\nSecond start");
        assert_eq!(take_ready(&mut buffer).as_deref(), Some("First line.\n\n"));
        assert_eq!(buffer, "Second start");
        assert_eq!(take_ready(&mut buffer), None);
    }

    fn tool(title: &str, input: Value) -> ToolState {
        ToolState {
            title: title.into(),
            input: Some(input),
            ..Default::default()
        }
    }

    #[test]
    fn tool_lines_show_the_command_or_file_once() {
        let cwd = Path::new("/w/t");
        let bash = tool(
            "Terminal",
            json!({ "command": "rg -n sort apps/web", "description": "Find sorts" }),
        );
        assert_eq!(
            tool_detail(&bash, cwd).as_deref(),
            Some("rg -n sort apps/web")
        );
        let titled = tool("`cargo test\nmore`", json!({}));
        assert_eq!(tool_name(&titled.title), "Terminal");
        assert_eq!(tool_detail(&titled, cwd).as_deref(), Some("cargo test…"));
        let read = tool("Read", json!({ "file_path": "/w/t/core/routes.py" }));
        assert_eq!(tool_detail(&read, cwd).as_deref(), Some("core/routes.py"));
        let named = tool(
            "Read core/routes.py",
            json!({ "file_path": "/w/t/core/routes.py" }),
        );
        assert_eq!(tool_detail(&named, cwd), None);
        let nothing = ToolState {
            title: "Terminal".into(),
            ..Default::default()
        };
        assert_eq!(tool_detail(&nothing, cwd), None);
        let long = tool("Terminal", json!({ "command": "ls\nwc -l" }));
        assert_eq!(tool_detail(&long, cwd).as_deref(), Some("ls…"));
    }
}
