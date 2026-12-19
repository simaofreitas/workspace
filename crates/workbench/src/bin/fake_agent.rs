//! A stand-in ACP agent for tests and demos. Each turn it says what it was asked, lists and publishes artifacts
//! through the workbench MCP server it was given, asks permission to write `fake-<folder>.txt`, writes it if allowed,
//! and ends its turn. Add it to config.yaml to try `wb` without signing in to anything:
//!
//! ```yaml
//! agents:
//!   fake: wb-fake-agent
//! ```

use agent_client_protocol::v1::schema::{
    AgentCapabilities, ContentBlock, ContentChunk, InitializeRequest, InitializeResponse,
    McpServer, NewSessionRequest, NewSessionResponse, PermissionOption, PermissionOptionKind,
    PromptRequest, PromptResponse, RequestPermissionOutcome, RequestPermissionRequest,
    SessionNotification, SessionUpdate, StopReason, TextContent, ToolCall, ToolCallStatus,
    ToolCallUpdate, ToolCallUpdateFields, ToolKind,
};
use agent_client_protocol::{Agent, Result, Stdio};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio as Pipe};
use std::sync::{Arc, Mutex};

fn say(text: &str) -> SessionUpdate {
    SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(
        text,
    ))))
}

#[derive(Default, Clone)]
struct State {
    mcp: Option<(String, Vec<String>)>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let state = Arc::new(Mutex::new(State::default()));
    let on_session = state.clone();
    Agent
        .v1()
        .name("wb-fake-agent")
        .on_receive_request(
            async move |init: InitializeRequest, responder, _cx| {
                responder.respond(InitializeResponse::new(init.protocol_version).agent_capabilities(AgentCapabilities::new()))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |new: NewSessionRequest, responder, _cx| {
                for server in &new.mcp_servers {
                    if let McpServer::Stdio(stdio) = server {
                        on_session.lock().unwrap().mcp =
                            Some((stdio.command.to_string_lossy().into(), stdio.args.clone()));
                    }
                }
                responder.respond(NewSessionResponse::new("fake-session-1"))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |prompt: PromptRequest, responder, cx| {
                let session = prompt.session_id.clone();
                let asked: String = prompt
                    .prompt
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text(t) => Some(t.text.clone()),
                        _ => None,
                    })
                    .collect();
                let mcp = state.lock().unwrap().mcp.clone();
                let connection = cx.clone();
                cx.spawn(async move {
                    let first = asked
                        .lines()
                        .find_map(|l| l.strip_prefix("Task: "))
                        .unwrap_or(asked.lines().next().unwrap_or(""))
                        .to_string();
                    let opening = format!("Looking at the task: {first}\n\n");
                    connection.send_notification(SessionNotification::new(session.clone(), say(&opening)))?;
                    let folder = std::env::current_dir()
                        .ok()
                        .and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()))
                        .unwrap_or_default();
                    if let Some((command, args)) = mcp {
                        let kind = asked
                            .split("(kind: ")
                            .nth(1)
                            .and_then(|rest| rest.split(')').next())
                            .unwrap_or("note")
                            .to_string();
                        let title = format!("from {folder}");
                        let seen = tokio::task::spawn_blocking(move || use_workbench(&command, &args, &kind, &title))
                            .await
                            .unwrap_or_else(|e| e.to_string());
                        connection.send_notification(SessionNotification::new(session.clone(), say(&format!("Saw: {seen}\n\n"))))?;
                    }
                    for update in [
                        SessionUpdate::ToolCall(ToolCall::new("look-1", "Terminal").kind(ToolKind::Execute)),
                        SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                            "look-1",
                            ToolCallUpdateFields::new()
                                .status(ToolCallStatus::InProgress)
                                .raw_input(serde_json::json!({ "command": "ls -a" })),
                        )),
                        SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                            "look-1",
                            ToolCallUpdateFields::new().status(ToolCallStatus::Completed),
                        )),
                    ] {
                        connection.send_notification(SessionNotification::new(session.clone(), update))?;
                    }
                    let request = RequestPermissionRequest::new(
                        session.clone(),
                        ToolCallUpdate::new("write-1", ToolCallUpdateFields::new().title(format!("Write fake-{folder}.txt"))),
                        vec![
                            PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce),
                            PermissionOption::new("reject", "Reject", PermissionOptionKind::RejectOnce),
                        ],
                    );
                    let answer = connection.send_request(request).block_task().await?;
                    let allowed = matches!(&answer.outcome, RequestPermissionOutcome::Selected(s) if s.option_id.to_string() == "allow");
                    let reply = if allowed {
                        std::fs::write(format!("fake-{folder}.txt"), format!("{first}\n")).ok();
                        format!("Wrote fake-{folder}.txt.\n")
                    } else {
                        "Left the file alone.\n".to_string()
                    };
                    connection.send_notification(SessionNotification::new(session.clone(), say(&reply)))?;
                    responder.respond(PromptResponse::new(StopReason::EndTurn))
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_to(Stdio::new())
        .await
}

/// List the thread's artifacts and publish one, through the workbench MCP server. Returns what the list said.
fn use_workbench(command: &str, args: &[String], kind: &str, title: &str) -> String {
    let Ok(mut child) = Command::new(command)
        .args(args)
        .stdin(Pipe::piped())
        .stdout(Pipe::piped())
        .spawn()
    else {
        return "no workbench server".into();
    };
    let mut input = child.stdin.take().expect("piped stdin");
    let mut output = BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut call = |id: u64, method: &str, params: Value| -> Value {
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        if writeln!(input, "{message}")
            .and_then(|_| input.flush())
            .is_err()
        {
            return Value::Null;
        }
        let mut line = String::new();
        let _ = output.read_line(&mut line);
        serde_json::from_str(&line).unwrap_or_default()
    };
    call(
        1,
        "initialize",
        json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "fake" } }),
    );
    let listed = call(
        2,
        "tools/call",
        json!({ "name": "list_artifacts", "arguments": {} }),
    );
    let seen = listed["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("")
        .replace('\n', " | ");
    let body = format!("Seen before me: {seen}");
    call(
        3,
        "tools/call",
        json!({ "name": "publish_artifact", "arguments": { "kind": kind, "title": title, "body": body } }),
    );
    let _ = child.kill();
    seen
}
