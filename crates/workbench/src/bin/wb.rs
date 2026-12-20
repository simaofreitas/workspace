//! `wb`: start agent threads, follow them live, answer their questions, talk to them, and ship them as pull requests.

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::collections::HashMap;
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
    /// Start a thread: agents work on the task, each in its own git worktree.
    Start {
        /// What the agents should do. Optional with --work, whose brief then says it.
        #[arg(default_value = "")]
        task: String,
        /// Pick up a piece of work: an issue such as SOL-1234, a pull request (owner/repo#12 or its link), or a link
        /// to a pipeline change, Opportunity, Proposal or Signal. Its brief from the product pipeline goes to the
        /// agents with the task.
        #[arg(long, short)]
        work: Option<String>,
        /// A thread type from the config: task (one agent, the default), feature, or your own.
        #[arg(long = "type", short = 't')]
        kind: Option<String>,
        /// Work in this git repository. Defaults to the current one.
        #[arg(long)]
        repo: Option<String>,
        /// Don't use a repository: the agents work in a scratch folder.
        #[arg(long, conflicts_with = "repo")]
        no_repo: bool,
        /// Use this agent wherever the thread type says `default`: claude, codex, agy, or one you added.
        #[arg(long, short)]
        agent: Option<String>,
        /// Start from your checkout (its branch, if it's on one) instead of the freshly fetched default branch.
        /// Shipping then stacks the pull request on that branch.
        #[arg(long, conflicts_with = "from")]
        here: bool,
        /// Start from this branch, tag or commit, such as another thread's `wb/thr_…`. Shipping a thread started on a
        /// branch stacks its pull request on that branch's.
        #[arg(long)]
        from: Option<String>,
        /// Start it and return without following it.
        #[arg(long, short)]
        detach: bool,
    },
    /// List threads, most recent first.
    Threads,
    /// Show a thread's stages, sessions and artifacts.
    Thread { thread: String },
    /// Follow a thread live, from the start or after a seq.
    Watch {
        thread: String,
        #[arg(long, default_value_t = 0)]
        after: u64,
    },
    /// Send a message to the thread's agent, or to one role's.
    Say {
        thread: String,
        text: String,
        /// The role to talk to, such as implementer. Defaults to the newest running agent.
        #[arg(long)]
        to: Option<String>,
    },
    /// Stop the thread: its running agents and the stages after them.
    Stop { thread: String },
    /// Answer a question: allow, always or deny a permission request; approve or reject a stage.
    Gate { gate: String, choice: String },
    /// Read a thread's artifacts, or one of them.
    Artifacts { thread: String, id: Option<String> },
    /// Open the thread's pull request: a draft, stacked with `gh stack` when the thread started on another branch.
    Ship {
        thread: String,
        /// Ready for review rather than a draft.
        #[arg(long)]
        ready: bool,
    },
    /// Sign in to the product pipeline and read from it.
    Pipeline {
        #[command(subcommand)]
        command: PipelineCommand,
    },
    /// Run the daemon in the foreground. Other commands start it in the background when needed.
    Daemon {
        #[command(subcommand)]
        command: Option<DaemonCommand>,
    },
    /// The MCP server agents get as `workbench`. The daemon starts it; you don't need to.
    #[command(hide = true)]
    Mcp {
        #[arg(long)]
        url: String,
        #[arg(long)]
        session: String,
    },
}

#[derive(Subcommand)]
enum DaemonCommand {
    /// Start the daemon when you log in, and again if it stops (macOS: a launchd agent).
    Install,
    /// Stop starting it at login, and stop the one launchd runs.
    Uninstall,
}

#[derive(Subcommand)]
enum PipelineCommand {
    /// Sign in with your Solea Google account in the browser. The daemon then reads the pipeline as you.
    Login {
        /// Print the sign-in address instead of opening the browser.
        #[arg(long)]
        no_browser: bool,
    },
    /// Say whether you're signed in, and to which pipeline.
    Status,
    /// Forget the sign-in on this machine. Disconnect it on the pipeline's Tokens page to end it there too.
    Logout,
    /// Print the brief for a piece of work, or your open issues without one.
    Brief {
        item: Option<String>,
        /// The raw JSON rather than the text the agents get.
        #[arg(long)]
        json: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Command::Mcp { url, session } = &cli.command {
        return workbench::mcp::serve(url, session).await;
    }
    let config = Config::load()?;
    if let Command::Pipeline {
        command: PipelineCommand::Login { no_browser },
    } = &cli.command
    {
        return login(&config, *no_browser).await;
    }
    if let Command::Pipeline {
        command: PipelineCommand::Logout,
    } = &cli.command
    {
        if workbench::pipeline::Credentials::forget(&config.home)? {
            println!(
                "Signed out on this machine. Disconnect \"Solea workbench\" on the pipeline's Tokens page to end it there too."
            );
        } else {
            println!("You weren't signed in.");
        }
        return Ok(());
    }
    if let Command::Daemon {
        command: Some(command),
    } = &cli.command
    {
        return match command {
            DaemonCommand::Install => install_daemon(&config).await,
            DaemonCommand::Uninstall => {
                if workbench::launchd::uninstall()? {
                    println!(
                        "The daemon won't start at login any more, and the one launchd ran has stopped."
                    );
                } else {
                    println!("The daemon wasn't set to start at login.");
                }
                Ok(())
            }
        };
    }
    if let Command::Daemon { command: None } = cli.command {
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
            work,
            kind,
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
                    kind,
                    work,
                })
                .await?;
            println!("{}  {}  ({})", thread.id, thread.title, thread.kind);
            if let Some(from) = &thread.base_ref {
                println!(
                    "{}",
                    dim(&format!(
                        "  branch {} from {from}",
                        thread.branch.as_deref().unwrap_or("")
                    ))
                );
            }
            if !detach {
                follow(&daemon, &thread.id, 0, true).await?;
            }
        }
        Command::Threads => {
            for t in daemon.threads().await? {
                println!(
                    "{}  {:<8}  {:<8}  {:>4}  {}",
                    t.id,
                    label(&t.status),
                    t.kind,
                    t.seq,
                    t.title
                );
            }
        }
        Command::Thread { thread } => show(&daemon, &thread).await?,
        Command::Watch { thread, after } => follow(&daemon, &thread, after, false).await?,
        Command::Say { thread, text, to } => {
            let seq = daemon.thread(&thread).await?.thread.seq;
            daemon.say(&thread, to.as_deref(), &text).await?;
            follow(&daemon, &thread, seq, true).await?;
        }
        Command::Stop { thread } => daemon.stop(&thread).await?,
        Command::Gate { gate, choice } => daemon.decide(&gate, &choice).await?,
        Command::Artifacts { thread, id } => {
            for a in daemon.artifacts(&thread).await? {
                match &id {
                    Some(id) if *id == a.id => {
                        println!("# {}\n{} from {}\n\n{}", a.title, a.kind, a.role, a.body)
                    }
                    Some(_) => {}
                    None => println!("{}  {:<14}  {:<12}  {}", a.id, a.kind, a.role, a.title),
                }
            }
        }
        Command::Ship { thread, ready } => {
            let shipped = daemon.ship(&thread, ready).await?;
            match shipped.stacked_on {
                Some(below) => println!("{}  (stacked on {below})", shipped.url),
                None => println!("{}", shipped.url),
            }
        }
        Command::Pipeline { command } => match command {
            PipelineCommand::Status => {
                let status = daemon.pipeline().await?;
                if status.signed_in {
                    println!("Signed in to {}", status.url);
                } else {
                    println!("Not signed in to {}. Run: wb pipeline login", status.url);
                }
            }
            PipelineCommand::Brief { item, json } => {
                let brief = daemon.brief(item.as_deref()).await?;
                if json || item.is_none() {
                    println!("{}", serde_json::to_string_pretty(&brief)?);
                } else {
                    println!("{}", workbench::pipeline::brief_markdown(&brief));
                }
            }
            PipelineCommand::Login { .. } | PipelineCommand::Logout => unreachable!(),
        },
        Command::Daemon { .. } | Command::Mcp { .. } => unreachable!(),
    }
    Ok(())
}

async fn install_daemon(config: &Config) -> Result<()> {
    let wb = std::env::current_exe()?.canonicalize()?;
    let log = config.log_path();
    let mut env = vec![("HOME".to_string(), home_dir()?)];
    for key in ["PATH", "WB_HOME"] {
        if let Ok(value) = std::env::var(key) {
            env.push((key.to_string(), value));
        }
    }
    let daemon = Daemon::new(config);
    let already_up = daemon.is_up().await;
    let path = workbench::launchd::install(&workbench::launchd::Agent {
        wb: &wb,
        log: &log,
        env,
    })?;
    println!("The daemon now starts when you log in, and again if it stops.");
    println!("  agent: {}", path.display());
    println!("  runs:  {} daemon", wb.display());
    println!("  log:   {}", log.display());
    if wb.components().any(|part| part.as_os_str() == "target") {
        println!(
            "Note: this is a build in target/. Install it (cargo install --path crates/workbench) and run this again, or a rebuild changes what starts at login."
        );
    }
    if already_up {
        println!(
            "A daemon is already running, so it keeps going; launchd's takes over when it stops (or at your next login)."
        );
    } else {
        for _ in 0..50 {
            if daemon.is_up().await {
                println!("It's running now.");
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        println!("It hasn't answered yet; see the log if it doesn't.");
    }
    Ok(())
}

fn home_dir() -> Result<String> {
    Ok(std::env::var("HOME")?)
}

async fn show(daemon: &Daemon, id: &str) -> Result<()> {
    let view = daemon.thread(id).await?;
    let t = &view.thread;
    println!("{}  {}  ({}, {})", t.id, t.title, t.kind, label(&t.status));
    if let (Some(branch), Some(from)) = (&t.branch, &t.base_ref) {
        println!("  branch {branch} from {from}");
    }
    for url in &t.watches {
        println!("  pull request {url}");
    }
    println!("\n  stages");
    for stage in &t.stages {
        println!("    {:<10} {}", stage.name, label(&stage.status));
    }
    println!("\n  sessions");
    for s in &view.sessions {
        let place = s.worktree.as_ref().map(|w| w.path.as_str()).unwrap_or("");
        println!(
            "    {:<12} {:<12} {:<9} {}",
            s.role,
            s.agent.kind.label(),
            label(&s.status),
            place
        );
    }
    let artifacts = daemon.artifacts(id).await?;
    if !artifacts.is_empty() {
        println!("\n  artifacts");
        for a in artifacts {
            println!("    {}  {:<14} {:<12} {}", a.id, a.kind, a.role, a.title);
        }
    }
    Ok(())
}

/// Print a thread's events as they come. With `until_turn_ends`, return once an agent finishes a turn and waits for
/// you, or the thread ends. Questions are asked inline when there's a terminal to answer in.
async fn follow(daemon: &Daemon, thread: &str, after: u64, until_turn_ends: bool) -> Result<()> {
    let interactive = std::io::stdin().is_terminal();
    let mut roles: HashMap<String, String> = HashMap::new();
    if after > 0 {
        for s in daemon.thread(thread).await?.sessions {
            roles.insert(s.id, s.role);
        }
    }
    let mut speaker: Option<String> = None;
    let mut screen = Screen::default();
    let mut asked: Option<(String, u64, bool)> = None;
    daemon
        .follow(thread, after, |event| {
            if event.kind == EventType::SessionStarted
                && let (Some(session), Some(role)) = (&event.session, event.data["role"].as_str())
            {
                roles.insert(session.clone(), role.to_string());
            }
            if let Some(session) = &event.session
                && speaks(event.kind)
                && speaker.as_ref() != Some(session)
            {
                let role = roles
                    .get(session)
                    .cloned()
                    .unwrap_or_else(|| "agent".into());
                screen.close();
                println!("\n{}", bold(&format!("── {role}")));
                speaker = Some(session.clone());
            }
            screen.print(&event);
            if event.kind == EventType::GateOpened
                && let Some(gate) = event.data["gate"].as_str()
            {
                if interactive {
                    asked = Some((gate.to_string(), event.seq, event.data["stage"].is_string()));
                    return Ok(false);
                }
                println!("  answer with: wb gate {gate} allow|always|deny|approve|reject");
            }
            let state = event.data["status"].as_str().unwrap_or("");
            let finished = event.kind == EventType::ThreadStatus
                && matches!(state, "done" | "failed" | "stopped");
            let turn_over =
                until_turn_ends && event.kind == EventType::ThreadStatus && is_turn_over(&event);
            Ok(!(finished || turn_over))
        })
        .await?;
    screen.close();
    if let Some((gate, seq, stage)) = asked {
        let answer = if stage {
            ask("Approve? [y]es / [n]o: ")?
        } else {
            ask("Allow? [y]es / [a]lways / [n]o: ")?
        };
        let choice = match (answer.as_str(), stage) {
            ("y" | "yes", true) => "approve",
            (_, true) => "reject",
            ("y" | "yes", false) => "allow",
            ("a" | "always", false) => "always",
            _ => "deny",
        };
        daemon.decide(&gate, choice).await?;
        return Box::pin(follow(daemon, thread, seq, until_turn_ends)).await;
    }
    let view = daemon.thread(thread).await?;
    if label(&view.thread.status) == "waiting" {
        println!("\n  your turn: wb say {thread} \"...\"   ·   done: wb stop {thread}");
    }
    Ok(())
}

/// Events that come from one agent and get its role as a header.
fn speaks(kind: EventType) -> bool {
    matches!(
        kind,
        EventType::SessionMessage
            | EventType::SessionThought
            | EventType::SessionTool
            | EventType::SessionPlan
            | EventType::ArtifactCreated
    )
}

/// Whether this status event says an agent finished its turn and waits for the person, not for an answer.
fn is_turn_over(event: &Event) -> bool {
    event.data["status"] == "waiting" && event.data["session_status"] == "idle"
}

/// The terminal as `follow` writes to it. A tool line stays open while the tool runs, so its result can finish it.
#[derive(Default)]
struct Screen {
    open_tool: Option<String>,
    last_was_tool: bool,
}

impl Screen {
    /// End an open tool line before printing anything else.
    fn close(&mut self) {
        if self.open_tool.take().is_some() {
            println!();
        }
    }

    fn print(&mut self, event: &Event) {
        if event.kind == EventType::SessionTool {
            self.tool(event);
        } else {
            self.close();
            self.last_was_tool = false;
            print_event(event);
        }
        let _ = std::io::stdout().flush();
    }

    fn tool(&mut self, event: &Event) {
        let id = event.data["tool_call"].as_str().unwrap_or("").to_string();
        let mark = match event.data["status"].as_str().unwrap_or("") {
            "done" => "\x1b[32m✓\x1b[0m",
            "failed" => "\x1b[31m✗\x1b[0m",
            _ => "",
        };
        if !mark.is_empty() && self.open_tool.as_ref() == Some(&id) {
            println!("  {mark}");
            self.open_tool = None;
            return;
        }
        self.close();
        if !self.last_was_tool {
            println!();
        }
        self.last_was_tool = true;
        let line = match event.data["detail"].as_str() {
            Some(detail) => format!("  ⏺ {}  {detail}", event.summary),
            None => format!("  ⏺ {}", event.summary),
        };
        if mark.is_empty() {
            print!("{}", dim(&line));
            self.open_tool = Some(id);
        } else {
            println!("{}  {mark}", dim(&line));
        }
    }
}

fn print_event(event: &Event) {
    match event.kind {
        EventType::SessionMessage => print!("{}", event.data["text"].as_str().unwrap_or("")),
        EventType::SessionThought => print!("{}", dim(event.data["text"].as_str().unwrap_or(""))),
        EventType::SessionTool => {}
        EventType::SessionPlan => {
            println!("\n{}", dim("  plan:"));
            for entry in event.data["entries"].as_array().into_iter().flatten() {
                let (status, content) = (
                    entry["status"].as_str().unwrap_or(""),
                    entry["content"].as_str().unwrap_or(""),
                );
                println!("{}", dim(&format!("    [{status}] {content}")));
            }
        }
        EventType::ArtifactCreated => println!("\n\x1b[35m  ◆ published {}\x1b[0m", event.summary),
        EventType::GateOpened => println!("\n\x1b[33m  ? {}\x1b[0m", event.summary),
        EventType::GateDecided => println!("{}", dim(&format!("  → {}", event.summary))),
        EventType::UserMessage => println!(
            "\n\x1b[36m> {}\x1b[0m",
            event.data["text"].as_str().unwrap_or("")
        ),
        EventType::SessionStarted | EventType::SessionEnded => {
            println!("{}", dim(&format!("  {}", event.summary)))
        }
        EventType::StageStatus => {
            let status = event.data["status"].as_str().unwrap_or("");
            if status == "running" {
                println!(
                    "\n{}",
                    bold(&format!(
                        "▸ stage {}",
                        event.data["stage"].as_str().unwrap_or("")
                    ))
                );
            } else if status != "done" {
                println!("{}", dim(&format!("  stage {}", event.summary)));
            }
        }
        EventType::ThreadShipped => println!("\n\x1b[32m  ⇡ {}\x1b[0m", event.summary),
        EventType::ThreadStatus => {
            let status = event.data["status"].as_str().unwrap_or("");
            if matches!(status, "done" | "failed" | "stopped") {
                let detail = if event.summary.is_empty() {
                    String::new()
                } else {
                    format!(": {}", event.summary)
                };
                println!("\n{}", dim(&format!("  thread {status}{detail}")));
            }
        }
        EventType::ThreadCreated | EventType::IntegrationEvent => {}
    }
}

fn dim(s: &str) -> String {
    format!("\x1b[2m{s}\x1b[0m")
}

fn bold(s: &str) -> String {
    format!("\x1b[1m{s}\x1b[0m")
}

fn label(value: &impl serde::Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

async fn login(config: &Config, no_browser: bool) -> Result<()> {
    let sign_in = workbench::pipeline::begin_sign_in(&config.pipeline.url).await?;
    let opened = !no_browser && workbench::pipeline::open_in_browser(&sign_in.authorize_url);
    if opened {
        println!("Opened the pipeline's sign-in in your browser. Waiting for you to allow it…");
    } else {
        println!(
            "Open this address to sign in, then allow the workbench:\n\n  {}\n",
            sign_in.authorize_url
        );
    }
    let credentials = sign_in.finish(&config.home).await?;
    println!("Signed in to {}.", credentials.url);
    Ok(())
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
