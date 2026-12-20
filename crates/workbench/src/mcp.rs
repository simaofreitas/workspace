//! `wb mcp`: the MCP server each agent gets as `workbench`, over stdio. Its tools publish and read the thread's
//! artifacts through the daemon's API, as the session the daemon started it for, so blind sessions stay blind. Its
//! pipeline tools reach the product pipeline through the daemon too: reads run at once, and a write waits for the
//! person to approve it in Today. An agent outside the workbench, such as one in Super, can run `wb mcp` with a label
//! like `--session super:<chat>` for the pipeline tools alone.

use anyhow::Result;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const PROTOCOL: &str = "2025-06-18";

/// Serve MCP on stdin and stdout until stdin closes.
pub async fn serve(url: &str, session: &str) -> Result<()> {
    let http = reqwest::Client::new();
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(id) = message.get("id").cloned() else {
            continue;
        };
        let method = message["method"].as_str().unwrap_or("");
        let reply = match method {
            "initialize" => json!({
                "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "workbench", "version": env!("CARGO_PKG_VERSION") },
                "instructions": "Publish what you produce for the other agents on this thread (a plan, findings, a review, a note) with publish_artifact, and read theirs with list_artifacts and read_artifact. Don't pass work through files or chat. Read the product pipeline with pipeline_read. To change anything in it, use pipeline_write: the person approves each write before it goes out, so say why you want it, then carry on and check back with pipeline_write_status.",
            }),
            "ping" => json!({}),
            "tools/list" => json!({ "tools": tools() }),
            "tools/call" => call(&http, url, session, &message["params"]).await,
            _ => {
                write(&mut out, json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("no method {method}") } })).await?;
                continue;
            }
        };
        write(
            &mut out,
            json!({ "jsonrpc": "2.0", "id": id, "result": reply }),
        )
        .await?;
    }
    Ok(())
}

async fn write(out: &mut tokio::io::Stdout, message: Value) -> Result<()> {
    out.write_all(format!("{message}\n").as_bytes()).await?;
    out.flush().await?;
    Ok(())
}

fn tools() -> Value {
    json!([
        {
            "name": "publish_artifact",
            "description": "Publish something you produced for the other agents and the person on this thread: a plan, findings, a review, a draft comment, a note. Later stages read it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "description": "plan, findings, review, draft_comment, note, or what your instructions ask for" },
                    "title": { "type": "string", "description": "One line" },
                    "body": { "type": "string", "description": "The content, in Markdown" }
                },
                "required": ["kind", "title", "body"]
            }
        },
        {
            "name": "pipeline_read",
            "description": "Call one of the product pipeline's read-only tools (get_work_brief, list_proposals, read_artifact, ...) as the person. A tool that changes the pipeline is refused here: use pipeline_write.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tool": { "type": "string", "description": "The pipeline tool's name" },
                    "arguments": { "type": "object", "description": "Its arguments" }
                },
                "required": ["tool"]
            }
        },
        {
            "name": "pipeline_write",
            "description": "Ask to call one of the product pipeline's tools that changes something (publish_artifact, set_proposal_status, ...). It doesn't run now: it waits in the person's Today until they approve or deny it, and you're told the outcome, or check with pipeline_write_status.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tool": { "type": "string", "description": "The pipeline tool's name" },
                    "arguments": { "type": "object", "description": "Its arguments, exactly as they should be sent" },
                    "why": { "type": "string", "description": "For the person deciding: what this changes and why, in a sentence or two" }
                },
                "required": ["tool", "arguments", "why"]
            }
        },
        {
            "name": "pipeline_write_status",
            "description": "Whether a write you asked for with pipeline_write is still waiting, was sent (with the pipeline's answer), failed, or was denied (with the person's note).",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string", "description": "The write's id, from pipeline_write" } },
                "required": ["id"]
            }
        },
        {
            "name": "list_artifacts",
            "description": "List the artifacts on this thread that you may read, with their ids.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "read_artifact",
            "description": "Read one artifact by its id.",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"]
            }
        }
    ])
}

async fn call(http: &reqwest::Client, url: &str, session: &str, params: &Value) -> Value {
    let args = &params["arguments"];
    let base = format!("{url}/sessions/{session}/artifacts");
    let result = match params["name"].as_str().unwrap_or("") {
        "publish_artifact" => request(http.post(&base).json(&json!({
            "kind": args["kind"].as_str().unwrap_or("note"),
            "title": args["title"].as_str().unwrap_or(""),
            "body": args["body"].as_str().unwrap_or(""),
        })))
        .await
        .map(|a| {
            format!(
                "Published {} ({}).",
                a["id"].as_str().unwrap_or(""),
                a["kind"].as_str().unwrap_or("")
            )
        }),
        "list_artifacts" => request(http.get(&base)).await.map(|list| {
            let lines: Vec<String> = list
                .as_array()
                .into_iter()
                .flatten()
                .map(|a| {
                    format!(
                        "{}: {} from {}, \"{}\"",
                        a["id"].as_str().unwrap_or(""),
                        a["kind"].as_str().unwrap_or(""),
                        a["role"].as_str().unwrap_or(""),
                        a["title"].as_str().unwrap_or("")
                    )
                })
                .collect();
            if lines.is_empty() {
                "No artifacts yet.".to_string()
            } else {
                lines.join("\n")
            }
        }),
        "read_artifact" => {
            let id = args["id"].as_str().unwrap_or("");
            request(http.get(format!("{base}/{id}"))).await.map(|a| {
                format!(
                    "# {}\n{} from {}\n\n{}",
                    a["title"].as_str().unwrap_or(""),
                    a["kind"].as_str().unwrap_or(""),
                    a["role"].as_str().unwrap_or(""),
                    a["body"].as_str().unwrap_or("")
                )
            })
        }
        "pipeline_read" => request(http.post(format!("{url}/pipeline/read")).json(&json!({
            "tool": args["tool"].as_str().unwrap_or(""),
            "arguments": arguments(args),
        })))
        .await
        .map(|value| value.to_string()),
        "pipeline_write" => request(http.post(format!("{url}/pipeline/proposed")).json(&json!({
            "from": session,
            "tool": args["tool"].as_str().unwrap_or(""),
            "arguments": arguments(args),
            "why": args["why"].as_str().unwrap_or(""),
        })))
        .await
        .map(|w| {
            format!(
                "Waiting for the person to approve it in Today: write {}. Nothing has been sent. Carry on, and check with pipeline_write_status.",
                w["id"].as_str().unwrap_or("")
            )
        }),
        "pipeline_write_status" => {
            let id = args["id"].as_str().unwrap_or("");
            request(http.get(format!("{url}/pipeline/writes/{id}")))
                .await
                .map(|w| match w["state"].as_str().unwrap_or("") {
                    "pending" => "Still waiting for the person.".to_string(),
                    "denied" => format!("Denied. {}", w["answer"].as_str().unwrap_or("")),
                    "done" => format!("Sent. The pipeline answered: {}", w["answer"].as_str().unwrap_or("")),
                    "failed" => format!("Approved, but the pipeline refused it: {}", w["answer"].as_str().unwrap_or("")),
                    other => format!("It is {other}."),
                })
        }
        other => Err(format!("no tool {other}")),
    };
    match result {
        Ok(text) => json!({ "content": [{ "type": "text", "text": text }], "isError": false }),
        Err(error) => json!({ "content": [{ "type": "text", "text": error }], "isError": true }),
    }
}

async fn request(builder: reqwest::RequestBuilder) -> Result<Value, String> {
    let response = builder
        .send()
        .await
        .map_err(|e| format!("the workbench daemon isn't answering: {e}"))?;
    let status = response.status();
    let body: Value = response.json().await.unwrap_or_default();
    if !status.is_success() {
        return Err(body["error"]
            .as_str()
            .unwrap_or("the workbench refused")
            .to_string());
    }
    Ok(body)
}

/// The arguments an agent gave a pipeline tool: an object, or JSON text of one, which some agents send.
fn arguments(args: &Value) -> Value {
    match &args["arguments"] {
        Value::String(text) => serde_json::from_str(text).unwrap_or_else(|_| json!({})),
        Value::Null => json!({}),
        other => other.clone(),
    }
}
