//! Pipeline reads and writes for agents. Agents never hold the pipeline sign-in: they reach the pipeline through the
//! `workbench` MCP server, which asks the daemon.
//!
//! - A **read** (a tool the pipeline marks `readOnlyHint`) runs at once, as the person.
//! - A **write** (any other tool) is kept as a `pending` record and goes out only when the person approves it. Until
//!   then it shows in Today under Waiting on you, as `write:<id>`. Approve sends it through the same `write` every
//!   decision uses, so it is on record before it goes out; Request changes denies it, with the person's note.
//!
//! Every tool name is checked against the pipeline's own `tools/list`, so an agent can't call a read tool a write or
//! the other way round.

use super::today::{Group, Item};
use super::{Client, Decision};
use crate::schema::{PipelineWrite, Thread, WriteState};
use crate::store::Store;
use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde_json::{Value, json};

/// How a write an agent asked for is named in Today and in a decision: `write:<record id>`.
pub const PREFIX: &str = "write:";

impl Client {
    /// The pipeline's tools as the signed-in person may use them.
    pub async fn tools(&self) -> Result<Vec<Value>> {
        let mut tools = Vec::new();
        let mut params = json!({});
        loop {
            let answer = self.rpc("tools/list", params.clone(), "tools/list").await?;
            if let Some(error) = answer.get("error") {
                bail!(
                    "the pipeline wouldn't list its tools: {}",
                    error["message"].as_str().unwrap_or("no reason given")
                );
            }
            let result = &answer["result"];
            tools.extend(result["tools"].as_array().cloned().unwrap_or_default());
            match result["nextCursor"].as_str() {
                Some(cursor) if !cursor.is_empty() => params = json!({ "cursor": cursor }),
                _ => return Ok(tools),
            }
        }
    }

    async fn tool(&self, name: &str) -> Result<Value> {
        self.tools()
            .await?
            .into_iter()
            .find(|t| t["name"] == name)
            .with_context(|| format!("the pipeline has no tool called {name} that you may use"))
    }

    /// Run a pipeline tool that only reads, for an agent. A tool that writes is refused: ask with `propose`.
    pub async fn read(&self, tool: &str, arguments: Value) -> Result<Value> {
        if !is_read(&self.tool(tool).await?) {
            bail!(
                "{tool} changes the pipeline, so it waits for the person: ask for it with pipeline_write"
            );
        }
        self.call_tool(tool, arguments).await
    }

    /// Keep a write an agent asked for, to wait on the person. Nothing goes out.
    pub async fn propose(
        &self,
        store: &Store,
        asked: Asked<'_>,
        tool: &str,
        arguments: Value,
    ) -> Result<PipelineWrite> {
        if is_read(&self.tool(tool).await?) {
            bail!("{tool} only reads: call it with pipeline_read, no approval needed");
        }
        let mut record = PipelineWrite::new(asked.owner, "", tool, arguments);
        record.item = format!("{PREFIX}{}", record.id);
        record.state = WriteState::Pending;
        record.asked_by = asked.by.into();
        record.thread = asked.thread.map(str::to_string);
        record.why = asked.why.trim().into();
        store.put_pipeline_write(&record)?;
        Ok(record)
    }

    /// The person's answer to a write an agent asked for: Approve sends it, Request changes denies it.
    pub(super) async fn decide_write(
        &self,
        store: &Store,
        by: &str,
        id: &str,
        decision: Decision,
        note: &str,
    ) -> Result<String> {
        let (mut record, claimed) = store
            .claim_pipeline_write(id, by)?
            .with_context(|| format!("there is no write {id}"))?;
        if !claimed {
            let state = serde_json::to_value(record.state)?;
            bail!(
                "this write is already {}, so there is nothing to decide",
                state.as_str().unwrap_or("decided")
            );
        }
        match decision {
            Decision::Approve => self.write(store, record).await,
            Decision::RequestChanges => {
                record.state = WriteState::Denied;
                record.answer = match note.trim() {
                    "" => "Not sent: the person said no.".into(),
                    note => format!("Not sent: {note}"),
                };
                record.answered_at = Some(Utc::now());
                store.put_pipeline_write(&record)?;
                Ok(record.answer)
            }
        }
    }
}

/// Who asked for a write: the person whose sign-in it would use, the agent, its thread, and its reason.
pub struct Asked<'a> {
    pub owner: &'a str,
    pub by: &'a str,
    pub thread: Option<&'a str>,
    pub why: &'a str,
}

fn is_read(tool: &Value) -> bool {
    tool["annotations"]["readOnlyHint"].as_bool() == Some(true)
}

/// The writes waiting on the person, as Today rows under Waiting on you, oldest first so none is buried.
pub fn waiting(store: &Store, threads: &[Thread]) -> Result<Vec<Item>> {
    let mut pending: Vec<PipelineWrite> = store
        .pipeline_writes(500)?
        .into_iter()
        .filter(|w| w.state == WriteState::Pending)
        .collect();
    pending.reverse();
    Ok(pending.iter().map(|w| item(w, threads)).collect())
}

fn item(write: &PipelineWrite, threads: &[Thread]) -> Item {
    let thread = write
        .thread
        .as_deref()
        .and_then(|id| threads.iter().find(|t| t.id == id));
    let from = thread.map_or_else(
        || {
            if write.asked_by.is_empty() {
                "An agent".to_string()
            } else {
                write.asked_by.clone()
            }
        },
        |t| t.title.clone(),
    );
    let mut detail = format!(
        "**An agent wants to change the pipeline.** Nothing is sent until you approve.\n\nTool: `{}`",
        write.tool
    );
    if !write.why.is_empty() {
        detail.push_str(&format!("\n\n### Why\n\n{}", write.why));
    }
    let arguments = serde_json::to_string_pretty(&write.arguments).unwrap_or_default();
    detail.push_str(&format!(
        "\n\n### What it sends\n\n```json\n{arguments}\n```"
    ));
    Item {
        id: write.item.clone(),
        group: Group::Waiting,
        kind: "pipeline_write".into(),
        title: format!("Approve: {}", write.tool.replace('_', " ")),
        source: from,
        url: None,
        updated_at: write.at.to_rfc3339(),
        detail,
        branch: None,
        thread: write.thread.clone(),
    }
}
