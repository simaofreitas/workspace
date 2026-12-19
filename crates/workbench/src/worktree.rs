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

/// Where a thread starts.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "ref")]
pub enum Base {
    /// The remote's default branch, fetched first so it is up to date.
    #[default]
    Default,
    /// The commit the repository's checkout is on.
    Here,
    /// Any ref git can resolve, such as a branch, tag or sha.
    Ref(String),
}

/// The commit a thread starts from, and how it was found, as `origin/main` or `HEAD`.
pub fn resolve_base(repo: &Path, base: &Base) -> Result<(String, String)> {
    match base {
        Base::Here => Ok((head_sha(repo)?, "HEAD".into())),
        Base::Ref(name) => Ok((
            git(
                repo,
                &["rev-parse", "--verify", &format!("{name}^{{commit}}")],
            )?,
            name.clone(),
        )),
        Base::Default => {
            let Some((remote, branch)) = default_branch(repo) else {
                // No remote: the local main or master, else where the checkout is.
                for name in ["main", "master"] {
                    if let Ok(sha) = git(
                        repo,
                        &["rev-parse", "--verify", &format!("refs/heads/{name}")],
                    ) {
                        return Ok((sha, name.into()));
                    }
                }
                return Ok((head_sha(repo)?, "HEAD".into()));
            };
            if let Err(error) = git(repo, &["fetch", "--quiet", &remote, &branch]) {
                tracing::warn!(
                    "couldn't fetch {remote}/{branch}, starting from the last fetched copy: {error:#}"
                );
            }
            let name = format!("{remote}/{branch}");
            Ok((
                git(
                    repo,
                    &["rev-parse", "--verify", &format!("refs/remotes/{name}")],
                )?,
                name,
            ))
        }
    }
}

/// The remote and branch `origin/HEAD` points at, else `origin/main` or `origin/master` if they exist.
fn default_branch(repo: &Path) -> Option<(String, String)> {
    let remote = "origin".to_string();
    if git(repo, &["remote", "get-url", &remote]).is_err() {
        return None;
    }
    if let Ok(head) = git(
        repo,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    ) && let Some(branch) = head.strip_prefix("origin/")
    {
        return Some((remote, branch.into()));
    }
    for branch in ["main", "master"] {
        if git(
            repo,
            &["ls-remote", "--exit-code", "--heads", &remote, branch],
        )
        .is_ok()
        {
            return Some((remote, branch.into()));
        }
    }
    None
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

    fn commit(dir: &Path, message: &str) -> String {
        git(
            dir,
            &[
                "-c",
                "user.email=t@example.com",
                "-c",
                "user.name=T",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                message,
            ],
        )
        .unwrap();
        head_sha(dir).unwrap()
    }

    #[test]
    fn a_thread_starts_from_the_fetched_default_branch_unless_told_otherwise() {
        let upstream = tempfile::tempdir().unwrap();
        init_repo(upstream.path());
        let clone = tempfile::tempdir().unwrap();
        let local = clone.path().join("repo");
        let source = upstream.path().to_string_lossy().to_string();
        git(clone.path(), &["clone", "--quiet", &source, "repo"]).unwrap();
        // The local checkout moves on with its own work, and upstream gets a commit the clone hasn't fetched.
        git(&local, &["checkout", "--quiet", "-b", "my-work"]).unwrap();
        let mine = commit(&local, "mine");
        let latest = commit(upstream.path(), "upstream");

        assert_eq!(
            resolve_base(&local, &Base::Default).unwrap(),
            (latest, "origin/main".to_string())
        );
        assert_eq!(
            resolve_base(&local, &Base::Here).unwrap(),
            (mine.clone(), "HEAD".to_string())
        );
        assert_eq!(
            resolve_base(&local, &Base::Ref("my-work".into()))
                .unwrap()
                .0,
            mine
        );
    }

    #[test]
    fn without_a_remote_the_local_main_is_the_default() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        let main = head_sha(repo.path()).unwrap();
        git(repo.path(), &["checkout", "--quiet", "-b", "side"]).unwrap();
        commit(repo.path(), "side");
        assert_eq!(
            resolve_base(repo.path(), &Base::Default).unwrap(),
            (main, "main".to_string())
        );
    }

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
