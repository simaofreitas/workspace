//! A local agent workbench: threads of agent sessions, each in its own git worktree, run on your own machines with
//! your own Claude, ChatGPT or Google sign-in. A daemon keeps everything in one SQLite file and serves a small HTTP
//! API; the `wb` CLI, and later the desktop app, talk to it.

pub mod api;
pub mod client;
pub mod config;
pub mod daemon;
pub mod engine;
pub mod mcp;
pub mod pipeline;
pub mod runner;
pub mod schema;
pub mod store;
pub mod worktree;

use std::sync::Arc;

/// Run the daemon until the process ends.
pub async fn serve(config: config::Config) -> anyhow::Result<()> {
    let store = store::Store::open(&config.db_path())?;
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], config.port));
    let daemon = daemon::Daemon::new(config, store);
    let stopped = daemon.recover()?;
    if stopped > 0 {
        tracing::info!(
            "marked {stopped} threads stopped: their sessions ended with the last daemon"
        );
    }
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("workbench daemon on http://{addr}");
    axum::serve(listener, api::router(Arc::clone(&daemon))).await?;
    Ok(())
}
