//! A thread run end to end through the daemon's HTTP API, with the fake ACP agent standing in for Claude Code.

use std::process::Command;
use std::sync::Arc;
use workbench::client::Daemon as Client;
use workbench::config::Config;
use workbench::daemon::{Daemon, StartThread};
use workbench::schema::EventType;
use workbench::store::Store;

fn git(dir: &std::path::Path, args: &[&str]) {
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap()
            .success()
    );
}

async fn daemon(home: &std::path::Path) -> (Config, Arc<Daemon>) {
    std::fs::write(
        home.join("config.yaml"),
        format!("agents:\n  fake: {}\n", env!("CARGO_BIN_EXE_wb-fake-agent")),
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = Config::load_from(home.into()).unwrap();
    config.port = listener.local_addr().unwrap().port();
    let daemon = Daemon::new(config.clone(), Store::open(&config.db_path()).unwrap());
    let router = workbench::api::router(daemon.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (config, daemon)
}

fn turn_over(event: &workbench::schema::Event) -> bool {
    event.kind == EventType::ThreadStatus
        && event.data["status"] == "waiting"
        && event.data["session_status"] == "idle"
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_thread_runs_in_its_worktree_and_waits_for_permission() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "--quiet", "-b", "main"]);
    git(
        repo.path(),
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
    let (config, _daemon) = daemon(home.path()).await;
    let client = Client::new(&config);

    let thread = client
        .start(&StartThread {
            task: "add a greeting".into(),
            repo: Some(repo.path().to_string_lossy().into()),
            agent: Some("fake".into()),
            base: Default::default(),
        })
        .await
        .unwrap();

    // Follow until the permission request, answer it, then follow until the agent's turn is over.
    let mut gate = None;
    client
        .follow(&thread.id, 0, |event| {
            if event.kind == EventType::GateOpened {
                gate = event.data["gate"]
                    .as_str()
                    .map(|g| (g.to_string(), event.seq));
                return Ok(false);
            }
            Ok(true)
        })
        .await
        .unwrap();
    let (gate, asked_at) = gate.expect("the agent asked for permission");
    client.decide(&gate, "allow").await.unwrap();
    client
        .follow(&thread.id, asked_at, |event| Ok(!turn_over(&event)))
        .await
        .unwrap();

    let view = client.thread(&thread.id).await.unwrap();
    let tree = view.sessions[0].worktree.clone().expect("a worktree");
    let written =
        std::fs::read_to_string(std::path::Path::new(&tree.path).join("fake-agent.txt")).unwrap();
    assert_eq!(written.trim(), "add a greeting");
    assert!(
        !repo.path().join("fake-agent.txt").exists(),
        "the agent wrote in its worktree, not the main checkout"
    );

    // The whole story is in the events, numbered without gaps.
    let response = reqwest::get(format!(
        "{}/threads/{}/events",
        config.base_url(),
        thread.id
    ))
    .await
    .unwrap();
    let events: Vec<workbench::schema::Event> = response.json().await.unwrap();
    assert!(
        events
            .iter()
            .enumerate()
            .all(|(i, e)| e.seq == i as u64 + 1)
    );
    let text: String = events
        .iter()
        .filter(|e| e.kind == EventType::SessionMessage)
        .filter_map(|e| e.data["text"].as_str())
        .collect();
    assert!(text.contains("Looking at the task: add a greeting"));
    assert!(text.contains("Wrote fake-agent.txt"));

    // A follow-up message starts another turn, which asks again; stopping then ends the thread.
    let before = client.thread(&thread.id).await.unwrap().thread.seq;
    client.say(&thread.id, "again").await.unwrap();
    client
        .follow(&thread.id, before, |event| {
            Ok(event.kind != EventType::GateOpened)
        })
        .await
        .unwrap();
    client.stop(&thread.id).await.unwrap();
    client
        .follow(&thread.id, before, |event| {
            Ok(!(event.kind == EventType::ThreadStatus && event.data["status"] == "stopped"))
        })
        .await
        .unwrap();
    assert_eq!(
        client.thread(&thread.id).await.unwrap().thread.status,
        workbench::schema::ThreadStatus::Stopped
    );
}
