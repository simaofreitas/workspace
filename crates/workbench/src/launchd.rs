//! Start the daemon at login on macOS: a launchd user agent in `~/Library/LaunchAgents` that runs `wb daemon` and
//! starts it again if it stops.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The agent's launchd label, which is also its plist's file name.
pub const LABEL: &str = "ai.solea.workbench.daemon";

/// Set in the daemon's environment when launchd runs it, so it waits for the port rather than exiting when another
/// daemon already has it (launchd would only start it again, every few seconds).
pub const ENV_MARKER: &str = "WB_LAUNCHD";

/// `~/Library/LaunchAgents/<label>.plist`.
pub fn plist_path() -> Result<PathBuf> {
    Ok(dirs::home_dir()
        .context("no home directory")?
        .join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist")))
}

/// What the agent runs and with what.
pub struct Agent<'a> {
    /// The `wb` binary.
    pub wb: &'a Path,
    /// The daemon's log, stdout and stderr both.
    pub log: &'a Path,
    /// Environment the daemon gets. launchd starts it with almost none, so PATH (for git, gh and the agents' CLIs)
    /// and WB_HOME are copied from the shell that ran `wb daemon install`.
    pub env: Vec<(String, String)>,
}

/// The plist launchd reads.
pub fn plist(agent: &Agent) -> String {
    let mut env = String::new();
    for (key, value) in agent
        .env
        .iter()
        .chain(std::iter::once(&(ENV_MARKER.to_string(), "1".to_string())))
    {
        env.push_str(&format!(
            "        <key>{}</key>\n        <string>{}</string>\n",
            xml(key),
            xml(value)
        ));
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{label}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{wb}</string>
        <string>daemon</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>ThrottleInterval</key>
    <integer>10</integer>
    <key>ProcessType</key>
    <string>Interactive</string>
    <key>StandardOutPath</key>
    <string>{log}</string>
    <key>StandardErrorPath</key>
    <string>{log}</string>
    <key>EnvironmentVariables</key>
    <dict>
{env}    </dict>
</dict>
</plist>
"#,
        label = LABEL,
        wb = xml(&agent.wb.to_string_lossy()),
        log = xml(&agent.log.to_string_lossy()),
    )
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Whether the agent's plist is in place.
pub fn installed() -> bool {
    plist_path().map(|path| path.exists()).unwrap_or(false)
}

/// Write the plist and load it, replacing one already loaded. Returns the plist's path.
pub fn install(agent: &Agent) -> Result<PathBuf> {
    ensure_macos()?;
    let path = plist_path()?;
    std::fs::create_dir_all(path.parent().unwrap())?;
    if let Some(dir) = agent.log.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Unload an earlier version first: bootstrap refuses a label that is already loaded.
    let _ = launchctl(&["bootout", &service()?]);
    std::fs::write(&path, plist(agent)).with_context(|| format!("writing {}", path.display()))?;
    launchctl(&["bootstrap", &domain()?, &path.to_string_lossy()])?;
    Ok(path)
}

/// Unload the agent and remove its plist. Returns false if it wasn't installed.
pub fn uninstall() -> Result<bool> {
    ensure_macos()?;
    let path = plist_path()?;
    let loaded = launchctl(&["bootout", &service()?]).is_ok();
    let existed = path.exists();
    if existed {
        std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
    }
    Ok(loaded || existed)
}

fn ensure_macos() -> Result<()> {
    if !cfg!(target_os = "macos") {
        bail!("starting the daemon at login is only set up on macOS for now");
    }
    Ok(())
}

/// `gui/<uid>`: the logged-in user's launchd domain.
fn domain() -> Result<String> {
    let output = Command::new("id")
        .arg("-u")
        .output()
        .context("running id -u")?;
    let uid = String::from_utf8(output.stdout)?.trim().to_string();
    if !output.status.success() || uid.is_empty() {
        bail!("couldn't read your user id");
    }
    Ok(format!("gui/{uid}"))
}

fn service() -> Result<String> {
    Ok(format!("{}/{LABEL}", domain()?))
}

fn launchctl(args: &[&str]) -> Result<()> {
    let output = Command::new("launchctl")
        .args(args)
        .output()
        .context("running launchctl")?;
    if !output.status.success() {
        bail!(
            "launchctl {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_runs_the_daemon_with_keepalive_and_the_log() {
        let text = plist(&Agent {
            wb: Path::new("/Users/me/.cargo/bin/wb"),
            log: Path::new("/Users/me/.workbench/daemon.log"),
            env: vec![
                ("PATH".into(), "/opt/homebrew/bin:/usr/bin".into()),
                ("WB_HOME".into(), "/Users/me/R&D <wb>".into()),
            ],
        });
        assert!(text.contains("<string>ai.solea.workbench.daemon</string>"));
        assert!(
            text.contains(
                "<string>/Users/me/.cargo/bin/wb</string>\n        <string>daemon</string>"
            )
        );
        assert!(text.contains("<key>KeepAlive</key>\n    <true/>"));
        assert!(text.contains("<key>RunAtLoad</key>\n    <true/>"));
        assert_eq!(
            text.matches("<string>/Users/me/.workbench/daemon.log</string>")
                .count(),
            2
        );
        assert!(text.contains("<string>/opt/homebrew/bin:/usr/bin</string>"));
        assert!(text.contains("<string>/Users/me/R&amp;D &lt;wb&gt;</string>"));
        assert!(text.contains("<key>WB_LAUNCHD</key>\n        <string>1</string>"));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn install_says_macos_only_elsewhere() {
        let error = uninstall().unwrap_err().to_string();
        assert!(error.contains("only set up on macOS"));
    }
}
