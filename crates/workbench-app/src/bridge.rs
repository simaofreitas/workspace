//! The app's link to the daemon: a Tokio thread that polls the thread list, follows the selected thread's event feed,
//! and carries out the person's actions. GPUI runs its own executor, so the two sides talk over channels.

use futures::channel::mpsc as ui;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::mpsc as net;
use workbench::client::Daemon;
use workbench::config::Config;
use workbench::schema::{Artifact, Event, EventType, Session, Thread};

/// What the daemon tells the app.
pub enum ToUi {
    Threads(Vec<Thread>),
    Detail(Box<Detail>),
    Event(Event),
    Status(Result<String, String>),
    Notice(String),
    Pipeline(workbench::pipeline::Status),
}

pub struct Detail {
    pub thread: Thread,
    pub sessions: Vec<Session>,
    pub artifacts: Vec<Artifact>,
}

/// What the person asks the daemon to do.
pub enum ToNet {
    Select(String),
    Decide {
        gate: String,
        choice: String,
    },
    Say {
        thread: String,
        role: Option<String>,
        text: String,
    },
    Stop(String),
    Ship(String),
    /// Sign in to the product pipeline in the browser.
    PipelineSignIn,
}

pub fn start(config: Config) -> (net::UnboundedSender<ToNet>, ui::UnboundedReceiver<ToUi>) {
    let (to_net, from_ui) = net::unbounded_channel();
    let (to_ui, from_net) = ui::unbounded();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().expect("a Tokio runtime");
        runtime.block_on(run(config, from_ui, to_ui));
    });
    (to_net, from_net)
}

async fn run(
    config: Config,
    mut from_ui: net::UnboundedReceiver<ToNet>,
    to_ui: ui::UnboundedSender<ToUi>,
) {
    let daemon = std::sync::Arc::new(Daemon::new(&config));
    let wb = which_wb();
    let status = match daemon.ensure_running_with(&config, &wb).await {
        Ok(()) => Ok(config.base_url()),
        Err(error) => Err(format!("{error:#}")),
    };
    let _ = to_ui.unbounded_send(ToUi::Status(status));
    if let Ok(pipeline) = daemon.pipeline().await {
        let _ = to_ui.unbounded_send(ToUi::Pipeline(pipeline));
    }

    let poller = {
        let (daemon, to_ui) = (daemon.clone(), to_ui.clone());
        tokio::spawn(async move {
            loop {
                if let Ok(threads) = daemon.threads().await {
                    let _ = to_ui.unbounded_send(ToUi::Threads(threads));
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        })
    };

    let mut following: Option<tokio::task::JoinHandle<()>> = None;
    while let Some(command) = from_ui.recv().await {
        let result = match command {
            ToNet::Select(thread) => {
                if let Some(task) = following.take() {
                    task.abort();
                }
                following = Some(tokio::spawn(follow(daemon.clone(), thread, to_ui.clone())));
                Ok(())
            }
            ToNet::Decide { gate, choice } => daemon.decide(&gate, &choice).await,
            ToNet::Say { thread, role, text } => daemon.say(&thread, role.as_deref(), &text).await,
            ToNet::Stop(thread) => daemon.stop(&thread).await,
            ToNet::Ship(thread) => daemon.ship(&thread, false).await.map(|shipped| {
                let _ = to_ui.unbounded_send(ToUi::Notice(format!("Opened {}", shipped.url)));
            }),
            ToNet::PipelineSignIn => {
                tokio::spawn(sign_in(config.clone(), daemon.clone(), to_ui.clone()));
                Ok(())
            }
        };
        if let Err(error) = result {
            let _ = to_ui.unbounded_send(ToUi::Notice(format!("{error:#}")));
        }
    }
    poller.abort();
}

/// Send the thread's details and every event from the start, live, refreshing the details when they change.
async fn follow(daemon: std::sync::Arc<Daemon>, thread: String, to_ui: ui::UnboundedSender<ToUi>) {
    let refresh = async |daemon: &Daemon| {
        if let (Ok(view), Ok(artifacts)) = (
            daemon.thread(&thread).await,
            daemon.artifacts(&thread).await,
        ) {
            let detail = Detail {
                thread: view.thread,
                sessions: view.sessions,
                artifacts,
            };
            let _ = to_ui.unbounded_send(ToUi::Detail(Box::new(detail)));
        }
    };
    refresh(&daemon).await;
    let events = to_ui.clone();
    let (changed, mut changes) = tokio::sync::mpsc::unbounded_channel::<()>();
    let watcher = {
        let daemon = daemon.clone();
        let thread = thread.clone();
        tokio::spawn(async move {
            let _ = daemon
                .follow(&thread, 0, |event| {
                    let structural = matches!(
                        event.kind,
                        EventType::SessionStarted
                            | EventType::SessionEnded
                            | EventType::StageStatus
                            | EventType::ArtifactCreated
                            | EventType::ThreadStatus
                            | EventType::ThreadShipped
                    );
                    let _ = events.unbounded_send(ToUi::Event(event));
                    if structural {
                        let _ = changed.send(());
                    }
                    Ok(true)
                })
                .await;
        })
    };
    while changes.recv().await.is_some() {
        refresh(&daemon).await;
    }
    watcher.abort();
}

/// Run the pipeline's sign-in in the browser, then tell the app it worked. It runs on its own task, so the app keeps
/// working while the person is in the browser.
async fn sign_in(config: Config, daemon: std::sync::Arc<Daemon>, to_ui: ui::UnboundedSender<ToUi>) {
    let notice = |text: String| {
        let _ = to_ui.unbounded_send(ToUi::Notice(text));
    };
    let sign_in = match workbench::pipeline::begin_sign_in(&config.pipeline.url).await {
        Ok(sign_in) => sign_in,
        Err(error) => return notice(format!("{error:#}")),
    };
    if !workbench::pipeline::open_in_browser(&sign_in.authorize_url) {
        notice(format!(
            "Open this address to sign in: {}",
            sign_in.authorize_url
        ));
    } else {
        notice("Finish signing in to the pipeline in your browser.".into());
    }
    match sign_in.finish(&config.home).await {
        Ok(_) => notice("Signed in to the product pipeline.".into()),
        Err(error) => notice(format!("{error:#}")),
    }
    if let Ok(status) = daemon.pipeline().await {
        let _ = to_ui.unbounded_send(ToUi::Pipeline(status));
    }
}

/// `wb` next to this binary, else on the PATH.
fn which_wb() -> PathBuf {
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("wb")));
    beside
        .filter(|path| path.exists())
        .unwrap_or_else(|| PathBuf::from("wb"))
}
