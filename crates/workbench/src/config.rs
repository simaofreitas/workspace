//! Where the workbench keeps its files, and the optional `config.yaml` there.
//!
//! ```yaml
//! port: 7317
//! default_agent: claude
//! agents:
//!   claude: npx -y @agentclientprotocol/claude-agent-acp
//!   codex: npx -y @zed-industries/codex-acp
//!   agy: agy acp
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
}

#[derive(Debug, Default, Deserialize)]
struct File {
    port: Option<u16>,
    default_agent: Option<String>,
    #[serde(default)]
    agents: BTreeMap<String, String>,
    owner: Option<String>,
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
    }
}
