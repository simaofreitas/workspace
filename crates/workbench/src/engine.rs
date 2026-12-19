//! Runs a thread through its stages. Each stage starts its roles' sessions, in parallel or one after another, each in
//! its own worktree cut from the thread branch as it stands. When the stage ends, whatever the agents left is
//! committed and brought into the thread branch, so the next stage starts from it. A gate stage waits for a person.

use crate::config::{RoleConfig, StageSpec, ThreadType};
use crate::daemon::Daemon;
use crate::pipeline;
use crate::runner::{self, McpLaunch, RunOptions};
use crate::schema::{
    Actor, Agent, AgentKind, Billing, EventType, NewEvent, SCHEMA_VERSION, Session, SessionStatus,
    StageStatus, ThreadStatus, Worktree, new_id,
};
use crate::worktree;
use anyhow::{Context, Result, anyhow};
use chrono::Utc;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;

/// The agent name a role uses: the thread's default agent where the type says `default`.
pub fn agent_for(spec: &str, default_agent: &str) -> String {
    if spec == "default" {
        default_agent.to_string()
    } else {
        spec.to_string()
    }
}

/// Run every stage of the thread, then record how it ended.
pub async fn run(
    daemon: Arc<Daemon>,
    thread: String,
    plan: ThreadType,
    task: String,
    default_agent: String,
) {
    let outcome = run_stages(&daemon, &thread, &plan, &task, &default_agent).await;
    match outcome {
        Ok(true) => daemon.set_thread_status(&thread, ThreadStatus::Done, None, json!("done")),
        Ok(false) => {
            daemon.set_thread_status(&thread, ThreadStatus::Stopped, None, json!("stopped"))
        }
        Err(error) => {
            let _ = daemon
                .store
                .update_thread(&thread, |t| t.status = ThreadStatus::Failed);
            let _ = daemon.emit(
                &thread,
                NewEvent::new(EventType::ThreadStatus, Actor::system())
                    .summary(format!("{error:#}"))
                    .data(json!({ "status": ThreadStatus::Failed, "session_status": "failed" })),
            );
        }
    }
}

/// `Ok(true)` when every stage finished, `Ok(false)` when a person stopped the thread or rejected a gate.
async fn run_stages(
    daemon: &Arc<Daemon>,
    thread: &str,
    plan: &ThreadType,
    task: &str,
    default_agent: &str,
) -> Result<bool> {
    for (index, stage) in plan.stages.iter().enumerate() {
        if daemon.is_stopping(thread) {
            return Ok(false);
        }
        daemon.set_stage(thread, index, StageStatus::Running);
        if stage.gate {
            let question = match plan.stages.get(index + 1) {
                Some(next) => format!("Approve the work so far and start {}?", next.name),
                None => "Approve the work and finish the thread?".to_string(),
            };
            if !daemon.stage_gate(thread, &stage.name, &question).await {
                daemon.set_stage(thread, index, StageStatus::Skipped);
                return Ok(false);
            }
            daemon.set_stage(thread, index, StageStatus::Done);
            continue;
        }
        match run_stage(daemon, thread, stage, task, default_agent).await {
            Ok(true) => daemon.set_stage(thread, index, StageStatus::Done),
            Ok(false) => {
                daemon.set_stage(thread, index, StageStatus::Skipped);
                return Ok(false);
            }
            Err(error) => {
                daemon.set_stage(thread, index, StageStatus::Failed);
                return Err(error.context(format!("stage {} failed", stage.name)));
            }
        }
    }
    Ok(true)
}

struct Prepared {
    session: Session,
    config: RoleConfig,
    command: String,
    cwd: PathBuf,
}

async fn run_stage(
    daemon: &Arc<Daemon>,
    thread: &str,
    stage: &StageSpec,
    task: &str,
    default_agent: &str,
) -> Result<bool> {
    let t = daemon
        .store
        .get_thread(thread)?
        .context("thread vanished")?;
    let repo = t.repo.as_ref().map(PathBuf::from);
    let base = match (&repo, &t.branch) {
        (Some(repo), Some(branch)) => Some(worktree::branch_head(repo, branch)?),
        _ => None,
    };

    let mut prepared = Vec::new();
    for (role, spec) in &stage.roles {
        let config = spec.config();
        let agent_name = agent_for(&config.agent, default_agent);
        let command = daemon
            .config
            .agents
            .get(&agent_name)
            .with_context(|| format!("no agent {agent_name}"))?
            .clone();
        let slot = format!("{}-{}", stage.name, role);
        let (cwd, tree): (PathBuf, Option<Worktree>) = match (&repo, &base) {
            (Some(repo), Some(sha)) => {
                let place = daemon.config.worktrees().join(thread).join(&slot);
                let tree = worktree::create(repo, &place, &format!("wbs/{thread}/{slot}"), sha)?;
                (place, Some(tree))
            }
            _ => {
                let place = daemon.config.scratch().join(thread);
                std::fs::create_dir_all(&place)?;
                (place, None)
            }
        };
        let session = Session {
            schema_version: SCHEMA_VERSION,
            id: new_id("ses"),
            thread: thread.into(),
            stage: stage.name.clone(),
            role: role.clone(),
            agent: Agent {
                kind: AgentKind::parse(&agent_name).unwrap_or(AgentKind::Custom),
                model: String::new(),
                billing: Billing::Subscription,
            },
            target: daemon.target.clone(),
            status: SessionStatus::Starting,
            worktree: tree,
            blind_to: vec![],
            acp_session: None,
            stop_reason: None,
            started_at: Utc::now(),
            ended_at: None,
        };
        prepared.push((
            Prepared {
                session,
                config,
                command,
                cwd,
            },
            agent_name,
        ));
    }
    if stage.blind {
        let ids: Vec<String> = prepared.iter().map(|(p, _)| p.session.id.clone()).collect();
        for (p, _) in &mut prepared {
            p.session.blind_to = ids
                .iter()
                .filter(|id| **id != p.session.id)
                .cloned()
                .collect();
        }
    }
    for (p, agent_name) in &prepared {
        daemon.store.put_session(&p.session)?;
        daemon
            .store
            .update_thread(thread, |t| t.sessions.push(p.session.id.clone()))?;
        daemon.emit(
            thread,
            NewEvent::new(EventType::SessionStarted, Actor::system())
                .session(&p.session.id)
                .summary(format!("{} as {} in {}", p.session.agent.kind.label(), p.session.role, p.cwd.display()))
                .data(json!({ "agent": agent_name, "role": p.session.role, "stage": stage.name, "cwd": p.cwd })),
        )?;
    }

    let prepared: Vec<Prepared> = prepared.into_iter().map(|(p, _)| p).collect();
    let mut outcomes = Vec::new();
    if stage.parallel {
        let runs = prepared
            .iter()
            .map(|p| run_session(daemon.clone(), thread, p, stage, task));
        outcomes = futures::future::join_all(runs).await;
    } else {
        for p in &prepared {
            if daemon.is_stopping(thread) {
                break;
            }
            outcomes.push(run_session(daemon.clone(), thread, p, stage, task).await);
        }
    }

    // Keep what the agents did, even when one of them failed, so the thread branch shows how far it got.
    if let (Some(repo), Some(branch)) = (&repo, &t.branch) {
        let merge = daemon.config.worktrees().join(thread).join("_merge");
        for p in &prepared {
            if let Some(tree) = &p.session.worktree {
                worktree::commit_all(&p.cwd, &format!("{}: {} work", stage.name, p.session.role))?;
                worktree::integrate(repo, branch, &tree.branch, &merge)?;
            }
        }
    }
    for (p, outcome) in prepared.iter().zip(&outcomes) {
        if let Err(error) = outcome {
            return Err(anyhow!("{} failed: {error:#}", p.session.role));
        }
    }
    let stopped = outcomes
        .iter()
        .any(|o| matches!(o, Ok(reason) if reason == "stopped"));
    Ok(!(stopped && !stage.interactive) && !(daemon.is_stopping(thread) && !stage.interactive))
}

async fn run_session(
    daemon: Arc<Daemon>,
    thread: &str,
    p: &Prepared,
    stage: &StageSpec,
    task: &str,
) -> Result<String> {
    let id = &p.session.id;
    let prompt = prompt_for(&daemon, id, &p.config, task)?;
    let wb = match &daemon.config.wb {
        Some(path) => path.clone(),
        None => std::env::current_exe()?,
    };
    let options = RunOptions {
        one_turn: !stage.interactive,
        auto_allow: p.config.auto_allow,
        mcp: Some(McpLaunch {
            command: wb,
            args: vec![
                "mcp".into(),
                "--url".into(),
                daemon.config.base_url(),
                "--session".into(),
                id.clone(),
            ],
        }),
    };
    let inbox = daemon.register_inbox(id);
    let outcome = runner::run(
        daemon.clone(),
        thread,
        id,
        &p.command,
        &p.cwd,
        &prompt,
        inbox,
        options,
    )
    .await;
    daemon.finish_session(thread, id, &outcome);
    outcome
}

/// The task as the person wrote it, with the role's instructions, why the work exists when the thread came from the
/// pipeline, the artifacts it can read, and what to publish. A role with none of those gets the task alone.
fn prompt_for(daemon: &Daemon, session: &str, role: &RoleConfig, task: &str) -> Result<String> {
    let visible = daemon.visible_artifacts(session)?;
    let (briefs, published): (Vec<_>, Vec<_>) = visible.iter().partition(|a| a.kind == "brief");
    if role.prompt.is_none() && role.publishes.is_none() && visible.is_empty() {
        return Ok(task.to_string());
    }
    let mut prompt = String::new();
    if let Some(instructions) = &role.prompt {
        prompt.push_str(instructions.trim());
        prompt.push_str("\n\n");
    }
    for brief in &briefs {
        let body: serde_json::Value = serde_json::from_str(&brief.body).unwrap_or_default();
        prompt.push_str(&format!(
            "Why this work exists, from the product pipeline (artifact {}):\n\n{}\n\n",
            brief.id,
            pipeline::brief_markdown(&body)
        ));
    }
    prompt.push_str("Task: ");
    prompt.push_str(task.trim());
    if !published.is_empty() {
        prompt.push_str(
            "\n\nWork already published on this thread. Read what you need with the workbench `read_artifact` tool:\n",
        );
        for artifact in &published {
            prompt.push_str(&format!(
                "- {}: {} from {}, \"{}\"\n",
                artifact.id, artifact.kind, artifact.role, artifact.title
            ));
        }
    }
    if let Some(kind) = &role.publishes {
        prompt.push_str(&format!(
            "\n\nWhen you're done, publish your {kind} with the workbench `publish_artifact` tool (kind: {kind})."
        ));
    }
    Ok(prompt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_roles_use_the_threads_agent() {
        assert_eq!(agent_for("default", "codex"), "codex");
        assert_eq!(agent_for("agy", "codex"), "agy");
    }
}
