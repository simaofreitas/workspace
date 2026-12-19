//! `wb mcp`: the MCP server each agent gets as `workbench`, over stdio. Its tools publish and read the thread's
//! artifacts through the daemon's API, as the session the daemon started it for, so blind sessions stay blind.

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
                "instructions": "Publish what you produce for the other agents on this thread (a plan, findings, a review, a note) with publish_artifact, and read theirs with list_artifacts and read_artifact. Don't pass work through files or chat.",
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
