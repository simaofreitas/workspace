//! Where the workbench keeps its files, and the optional `config.yaml` there.
//!
//! ```yaml
//! port: 7317
//! default_agent: claude
//! agents:
//!   claude: npx -y @agentclientprotocol/claude-agent-acp
//!   codex: npx -y @zed-industries/codex-acp
//!   agy: agy acp
//! threads:
//!   review:
//!     stages:
//!       - name: review
//!         parallel: true
//!         blind: true
//!         roles:
//!           reviewer: { agent: claude, publishes: findings }
//!           second: { agent: codex, publishes: findings }
//!       - name: merge
//!         roles:
//!           checker: { agent: claude, publishes: review }
//! pipeline:
//!   url: https://productpipeline.solea.ai
//!   brief_on_start: true
//! ```

use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::PathBuf;

use std::process::Command;

pub const DEFAULT_PORT: u16 = 7317;

#[derive(Debug, Clone)]
pub struct Config {
    pub home: PathBuf,
    pub port: u16,
    pub default_agent: String,
    /// Agent name -> the command that starts it as an ACP agent.
    pub agents: BTreeMap<String, String>,
    /// Who threads started on this machine belong to: `git config user.email`, else the login name.
    pub owner: String,
    /// Thread types by name: the built-in `task` and `feature`, plus any the file adds or replaces.
    pub threads: BTreeMap<String, ThreadType>,
    /// The `wb` binary agents start as their workbench MCP server. Defaults to the running one.
    pub wb: Option<PathBuf>,
    /// The `gh` command used to open pull requests and stacks.
    pub gh: String,
    pub pipeline: PipelineConfig,
}

/// The product pipeline the daemon signs in to, and what it reads from it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PipelineConfig {
    pub url: String,
    /// Read the work's brief when a thread starts from an issue, pull request or pipeline link, and give it to the
    /// agents with the task.
    pub brief_on_start: bool,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            url: crate::pipeline::DEFAULT_URL.into(),
            brief_on_start: true,
        }
    }
}

/// How a kind of thread runs: its stages in order.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ThreadType {
    pub stages: Vec<StageSpec>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct StageSpec {
    pub name: String,
    /// Role name -> who fills it. Empty for a gate.
    #[serde(default)]
    pub roles: BTreeMap<String, RoleSpec>,
    /// Run the roles at the same time rather than one after another.
    #[serde(default)]
    pub parallel: bool,
    /// The roles don't see each other's artifacts until a later stage.
    #[serde(default)]
    pub blind: bool,
    /// A person approves before the thread goes on. A gate stage has no roles.
    #[serde(default)]
    pub gate: bool,
    /// The agents stay open for `wb say` until stopped, instead of finishing after one turn.
    #[serde(default)]
    pub interactive: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum RoleSpec {
    /// Just the agent's name: `implementer: claude`.
    Agent(String),
    Full(RoleConfig),
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RoleConfig {
    pub agent: String,
    /// What the role does, added to the prompt before the task.
    #[serde(default)]
    pub prompt: Option<String>,
    /// The artifact kind the role is asked to publish, such as `plan`, `findings` or `review`.
    #[serde(default)]
    pub publishes: Option<String>,
    /// Answer this role's permission requests with "allow once" without asking. Only for roles you trust to act
    /// alone in their worktree.
    #[serde(default)]
    pub auto_allow: bool,
}

impl RoleSpec {
    pub fn config(&self) -> RoleConfig {
        match self {
            Self::Agent(agent) => RoleConfig {
                agent: agent.clone(),
                prompt: None,
                publishes: None,
                auto_allow: false,
            },
            Self::Full(config) => config.clone(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct File {
    port: Option<u16>,
    default_agent: Option<String>,
    #[serde(default)]
    agents: BTreeMap<String, String>,
    owner: Option<String>,
    #[serde(default)]
    threads: BTreeMap<String, ThreadType>,
    wb: Option<PathBuf>,
    gh: Option<String>,
    #[serde(default)]
    pipeline: PipelineConfig,
}

impl Config {
    /// `$WB_HOME`, else `~/.workbench`, with `config.yaml` read from there if it exists.
    pub fn load() -> Result<Self> {
        let home = match std::env::var_os("WB_HOME") {
            Some(home) => PathBuf::from(home),
            None => dirs::home_dir()
                .context("no home directory")?
                .join(".workbench"),
        };
        Self::load_from(home)
    }

    pub fn load_from(home: PathBuf) -> Result<Self> {
        let path = home.join("config.yaml");
        let file: File = if path.exists() {
            let text = std::fs::read_to_string(&path)?;
            serde_yaml::from_str(&text).with_context(|| format!("reading {}", path.display()))?
        } else {
            File::default()
        };
        let mut agents = default_agents();
        agents.extend(file.agents);
        let mut threads = default_threads();
        threads.extend(file.threads);
        Ok(Self {
            home,
            port: std::env::var("WB_PORT")
                .ok()
                .and_then(|p| p.parse().ok())
                .or(file.port)
                .unwrap_or(DEFAULT_PORT),
            default_agent: file.default_agent.unwrap_or_else(|| "claude".into()),
            agents,
            owner: file.owner.unwrap_or_else(owner_from_git),
            threads,
            wb: file.wb,
            gh: file.gh.unwrap_or_else(|| "gh".into()),
            pipeline: file.pipeline,
        })
    }

    pub fn db_path(&self) -> PathBuf {
        self.home.join("workbench.db")
    }

    pub fn worktrees(&self) -> PathBuf {
        self.home.join("worktrees")
    }

    pub fn scratch(&self) -> PathBuf {
        self.home.join("scratch")
    }

    pub fn log_path(&self) -> PathBuf {
        self.home.join("daemon.log")
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

fn default_agents() -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "claude".into(),
            "npx -y @agentclientprotocol/claude-agent-acp".into(),
        ),
        ("codex".into(), "npx -y @zed-industries/codex-acp".into()),
        ("agy".into(), "agy acp".into()),
    ])
}

/// `task`: one agent you talk to until you stop it. `feature`: a plan, an implementation, a review by a second
/// agent, and your approval.
fn default_threads() -> BTreeMap<String, ThreadType> {
    let yaml = r#"
task:
  stages:
    - name: work
      interactive: true
      roles:
        agent: { agent: default }
feature:
  stages:
    - name: plan
      roles:
        planner:
          agent: default
          publishes: plan
          prompt: Plan the change before anyone writes code. Read the code it touches, then publish the plan as a plan artifact. Don't change any files.
    - name: implement
      roles:
        implementer:
          agent: default
          prompt: Implement the published plan, with tests. Commit your work. Then publish a short note of what you did and anything you left out.
          publishes: note
    - name: review
      roles:
        reviewer:
          agent: codex
          publishes: findings
          prompt: Review the implementation on this branch against the plan. Don't change files. Publish your findings, each with its file, line and severity.
    - name: approve
      gate: true
"#;
    serde_yaml::from_str(yaml).expect("built-in thread types parse")
}

fn owner_from_git() -> String {
    Command::new("git")
        .args(["config", "--get", "user.email"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|email| !email.is_empty())
        .or_else(|| std::env::var("USER").ok())
        .unwrap_or_else(|| "me".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_thread_types_parse() {
        let config = Config::load_from(tempfile::tempdir().unwrap().path().into()).unwrap();
        let feature = &config.threads["feature"];
        assert_eq!(feature.stages.len(), 4);
        assert!(feature.stages[3].gate);
        assert_eq!(
            feature.stages[1].roles["implementer"]
                .config()
                .publishes
                .as_deref(),
            Some("note")
        );
        assert!(config.threads["task"].stages[0].interactive);
    }

    #[test]
    fn config_file_adds_to_the_default_agents() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("config.yaml"),
            "agents:\n  fake: wb-fake-agent\nport: 9999\n",
        )
        .unwrap();
        let config = Config::load_from(home.path().into()).unwrap();
        assert_eq!(config.agents["fake"], "wb-fake-agent");
        assert!(config.agents.contains_key("claude"));
        assert_eq!(config.pipeline, PipelineConfig::default());
    }

    #[test]
    fn config_file_can_point_at_another_pipeline() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("config.yaml"),
            "pipeline:\n  url: http://localhost:8000\n  brief_on_start: false\n",
        )
        .unwrap();
        let config = Config::load_from(home.path().into()).unwrap();
        assert_eq!(config.pipeline.url, "http://localhost:8000");
        assert!(!config.pipeline.brief_on_start);
    }
}
