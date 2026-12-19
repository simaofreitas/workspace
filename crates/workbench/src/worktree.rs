//! Git worktrees: each session gets its own, cut from the thread's base commit, so parallel agents never write over
//! each other's files.

use crate::schema::Worktree;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The top of the git repository that holds `path`.
pub fn repo_root(path: &Path) -> Result<PathBuf> {
    let out = git(path, &["rev-parse", "--show-toplevel"])?;
    Ok(PathBuf::from(out))
}

pub fn head_sha(repo: &Path) -> Result<String> {
    git(repo, &["rev-parse", "HEAD"])
}

/// Make a worktree at `path` on a new branch `branch`, starting at `base_sha`.
pub fn create(repo: &Path, path: &Path, branch: &str, base_sha: &str) -> Result<Worktree> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let target = path.to_string_lossy();
    git(
        repo,
        &[
            "worktree", "add", "--quiet", "-b", branch, &target, base_sha,
        ],
    )?;
    Ok(Worktree {
        repo: repo.to_string_lossy().into(),
        path: target.into(),
        branch: branch.into(),
        base_sha: base_sha.into(),
    })
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .with_context(|| format!("running git {}", args.join(" ")))?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
pub(crate) fn init_repo(dir: &Path) {
    for args in [
        vec!["init", "--quiet", "-b", "main"],
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "user.name", "Test"],
        vec!["commit", "--quiet", "--allow-empty", "-m", "start"],
    ] {
        git(dir, &args).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_starts_at_the_base_commit_on_its_own_branch() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        let root = repo_root(repo.path()).unwrap();
        let sha = head_sha(&root).unwrap();
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("thr_x/implement");
        let tree = create(&root, &path, "wb/thr_x/implement", &sha).unwrap();
        assert_eq!(head_sha(&path).unwrap(), sha);
        assert_eq!(
            git(&path, &["branch", "--show-current"]).unwrap(),
            tree.branch
        );
    }
}
