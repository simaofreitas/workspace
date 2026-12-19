//! A stand-in ACP agent for tests and demos: it streams a little text, asks permission to write a file, writes
//! `fake-agent.txt` in its working folder if allowed, and ends its turn. Add it to config.yaml to try `wb` without
//! signing in to anything:
//!
//! ```yaml
//! agents:
//!   fake: wb-fake-agent
//! ```

use agent_client_protocol::v1::schema::{
    AgentCapabilities, ContentBlock, ContentChunk, InitializeRequest, InitializeResponse,
    NewSessionRequest, NewSessionResponse, PermissionOption, PermissionOptionKind, PromptRequest,
    PromptResponse, RequestPermissionOutcome, RequestPermissionRequest, SessionNotification,
    SessionUpdate, StopReason, TextContent, ToolCallUpdate, ToolCallUpdateFields,
};
use agent_client_protocol::{Agent, Result, Stdio};

fn say(text: &str) -> SessionUpdate {
    SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(
        text,
    ))))
}

#[tokio::main]
async fn main() -> Result<()> {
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
            async move |_new: NewSessionRequest, responder, _cx| responder.respond(NewSessionResponse::new("fake-session-1")),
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
                let connection = cx.clone();
                cx.spawn(async move {
                    for piece in ["Looking at ", "the task: ", &asked, "\n\n"] {
                        connection.send_notification(SessionNotification::new(session.clone(), say(piece)))?;
                    }
                    let request = RequestPermissionRequest::new(
                        session.clone(),
                        ToolCallUpdate::new("write-1", ToolCallUpdateFields::new().title("Write fake-agent.txt")),
                        vec![
                            PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce),
                            PermissionOption::new("reject", "Reject", PermissionOptionKind::RejectOnce),
                        ],
                    );
                    let answer = connection.send_request(request).block_task().await?;
                    let allowed = matches!(&answer.outcome, RequestPermissionOutcome::Selected(s) if s.option_id.to_string() == "allow");
                    let reply = if allowed {
                        std::fs::write("fake-agent.txt", format!("{asked}\n")).ok();
                        "Wrote fake-agent.txt.\n"
                    } else {
                        "Left the file alone.\n"
                    };
                    connection.send_notification(SessionNotification::new(session.clone(), say(reply)))?;
                    responder.respond(PromptResponse::new(StopReason::EndTurn))
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_to(Stdio::new())
        .await
}
