//! Today: what waits on the person, what is under way and what is new, read from the pipeline as them. It only reads:
//! nothing here changes the pipeline or GitHub.
//!
//! - **Waiting on you**: changes waiting on your review (`list_changes`), and Proposals in artifact review, which wait
//!   on a decision (`list_proposals`).
//! - **Running**: your Linear issues that have started, and any issue a workbench thread is working on now.
//! - **New**: your issues that haven't started (`get_work_brief` with no item), and Signals that need a human
//!   (`list_signals`).
//!
//! The pipeline's own Today (`get_today`), the list the console shows, adds what those four don't have, such as a new
//! Opportunity to pick up or your own change to merge: its most important items wait on you, the rest are new. What
//! the person marked done there, or asked to see tomorrow, leaves this Today too.
//!
//! Each source is read on its own. One that fails leaves its items out and says why in `problems`, so a missing
//! GitHub login on Reviews doesn't hide your issues.

use super::Client;
use crate::schema::{Thread, ThreadStatus};
use anyhow::{Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fmt::Write;

/// The Proposal status that waits on a decision, as the pipeline's Inbox has it.
const AWAITING_DECISION: &str = "Artifact review";
/// Signals that need a human, from the last this many days.
const SIGNAL_DAYS: i64 = 7;
const MOST_SIGNALS: i64 = 20;
const MOST_CHANGES: i64 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    Waiting,
    Running,
    New,
}

/// One row of Today. `id` is the pipeline's ref for the item (`linear:SOL-1`, `change:SOL-1`, `notion:<page id>`), so
/// the same thing has one id everywhere; `detail` is markdown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    pub group: Group,
    pub kind: String,
    pub title: String,
    pub source: String,
    pub url: Option<String>,
    pub updated_at: String,
    pub detail: String,
    /// The branch a worktree for this item should use, when the item has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The workbench thread already working on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Today {
    pub generated_at: String,
    pub items: Vec<Item>,
    /// A source that couldn't be read, and why. Its items are missing, the rest are there.
    #[serde(default)]
    pub problems: Vec<String>,
}

impl Client {
    /// Today for the signed-in person. `threads` are the workbench's own, so an issue a thread is on shows as running.
    /// Fails only when no source could be read, such as when nobody is signed in.
    pub async fn today(&self, threads: &[Thread]) -> Result<Today> {
        let (issues, changes, proposals, signals, day) = tokio::join!(
            self.call_tool("get_work_brief", json!({})),
            self.call_tool(
                "list_changes",
                json!({ "waiting_on_me": true, "limit": MOST_CHANGES })
            ),
            self.call_tool(
                "list_proposals",
                json!({ "status": AWAITING_DECISION, "limit": 200 })
            ),
            self.call_tool(
                "list_signals",
                json!({ "triage": "Needs human", "days": SIGNAL_DAYS, "limit": MOST_SIGNALS })
            ),
            self.call_tool("get_today", json!({})),
        );
        let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let mut today = Today {
            generated_at: now.clone(),
            items: Vec::new(),
            problems: Vec::new(),
        };
        let mut read = 0;
        let mut first_error = None;
        let mut take = |what: &str, answer: Result<Value>, today: &mut Today| match answer {
            Ok(value) => {
                read += 1;
                Some(value)
            }
            Err(error) => {
                let error = format!("{error:#}");
                today.problems.push(format!("{what}: {error}"));
                first_error.get_or_insert(error);
                None
            }
        };
        let changes = take("Reviews", changes, &mut today);
        let proposals = take("Proposals", proposals, &mut today);
        let issues = take("Linear issues", issues, &mut today);
        let signals = take("Signals", signals, &mut today);
        let day = take("Your day", day, &mut today);
        if let Some(changes) = changes {
            today.items.extend(
                list(&changes, "changes")
                    .iter()
                    .map(|c| change(c, &self.url, &now)),
            );
        }
        if let Some(proposals) = proposals {
            today.items.extend(
                list(&proposals, "proposals")
                    .iter()
                    .filter(|p| p["status"] == AWAITING_DECISION)
                    .map(|p| proposal(p, &now)),
            );
        }
        if let Some(issues) = issues {
            if let Some(note) = issues["note"].as_str().filter(|n| !n.is_empty()) {
                today.problems.push(format!("Linear issues: {note}"));
            }
            today.items.extend(
                list(&issues, "assigned")
                    .iter()
                    .filter_map(|i| issue(i, threads, &now)),
            );
        }
        if let Some(signals) = signals {
            today
                .items
                .extend(list(&signals, "signals").iter().map(|s| signal(s, &now)));
        }
        if let Some(day) = day {
            add_day(&mut today.items, &day, &now);
        }
        if read == 0 {
            bail!(first_error.unwrap_or_default());
        }
        // Waiting first, then running, then new, each in the order the pipeline ranked them.
        today.items.sort_by_key(|item| item.group as u8);
        Ok(today)
    }
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().map_or(&[], Vec::as_slice)
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}

fn some(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_string())
}

/// The workbench thread on this ref that is still going, the newest first.
fn live_thread<'a>(threads: &'a [Thread], reference: &str) -> Option<&'a Thread> {
    threads
        .iter()
        .filter(|t| {
            matches!(
                t.status,
                ThreadStatus::Queued | ThreadStatus::Running | ThreadStatus::Waiting
            )
        })
        .filter(|t| t.origin.reference == reference || t.watches.iter().any(|w| w == reference))
        .max_by_key(|t| t.updated_at)
}

/// A change waiting on the person's review: its pull requests, why it waits, and how mergeable each is.
fn change(change: &Value, pipeline: &str, now: &str) -> Item {
    let key = text(change, "change");
    let prs: Vec<&str> = list(change, "pull_requests")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let yours: Vec<&str> = list(change, "yours")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let mut detail = String::new();
    let why = some(text(change, "why")).unwrap_or_else(|| "Waiting for your review".into());
    let _ = write!(detail, "**{}.**", why.trim_end_matches('.'));
    if let Some(minutes) = change["minutes"].as_f64().filter(|m| *m > 0.0) {
        let _ = write!(detail, " About {} min to read.", minutes.round() as i64);
    }
    if change["draft"].as_bool() == Some(true) {
        detail.push_str(" Still a draft.");
    }
    if !prs.is_empty() {
        detail.push_str("\n\n### Pull requests\n\n");
        for pr in &prs {
            let merge = &change["merge"][*pr];
            let status = some(text(merge, "status"))
                .map(|s| format!(": {s}"))
                .unwrap_or_default();
            let mine = if yours.contains(pr) {
                " (yours to review)"
            } else {
                ""
            };
            let _ = writeln!(detail, "- `{pr}`{status}{mine}");
            for blocker in list(merge, "blockers").iter().filter_map(Value::as_str) {
                let _ = writeln!(detail, "  - {blocker}");
            }
        }
    }
    let brief = &change["brief"];
    if let Some(author) = brief["author"].as_str() {
        let stale = if brief["stale"].as_bool() == Some(true) {
            ", before the newest commits"
        } else {
            ""
        };
        let _ = write!(detail, "\n\nReviewed by {author}{stale}.");
    }
    let shown = if yours.is_empty() { &prs } else { &yours };
    Item {
        id: some(text(change, "ref")).unwrap_or_else(|| format!("change:{key}")),
        group: Group::Waiting,
        kind: "pull_request".into(),
        title: format!("Review: {}", text(change, "title")),
        source: if shown.is_empty() {
            key.to_string()
        } else {
            shown.join(", ")
        },
        url: Some(format!("{pipeline}/reviews/change?key={key}")),
        updated_at: some(text(change, "updated")).unwrap_or_else(|| now.into()),
        detail: detail.trim().to_string(),
        branch: key.strip_prefix("branch:").map(str::to_string),
        thread: None,
    }
}

/// A Proposal in artifact review: it waits on a decision before work starts.
fn proposal(proposal: &Value, now: &str) -> Item {
    let mut detail =
        String::from("**Needs a decision** before work can start. It's in artifact review.");
    let facts: Vec<String> = [("Area", "area"), ("Size", "size"), ("Driver", "driver")]
        .iter()
        .filter_map(|(label, key)| some(text(proposal, key)).map(|v| format!("{label}: {v}")))
        .collect();
    if !facts.is_empty() {
        let _ = write!(detail, "\n\n{}", facts.join(" · "));
    }
    let links: Vec<String> = [
        ("Designs", "designs"),
        ("Prototype", "prototype"),
        ("Spec", "spec_pr"),
        ("Linear project", "linear_project"),
    ]
    .iter()
    .filter_map(|(label, key)| some(text(proposal, key)).map(|url| format!("- [{label}]({url})")))
    .collect();
    if !links.is_empty() {
        let _ = write!(detail, "\n\n### Links\n\n{}", links.join("\n"));
    }
    let id = text(proposal, "id");
    Item {
        id: some(text(proposal, "ref")).unwrap_or_else(|| format!("notion:{id}")),
        group: Group::Waiting,
        kind: "proposal".into(),
        title: format!("Decide: {}", text(proposal, "name")),
        source: "Product pipeline".into(),
        url: some(text(proposal, "url")),
        updated_at: some(text(proposal, "created")).unwrap_or_else(|| now.into()),
        detail,
        branch: None,
        thread: None,
    }
}

/// One of the person's Linear issues: running once started or picked up by a thread, new before that. Finished and
/// cancelled ones are left out.
fn issue(issue: &Value, threads: &[Thread], now: &str) -> Option<Item> {
    let state_type = text(issue, "state_type");
    if matches!(state_type, "completed" | "canceled") || !text(issue, "completed_at").is_empty() {
        return None;
    }
    let identifier = text(issue, "identifier");
    let reference = some(text(issue, "ref")).unwrap_or_else(|| format!("linear:{identifier}"));
    let thread = live_thread(threads, &reference);
    let group = if thread.is_some() || state_type == "started" {
        Group::Running
    } else {
        Group::New
    };
    let mut detail = String::new();
    let state = some(text(issue, "state")).unwrap_or_else(|| "Open".into());
    let _ = write!(detail, "**{state}**");
    if let Some(priority) = some(text(issue, "priority")) {
        let _ = write!(detail, ", {priority} priority");
    }
    if let Some(cycle) = some(text(issue, "cycle")) {
        let _ = write!(detail, ", in {cycle}");
    }
    detail.push('.');
    if let Some(thread) = thread {
        let _ = write!(detail, " A workbench thread is on it: `{}`.", thread.id);
    }
    let opportunity = &issue["opportunity"];
    if let Some(name) = opportunity["name"].as_str() {
        let _ = write!(detail, "\n\n### Why\n\n{name}");
        if let (Some(customers), Some(evidence)) = (
            opportunity["customers"].as_f64(),
            opportunity["evidence"].as_f64(),
        ) {
            let _ = write!(detail, ": {evidence} Signals from {customers} customers.");
        }
    }
    let proposal = &issue["proposal"];
    if let Some(name) = proposal["name"].as_str() {
        let status = some(text(proposal, "status"))
            .map(|s| format!(" ({s})"))
            .unwrap_or_default();
        let _ = write!(detail, "\n\nProposal: {name}{status}");
    }
    let questions = list(issue, "open_questions");
    if !questions.is_empty() {
        detail.push_str("\n\n### Open questions\n\n");
        for question in questions {
            let blocking = if question["blocking"].as_bool() == Some(true) {
                " (blocking)"
            } else {
                ""
            };
            let _ = writeln!(detail, "- {}{blocking}", text(question, "question"));
        }
    }
    let designs = list(issue, "designs");
    if !designs.is_empty() {
        detail.push_str("\n\n### Designs\n\n");
        for design in designs {
            let _ = writeln!(
                detail,
                "- [{}]({})",
                text(design, "title"),
                text(design, "url")
            );
        }
    }
    let prs: Vec<&str> = list(issue, "pull_requests")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    if !prs.is_empty() {
        let _ = write!(detail, "\n\nPull requests: {}", prs.join(", "));
    }
    Some(Item {
        id: reference,
        group,
        kind: "linear".into(),
        title: text(issue, "title").to_string(),
        source: identifier.to_string(),
        url: some(text(issue, "url")),
        updated_at: thread.map_or_else(|| now.to_string(), |t| t.updated_at.to_rfc3339()),
        detail: detail.trim().to_string(),
        branch: some(text(issue, "branch")).or_else(|| thread.and_then(|t| t.branch.clone())),
        thread: thread.map(|t| t.id.clone()),
    })
}

/// A Signal that needs a human: what was said, by whom, and where.
/// The console's Today: the items the other sources don't have, in its order, less what the person marked there.
fn add_day(items: &mut Vec<Item>, day: &Value, now: &str) {
    let built = some(text(day, "built")).unwrap_or_else(|| now.into());
    for (section, group) in [("most_important", Group::Waiting), ("if_time", Group::New)] {
        for entry in list(day, section) {
            let (reference, kind) = reference_of(text(entry, "id"));
            if reference.is_empty() {
                continue;
            }
            // `done`, or `tomorrow` for asked to see it again tomorrow.
            if !text(entry, "mark").is_empty() {
                items.retain(|item| item.id != reference);
                continue;
            }
            if items.iter().any(|item| item.id == reference) {
                continue;
            }
            let why = text(entry, "why");
            let meta = text(entry, "meta");
            let detail = match (why.is_empty(), meta.is_empty()) {
                (false, false) => format!("**{why}**\n\n{meta}"),
                (false, true) => format!("**{why}**"),
                _ => meta.to_string(),
            };
            items.push(Item {
                branch: reference.strip_prefix("change:branch:").map(str::to_string),
                id: reference,
                group,
                kind: kind.into(),
                title: some(text(entry, "title")).unwrap_or_else(|| "Untitled".into()),
                source: some(meta).unwrap_or_else(|| "Product pipeline".into()),
                url: some(text(entry, "url")).filter(|u| u.starts_with("https://")),
                updated_at: built.clone(),
                detail,
                thread: None,
            });
        }
    }
}

/// The console names items `review:<change key>` and `notion:<kind>:<page id>`; everywhere else they are
/// `change:<key>` and `notion:<page id>`. A change it lists that isn't waiting on your review is your own.
fn reference_of(id: &str) -> (String, &str) {
    if let Some(key) = id.strip_prefix("review:") {
        return (format!("change:{key}"), "change");
    }
    if let Some((kind, page)) = id
        .strip_prefix("notion:")
        .and_then(|rest| rest.split_once(':'))
    {
        return (format!("notion:{page}"), kind);
    }
    match id.split_once(':') {
        Some((kind, _)) => (id.to_string(), kind),
        None => (id.to_string(), "task"),
    }
}

fn signal(signal: &Value, now: &str) -> Item {
    let mut detail = String::from("**Needs a human** to triage it.");
    let facts: Vec<String> = [("Type", "type"), ("Area", "area"), ("Lane", "lane")]
        .iter()
        .filter_map(|(label, key)| some(text(signal, key)).map(|v| format!("{label}: {v}")))
        .collect();
    if !facts.is_empty() {
        let _ = write!(detail, " {}", facts.join(" · "));
    }
    if let Some(quote) = some(text(signal, "quote")) {
        let who = [text(signal, "speaker_role"), text(signal, "company")]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        let _ = write!(detail, "\n\n> {}", quote.trim().replace('\n', "\n> "));
        if !who.is_empty() {
            let _ = write!(detail, "\n\n— {who}");
        }
    }
    if signal["deal_blocker"].as_bool() == Some(true) {
        detail.push_str("\n\n**Blocks a deal.**");
    }
    if let Some(link) = some(text(signal, "source_link")) {
        let _ = write!(detail, "\n\n[Where it was said]({link})");
    }
    let id = text(signal, "id");
    Item {
        id: some(text(signal, "ref")).unwrap_or_else(|| format!("notion:{id}")),
        group: Group::New,
        kind: "signal".into(),
        title: some(text(signal, "summary")).unwrap_or_else(|| "Untitled Signal".into()),
        source: some(text(signal, "source")).unwrap_or_else(|| "Signal".into()),
        url: some(text(signal, "url")).or_else(|| some(text(signal, "source_link"))),
        updated_at: some(text(signal, "said_at"))
            .or_else(|| some(text(signal, "created")))
            .unwrap_or_else(|| now.into()),
        detail,
        branch: None,
        thread: None,
    }
}
