//! `wb`: start agent threads, follow them live, answer their permission requests, and talk to them.

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::io::{BufRead, IsTerminal, Write};
use workbench::client::Daemon;
use workbench::config::Config;
use workbench::daemon::StartThread;
use workbench::schema::{Event, EventType};
use workbench::worktree::Base;

#[derive(Parser)]
#[command(
    name = "wb",
    version,
    about = "Run coding agents in threads, on your own machines and sign-ins"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Start a thread: an agent works on the task in its own git worktree.
    Start {
        /// What the agent should do.
        task: String,
        /// Work in this git repository (a new worktree is cut from its HEAD). Defaults to the current one.
        #[arg(long)]
        repo: Option<String>,
        /// Don't use a repository: the agent works in a scratch folder.
        #[arg(long, conflicts_with = "repo")]
        no_repo: bool,
        /// Which agent from the config: claude, codex, agy, or one you added.
        #[arg(long, short)]
        agent: Option<String>,
        /// Start from the commit your checkout is on, instead of the freshly fetched default branch.
        #[arg(long, conflicts_with = "from")]
        here: bool,
        /// Start from this branch, tag or commit instead of the freshly fetched default branch.
        #[arg(long)]
        from: Option<String>,
        /// Start it and return without following it.
        #[arg(long, short)]
        detach: bool,
    },
    /// List threads, most recent first.
    Threads,
    /// Follow a thread live, from the start or after a seq.
    Watch {
        thread: String,
        #[arg(long, default_value_t = 0)]
        after: u64,
    },
    /// Send the thread's agent a message.
    Say { thread: String, text: String },
    /// Stop the thread's agent.
    Stop { thread: String },
    /// Answer a permission request: allow, always, or deny.
    Gate { gate: String, choice: String },
    /// Run the daemon in the foreground. Other commands start it in the background when needed.
    Daemon,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let config = Config::load()?;
    if let Command::Daemon = cli.command {
        tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| "info".into()),
            )
            .init();
        return workbench::serve(config).await;
    }
    let daemon = Daemon::new(&config);
    daemon.ensure_running(&config).await?;
    match cli.command {
        Command::Start {
            task,
            repo,
            no_repo,
            agent,
            here,
            from,
            detach,
        } => {
            let repo = if no_repo {
                None
            } else {
                repo.or_else(current_repo)
            };
            let base = match (here, from) {
                (true, _) => Base::Here,
                (_, Some(name)) => Base::Ref(name),
                _ => Base::Default,
            };
            let thread = daemon
                .start(&StartThread {
                    task,
                    repo,
                    agent,
                    base,
                })
                .await?;
            println!("{}  {}", thread.id, thread.title);
            if !detach {
                follow(&daemon, &thread.id, 0, true).await?;
            }
        }
        Command::Threads => {
            for t in daemon.threads().await? {
                println!(
                    "{}  {:<8}  {:>4}  {}",
                    t.id,
                    status(&t.status),
                    t.seq,
                    t.title
                );
            }
        }
        Command::Watch { thread, after } => follow(&daemon, &thread, after, false).await?,
        Command::Say { thread, text } => {
            let seq = daemon.thread(&thread).await?.thread.seq;
            daemon.say(&thread, &text).await?;
            follow(&daemon, &thread, seq, true).await?;
        }
        Command::Stop { thread } => daemon.stop(&thread).await?,
        Command::Gate { gate, choice } => daemon.decide(&gate, &choice).await?,
        Command::Daemon => unreachable!(),
    }
    Ok(())
}

/// Print a thread's events as they come. With `until_turn_ends`, return once the agent finishes its turn.
async fn follow(daemon: &Daemon, thread: &str, after: u64, until_turn_ends: bool) -> Result<()> {
    let interactive = std::io::stdin().is_terminal();
    let mut gates = Vec::new();
    daemon
        .follow(thread, after, |event| {
            print_event(&event);
            if event.kind == EventType::GateOpened
                && let Some(gate) = event.data["gate"].as_str()
            {
                if interactive {
                    gates.push((gate.to_string(), event.seq));
                    return Ok(false);
                }
                println!("  answer with: wb gate {gate} allow|always|deny");
            }
            let state = event.data["status"].as_str().unwrap_or("");
            let finished = matches!(event.kind, EventType::ThreadStatus)
                && matches!(state, "done" | "failed" | "stopped");
            let turn_over =
                until_turn_ends && event.kind == EventType::ThreadStatus && is_turn_over(&event);
            Ok(!(finished || turn_over))
        })
        .await?;
    // The feed stops at a permission request so it can be answered here; then it carries on.
    if let Some((gate, seq)) = gates.pop()
        && interactive
    {
        let choice = ask("Allow? [y]es / [a]lways / [n]o: ")?;
        let choice = match choice.as_str() {
            "y" | "yes" => "allow",
            "a" | "always" => "always",
            _ => "deny",
        };
        daemon.decide(&gate, choice).await?;
        return Box::pin(follow(daemon, thread, seq, until_turn_ends)).await;
    }
    let view = daemon.thread(thread).await?;
    if status(&view.thread.status) == "waiting" {
        println!("\n  your turn: wb say {thread} \"...\"   ·   done: wb stop {thread}");
    }
    Ok(())
}

/// Whether this status event says the agent finished its turn and waits for the person, not for a permission answer.
fn is_turn_over(event: &Event) -> bool {
    event.data["status"] == "waiting" && event.data["session_status"] == "idle"
}

fn print_event(event: &Event) {
    let dim = |s: &str| format!("\x1b[2m{s}\x1b[0m");
    match event.kind {
        EventType::SessionMessage => print!("{}", event.data["text"].as_str().unwrap_or("")),
        EventType::SessionThought => print!("{}", dim(event.data["text"].as_str().unwrap_or(""))),
        EventType::SessionTool => {
            let status = event.data["status"].as_str().unwrap_or("");
            if !event.summary.is_empty() {
                println!("\n{}", dim(&format!("  ⏺ {} {}", event.summary, status)));
            }
        }
        EventType::SessionPlan => {
            println!("\n{}", dim("  plan:"));
            for entry in event.data["entries"].as_array().into_iter().flatten() {
                println!(
                    "{}",
                    dim(&format!(
                        "    [{}] {}",
                        entry["status"].as_str().unwrap_or(""),
                        entry["content"].as_str().unwrap_or("")
                    ))
                );
            }
        }
        EventType::GateOpened => println!("\n\x1b[33m  ? {}\x1b[0m", event.summary),
        EventType::GateDecided => println!("{}", dim(&format!("  → {}", event.summary))),
        EventType::UserMessage => println!(
            "\n\x1b[36m> {}\x1b[0m",
            event.data["text"].as_str().unwrap_or("")
        ),
        EventType::SessionStarted | EventType::SessionEnded => {
            println!("{}", dim(&format!("  {}", event.summary)))
        }
        EventType::ThreadStatus => {
            let status = event.data["status"].as_str().unwrap_or("");
            if matches!(status, "done" | "failed" | "stopped") {
                println!("\n{}", dim(&format!("  thread {status}")));
            }
        }
        EventType::ThreadCreated | EventType::IntegrationEvent => {}
    }
    let _ = std::io::stdout().flush();
}

fn status(status: &impl serde::Serialize) -> String {
    serde_json::to_value(status)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn current_repo() -> Option<String> {
    let cwd = std::env::current_dir().ok()?;
    workbench::worktree::repo_root(&cwd)
        .ok()
        .map(|p| p.to_string_lossy().into())
}

fn ask(question: &str) -> Result<String> {
    print!("{question}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_lowercase())
}
