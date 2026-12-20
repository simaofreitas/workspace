//! The workbench's records: Thread, Session, Artifact and Target, and the Events that tie them together.
//!
//! A Thread is one piece of work moving through stages. It holds Sessions, each one agent working on the thread in
//! its own worktree on a Target. Sessions coordinate through Artifacts, never through each other's transcripts.
//! Everything that happens to a thread is an Event, numbered from 1 per thread with no gaps, so every client renders
//! the same feed and catches up from the last seq it saw.
//!
//! Everything lives on the machines that run the work, in one SQLite file per daemon. The product pipeline is reached
//! through its MCP server and referenced by id, never copied.

use chrono::{DateTime, Utc};
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const SCHEMA_VERSION: u32 = 1;

/// A new id for a record of this kind, such as `thr_k3m9pq2x7c1a`. The prefix says what the id points to.
pub fn new_id(prefix: &str) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut rng = rand::rng();
    let tail: String = (0..14)
        .map(|_| ALPHABET[rng.random_range(0..ALPHABET.len())] as char)
        .collect();
    format!("{prefix}_{tail}")
}

/// Whether an id has the given kind's prefix and a well-formed tail.
pub fn is_id(prefix: &str, id: &str) -> bool {
    id.strip_prefix(prefix)
        .and_then(|rest| rest.strip_prefix('_'))
        .is_some_and(|tail| {
            (12..=32).contains(&tail.len())
                && tail
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    Queued,
    Running,
    Waiting,
    Done,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Starting,
    Working,
    Idle,
    Waiting,
    Done,
    Failed,
    Stopped,
}

/// What started a thread. `reference` uses the pipeline's ref shapes, such as `linear:SOL-5845` or
/// `pr:Solea-AI/solea#1256`, which the pipeline's MCP resolves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    pub kind: OriginKind,
    #[serde(default, rename = "ref")]
    pub reference: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OriginKind {
    Linear,
    PullRequest,
    Signal,
    Opportunity,
    Proposal,
    Bet,
    Mission,
    Benchmark,
    Manual,
}

impl Origin {
    pub fn manual() -> Self {
        Self {
            kind: OriginKind::Manual,
            reference: String::new(),
            url: None,
        }
    }
}

/// One piece of work. `branch` is the thread's shared branch that each session's worktree is cut from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Thread {
    pub schema_version: u32,
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub owner: String,
    pub origin: Origin,
    pub status: ThreadStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_sha: Option<String>,
    /// What the base was named when the thread started, such as `origin/main`, `HEAD` or another thread's branch.
    /// A branch other than the remote's default makes the thread's pull request part of a stack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    #[serde(default)]
    pub stages: Vec<StageState>,
    #[serde(default)]
    pub sessions: Vec<String>,
    /// Outside things this thread follows, such as `pr:Solea-AI/solea#1256`; the daemon files what changes on them.
    #[serde(default)]
    pub watches: Vec<String>,
    /// The last event's seq, so a client knows how far behind it is without reading the events.
    pub seq: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Where one stage of a thread is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageState {
    pub name: String,
    pub status: StageStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageStatus {
    Pending,
    Running,
    Waiting,
    Done,
    Failed,
    Skipped,
}

/// Something a session produced for others to read: a plan, findings, a review, a draft comment. Agents publish and
/// read them through the workbench's MCP tools, never through each other's transcripts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Artifact {
    pub schema_version: u32,
    pub id: String,
    pub thread: String,
    /// The session that published it, or the person's email.
    pub produced_by: String,
    pub stage: String,
    pub role: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

/// One change the workbench made in the product pipeline because the person asked for it. It is kept before the call
/// goes out, so a write the daemon never heard back from still shows, as `sent`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PipelineWrite {
    pub schema_version: u32,
    pub id: String,
    /// The item it was about, such as `notion:<page id>`.
    pub item: String,
    pub tool: String,
    pub arguments: serde_json::Value,
    pub by: String,
    /// The agent that asked for it: a workbench session id, or a label such as `super:<chat>` for an agent outside
    /// the workbench. Empty when the person made it, as with a decision.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub asked_by: String,
    /// The thread the asking agent works on, when it is a workbench thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    /// Why the agent wants it, in its words, for the person deciding.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
    pub state: WriteState,
    /// What the pipeline answered, or why it failed.
    #[serde(default)]
    pub answer: String,
    pub at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteState {
    /// An agent asked for it and it waits on the person. Nothing has gone out.
    Pending,
    /// The person said no. Nothing went out.
    Denied,
    Sent,
    Done,
    Failed,
}

/// Which coding agent fills a session, and who pays for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    pub kind: AgentKind,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// `subscription`: the CLI's own sign-in on the target, which the workbench never sees or copies.
    pub billing: Billing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    ClaudeCode,
    Codex,
    Agy,
    Opencode,
    /// Any other ACP agent, started by the command the config names.
    Custom,
}

impl AgentKind {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "claude" | "claude_code" | "claude-code" => Some(Self::ClaudeCode),
            "codex" => Some(Self::Codex),
            "agy" | "antigravity" => Some(Self::Agy),
            "opencode" => Some(Self::Opencode),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::Agy => "agy",
            Self::Opencode => "OpenCode",
            Self::Custom => "custom agent",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Billing {
    Subscription,
    ApiKey,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worktree {
    pub repo: String,
    pub path: String,
    pub branch: String,
    pub base_sha: String,
}

/// One agent working on a thread. The transcript stays on this machine, in the thread's events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub schema_version: u32,
    pub id: String,
    pub thread: String,
    pub stage: String,
    pub role: String,
    pub agent: Agent,
    pub target: String,
    pub status: SessionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<Worktree>,
    /// The agent's own session id, for resuming it.
    /// Sessions whose artifacts this one may not read until a later stage: independent reviewers stay independent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blind_to: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
}

/// A machine that runs sessions: this laptop, or a person's dev VM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub schema_version: u32,
    pub id: String,
    pub kind: TargetKind,
    pub name: String,
    /// Who each agent's CLI is signed in as here. A session runs only where its agent is signed in as the person
    /// who started the thread.
    #[serde(default)]
    pub signed_in: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Local,
    DevVm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventType {
    #[serde(rename = "thread.created")]
    ThreadCreated,
    #[serde(rename = "thread.status")]
    ThreadStatus,
    #[serde(rename = "gate.opened")]
    GateOpened,
    #[serde(rename = "gate.decided")]
    GateDecided,
    #[serde(rename = "session.started")]
    SessionStarted,
    #[serde(rename = "session.message")]
    SessionMessage,
    #[serde(rename = "session.thought")]
    SessionThought,
    #[serde(rename = "session.tool")]
    SessionTool,
    #[serde(rename = "session.plan")]
    SessionPlan,
    #[serde(rename = "session.ended")]
    SessionEnded,
    #[serde(rename = "user.message")]
    UserMessage,
    #[serde(rename = "stage.status")]
    StageStatus,
    #[serde(rename = "artifact.created")]
    ArtifactCreated,
    #[serde(rename = "thread.shipped")]
    ThreadShipped,
    #[serde(rename = "integration.event")]
    IntegrationEvent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Actor {
    pub kind: ActorKind,
    pub id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    Person,
    Session,
    Integration,
    System,
}

impl Actor {
    pub fn system() -> Self {
        Self {
            kind: ActorKind::System,
            id: "workbench".into(),
        }
    }
    pub fn person(email: &str) -> Self {
        Self {
            kind: ActorKind::Person,
            id: email.into(),
        }
    }
    pub fn session(id: &str) -> Self {
        Self {
            kind: ActorKind::Session,
            id: id.into(),
        }
    }
}

/// One thing that happened to a thread. Agent text lives here too: it never leaves this machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub thread: String,
    pub seq: u64,
    pub at: DateTime<Utc>,
    #[serde(rename = "type")]
    pub kind: EventType,
    pub actor: Actor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    #[serde(default)]
    pub data: serde_json::Value,
}

/// An event about to be appended; the store gives it its seq and time.
#[derive(Debug, Clone)]
pub struct NewEvent {
    pub kind: EventType,
    pub actor: Actor,
    pub session: Option<String>,
    pub summary: String,
    pub data: serde_json::Value,
}

impl NewEvent {
    pub fn new(kind: EventType, actor: Actor) -> Self {
        Self {
            kind,
            actor,
            session: None,
            summary: String::new(),
            data: serde_json::Value::Null,
        }
    }
    pub fn session(mut self, id: &str) -> Self {
        self.session = Some(id.into());
        self
    }
    pub fn summary(mut self, summary: impl Into<String>) -> Self {
        let summary: String = summary.into();
        self.summary = summary.chars().take(280).collect();
        self
    }
    pub fn data(mut self, data: serde_json::Value) -> Self {
        self.data = data;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_say_their_kind() {
        let id = new_id("thr");
        assert!(is_id("thr", &id));
        assert!(!is_id("ses", &id));
        assert!(!is_id("thr", "thr_SHOUTING00000"));
        assert!(!is_id("thr", "thr_short"));
    }

    #[test]
    fn event_types_use_dotted_names() {
        let json = serde_json::to_string(&EventType::GateOpened).unwrap();
        assert_eq!(json, "\"gate.opened\"");
    }

    #[test]
    fn agent_names_parse() {
        assert_eq!(AgentKind::parse("claude"), Some(AgentKind::ClaudeCode));
        assert_eq!(AgentKind::parse("codex"), Some(AgentKind::Codex));
        assert_eq!(AgentKind::parse("nope"), None);
    }
}
