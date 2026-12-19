//! Threads run end to end through the daemon's HTTP API, with `wb-fake-agent` standing in for Claude Code and a fake
//! `gh` standing in for GitHub.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use workbench::client::Daemon as Client;
use workbench::config::Config;
use workbench::daemon::{Daemon, StartThread};
use workbench::schema::{Event, EventType, ThreadStatus};
use workbench::store::Store;
use workbench::worktree::Base;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "--quiet", "-b", "main"]);
    git(
        dir.path(),
        &[
            "-c",
            "user.email=t@example.com",
            "-c",
            "user.name=T",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "start",
        ],
    );
    dir
}

const THREADS: &str = r#"
threads:
  review:
    stages:
      - name: build
        roles:
          implementer: { agent: fake, auto_allow: true, publishes: note }
      - name: review
        parallel: true
        blind: true
        roles:
          first: { agent: fake, auto_allow: true, publishes: findings }
          second: { agent: fake, auto_allow: true, publishes: findings }
      - name: approve
        gate: true
"#;

async fn daemon(home: &Path, extra: &str) -> (Config, Arc<Daemon>) {
    let config_file = format!(
        "agents:\n  fake: {}\nwb: {}\n{extra}",
        env!("CARGO_BIN_EXE_wb-fake-agent"),
        env!("CARGO_BIN_EXE_wb")
    );
    std::fs::write(home.join("config.yaml"), format!("{config_file}{THREADS}")).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = Config::load_from(home.into()).unwrap();
    config.port = listener.local_addr().unwrap().port();
    let daemon = Daemon::new(config.clone(), Store::open(&config.db_path()).unwrap());
    let router = workbench::api::router(daemon.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (config, daemon)
}

fn start(repo: &Path, kind: Option<&str>, base: Base, task: &str) -> StartThread {
    StartThread {
        task: task.into(),
        repo: Some(repo.to_string_lossy().into()),
        agent: Some("fake".into()),
        base,
        kind: kind.map(str::to_string),
        work: None,
    }
}

fn turn_over(event: &Event) -> bool {
    event.kind == EventType::ThreadStatus
        && event.data["status"] == "waiting"
        && event.data["session_status"] == "idle"
}

fn ended(event: &Event) -> bool {
    event.kind == EventType::ThreadStatus
        && matches!(
            event.data["status"].as_str(),
            Some("done" | "failed" | "stopped")
        )
}

/// Follow until the next question, returning its gate id and seq; `None` if the thread ended first.
async fn next_question(client: &Client, thread: &str, after: u64) -> Option<(String, u64)> {
    let mut found = None;
    client
        .follow(thread, after, |event| {
            if event.kind == EventType::GateOpened {
                found = event.data["gate"]
                    .as_str()
                    .map(|g| (g.to_string(), event.seq));
                return Ok(false);
            }
            Ok(!ended(&event))
        })
        .await
        .unwrap();
    found
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_thread_runs_in_its_worktree_asks_permission_and_publishes() {
    let home = tempfile::tempdir().unwrap();
    let repo = repo();
    let (config, _daemon) = daemon(home.path(), "").await;
    let client = Client::new(&config);

    let thread = client
        .start(&start(repo.path(), None, Base::Default, "add a greeting"))
        .await
        .unwrap();
    let (gate, asked_at) = next_question(&client, &thread.id, 0)
        .await
        .expect("the agent asked for permission");
    client.decide(&gate, "allow").await.unwrap();
    client
        .follow(&thread.id, asked_at, |event| Ok(!turn_over(&event)))
        .await
        .unwrap();

    let view = client.thread(&thread.id).await.unwrap();
    let tree = view.sessions[0].worktree.clone().expect("a worktree");
    let written =
        std::fs::read_to_string(Path::new(&tree.path).join("fake-work-agent.txt")).unwrap();
    assert_eq!(written.trim(), "add a greeting");
    assert!(
        !repo.path().join("fake-work-agent.txt").exists(),
        "the agent wrote in its worktree, not the checkout"
    );

    // The agent published through the workbench MCP server it was given.
    let artifacts = client.artifacts(&thread.id).await.unwrap();
    assert_eq!(artifacts.len(), 1);
    assert_eq!(
        (artifacts[0].kind.as_str(), artifacts[0].role.as_str()),
        ("note", "agent")
    );

    let response = reqwest::get(format!(
        "{}/threads/{}/events",
        config.base_url(),
        thread.id
    ))
    .await
    .unwrap();
    let events: Vec<Event> = response.json().await.unwrap();
    assert!(
        events
            .iter()
            .enumerate()
            .all(|(i, e)| e.seq == i as u64 + 1),
        "events are numbered without gaps"
    );
    let tools: Vec<(&str, &str, &str)> = events
        .iter()
        .filter(|e| e.kind == EventType::SessionTool)
        .map(|e| {
            (
                e.summary.as_str(),
                e.data["detail"].as_str().unwrap_or(""),
                e.data["status"].as_str().unwrap_or(""),
            )
        })
        .collect();
    assert_eq!(
        &tools[..2],
        &[
            ("Terminal", "ls -a", "running"),
            ("Terminal", "ls -a", "done")
        ],
        "a tool call is recorded when it starts, with its command, and when it ends"
    );

    // A message starts another turn, which asks again; stopping ends the thread, keeping its work on the branch.
    let before = client.thread(&thread.id).await.unwrap().thread.seq;
    client.say(&thread.id, None, "again").await.unwrap();
    next_question(&client, &thread.id, before)
        .await
        .expect("asked again");
    client.stop(&thread.id).await.unwrap();
    client
        .follow(&thread.id, before, |event| Ok(!ended(&event)))
        .await
        .unwrap();
    let thread = client.thread(&thread.id).await.unwrap().thread;
    assert_eq!(thread.status, ThreadStatus::Done);
    let files = git(
        repo.path(),
        &["ls-tree", "--name-only", thread.branch.as_deref().unwrap()],
    );
    assert!(
        files.contains("fake-work-agent.txt"),
        "the agent's work is on the thread branch"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stages_hand_over_through_the_branch_and_artifacts_and_blind_reviewers_stay_blind() {
    let home = tempfile::tempdir().unwrap();
    let repo = repo();
    let (config, _daemon) = daemon(home.path(), "").await;
    let client = Client::new(&config);

    let thread = client
        .start(&start(
            repo.path(),
            Some("review"),
            Base::Default,
            "rename the module",
        ))
        .await
        .unwrap();
    let (gate, asked_at) = next_question(&client, &thread.id, 0)
        .await
        .expect("the approve gate");
    let view = client.thread(&thread.id).await.unwrap();
    let artifacts = client.artifacts(&thread.id).await.unwrap();

    // Build ran first and published its note; both reviewers read it, and neither saw the other's findings.
    let note = artifacts
        .iter()
        .find(|a| a.role == "implementer")
        .expect("implementer's note");
    let first = artifacts
        .iter()
        .find(|a| a.role == "first")
        .expect("first's findings");
    let second = artifacts
        .iter()
        .find(|a| a.role == "second")
        .expect("second's findings");
    assert_eq!(
        (first.kind.as_str(), second.kind.as_str()),
        ("findings", "findings")
    );
    assert!(first.body.contains(&note.id) && second.body.contains(&note.id));
    assert!(!first.body.contains(&second.id) && !second.body.contains(&first.id));

    // Each reviewer's worktree started from the build stage's work.
    for role in ["first", "second"] {
        let session = view.sessions.iter().find(|s| s.role == role).unwrap();
        let tree = PathBuf::from(&session.worktree.as_ref().unwrap().path);
        assert!(
            tree.join("fake-build-implementer.txt").exists(),
            "{role} sees the implementer's file"
        );
    }

    client.decide(&gate, "approve").await.unwrap();
    client
        .follow(&thread.id, asked_at, |event| Ok(!ended(&event)))
        .await
        .unwrap();
    let thread = client.thread(&thread.id).await.unwrap().thread;
    assert_eq!(thread.status, ThreadStatus::Done);
    let files = git(
        repo.path(),
        &["ls-tree", "--name-only", thread.branch.as_deref().unwrap()],
    );
    for file in [
        "fake-build-implementer.txt",
        "fake-review-first.txt",
        "fake-review-second.txt",
    ] {
        assert!(files.contains(file), "{file} merged into the thread branch");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shipping_opens_a_draft_and_a_thread_on_a_thread_becomes_a_stack() {
    let home = tempfile::tempdir().unwrap();
    // A repository with an origin, as a real clone has.
    let origin = tempfile::tempdir().unwrap();
    git(origin.path(), &["init", "--quiet", "--bare", "-b", "main"]);
    let seed = repo();
    git(
        seed.path(),
        &["push", "--quiet", &origin.path().to_string_lossy(), "main"],
    );
    let place = tempfile::tempdir().unwrap();
    git(
        place.path(),
        &["clone", "--quiet", &origin.path().to_string_lossy(), "repo"],
    );
    let checkout = place.path().join("repo");

    // A fake gh that records how it was called and prints a pull request link.
    let log = home.path().join("gh.log");
    let gh = home.path().join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\nprintf '%s ' \"$@\" | tr '\\n' ' ' >> '{log}'\necho >> '{log}'\nn=$(wc -l < '{log}' | tr -d ' ')\necho \"https://github.com/o/r/pull/$n\"\n",
            log = log.display()
        ),
    )
    .unwrap();
    Command::new("chmod").arg("+x").arg(&gh).status().unwrap();
    let (config, _daemon) = daemon(home.path(), &format!("gh: {}\n", gh.display())).await;
    let client = Client::new(&config);

    let finish = async |id: &str| {
        let (gate, at) = next_question(&client, id, 0)
            .await
            .expect("the approve gate");
        client.decide(&gate, "approve").await.unwrap();
        client
            .follow(id, at, |event| Ok(!ended(&event)))
            .await
            .unwrap();
    };

    let below = client
        .start(&start(
            &checkout,
            Some("review"),
            Base::Default,
            "first layer",
        ))
        .await
        .unwrap();
    finish(&below.id).await;
    let shipped = client.ship(&below.id, false).await.unwrap();
    assert_eq!(shipped.stacked_on, None);
    let branch = below.branch.clone().unwrap();
    assert_eq!(
        git(origin.path(), &["rev-parse", &branch]),
        git(&checkout, &["rev-parse", &branch]),
        "pushed"
    );

    let above = client
        .start(&start(
            &checkout,
            Some("review"),
            Base::Ref(branch.clone()),
            "second layer",
        ))
        .await
        .unwrap();
    finish(&above.id).await;
    let shipped = client.ship(&above.id, false).await.unwrap();
    assert_eq!(shipped.stacked_on.as_deref(), Some(branch.as_str()));

    let calls = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = calls.lines().map(str::trim_end).collect();
    assert!(lines[0].starts_with(&format!(
        "pr create --base main --head {branch} --title first layer"
    )));
    assert!(lines[0].ends_with("--draft"));
    let top = above.branch.unwrap();
    assert_eq!(lines[1], format!("stack link --base main {branch} {top}"));
    assert!(lines[2].starts_with(&format!("pr edit {top} --title second layer")));
    let view = client.thread(&above.id).await.unwrap();
    assert_eq!(view.thread.watches, vec![shipped.url]);
}
