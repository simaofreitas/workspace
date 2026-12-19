//! The CLI's side of the daemon's API, including following a thread's live feed.

use crate::config::Config;
use crate::daemon::{Shipped, StartThread};
use crate::schema::{Artifact, Event, Session, Thread};
use anyhow::{Context, Result, bail};
use futures::StreamExt;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::time::Duration;

pub struct Daemon {
    base: String,
    http: reqwest::Client,
}

#[derive(Deserialize)]
pub struct ThreadView {
    pub thread: Thread,
    pub sessions: Vec<Session>,
}

impl Daemon {
    pub fn new(config: &Config) -> Self {
        Self {
            base: config.base_url(),
            http: reqwest::Client::new(),
        }
    }

    pub async fn is_up(&self) -> bool {
        self.http
            .get(format!("{}/health", self.base))
            .timeout(Duration::from_millis(800))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
    }

    /// Start the daemon in the background if it isn't running, and wait for it to answer.
    pub async fn ensure_running(&self, config: &Config) -> Result<()> {
        self.ensure_running_with(config, &std::env::current_exe()?)
            .await
    }

    /// The same, starting the daemon with the given `wb` binary.
    pub async fn ensure_running_with(&self, config: &Config, wb: &std::path::Path) -> Result<()> {
        if self.is_up().await {
            return Ok(());
        }
        std::fs::create_dir_all(&config.home)?;
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(config.log_path())?;
        let mut command = std::process::Command::new(wb);
        command
            .arg("daemon")
            .stdin(std::process::Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        command.spawn().context("starting the daemon")?;
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if self.is_up().await {
                return Ok(());
            }
        }
        bail!(
            "the daemon didn't start; see {}",
            config.log_path().display()
        )
    }

    pub async fn start(&self, request: &StartThread) -> Result<Thread> {
        self.send(
            self.http
                .post(format!("{}/threads", self.base))
                .json(request),
        )
        .await
    }

    pub async fn threads(&self) -> Result<Vec<Thread>> {
        self.send(self.http.get(format!("{}/threads", self.base)))
            .await
    }

    pub async fn thread(&self, id: &str) -> Result<ThreadView> {
        self.send(self.http.get(format!("{}/threads/{id}", self.base)))
            .await
    }

    pub async fn say(&self, thread: &str, role: Option<&str>, text: &str) -> Result<()> {
        let body = serde_json::json!({ "text": text, "role": role });
        let _: serde_json::Value = self
            .send(
                self.http
                    .post(format!("{}/threads/{thread}/say", self.base))
                    .json(&body),
            )
            .await?;
        Ok(())
    }

    pub async fn ship(&self, thread: &str, ready: bool) -> Result<Shipped> {
        let body = serde_json::json!({ "ready": ready });
        self.send(
            self.http
                .post(format!("{}/threads/{thread}/ship", self.base))
                .json(&body),
        )
        .await
    }

    pub async fn artifacts(&self, thread: &str) -> Result<Vec<Artifact>> {
        self.send(
            self.http
                .get(format!("{}/threads/{thread}/artifacts", self.base)),
        )
        .await
    }

    pub async fn stop(&self, thread: &str) -> Result<()> {
        let _: serde_json::Value = self
            .send(
                self.http
                    .post(format!("{}/threads/{thread}/stop", self.base)),
            )
            .await?;
        Ok(())
    }

    pub async fn pipeline(&self) -> Result<crate::pipeline::Status> {
        self.send(self.http.get(format!("{}/pipeline", self.base)))
            .await
    }

    /// The pipeline's brief for a piece of work, or the person's own open issues, read by the daemon as them.
    pub async fn brief(&self, item: Option<&str>) -> Result<serde_json::Value> {
        let mut request = self.http.get(format!("{}/pipeline/brief", self.base));
        if let Some(item) = item {
            request = request.query(&[("item", item)]);
        }
        self.send(request).await
    }

    pub async fn decide(&self, gate: &str, choice: &str) -> Result<()> {
        let _: serde_json::Value = self
            .send(
                self.http
                    .post(format!("{}/gates/{gate}", self.base))
                    .json(&serde_json::json!({ "choice": choice })),
            )
            .await?;
        Ok(())
    }

    /// Call `on_event` for each of the thread's events after `after`, live, until it returns false.
    pub async fn follow(
        &self,
        thread: &str,
        after: u64,
        mut on_event: impl FnMut(Event) -> Result<bool>,
    ) -> Result<()> {
        let response = self
            .http
            .get(format!("{}/threads/{thread}/feed?after={after}", self.base))
            .send()
            .await
            .context("the daemon isn't answering; start it with `wb daemon`")?;
        if !response.status().is_success() {
            bail!("{}", error_of(response).await);
        }
        let mut bytes = response.bytes_stream();
        let mut buffer = String::new();
        while let Some(chunk) = bytes.next().await {
            buffer.push_str(&String::from_utf8_lossy(&chunk?));
            while let Some(end) = buffer.find("\n\n") {
                let frame: String = buffer.drain(..end + 2).collect();
                let data: String = frame
                    .lines()
                    .filter_map(|l| l.strip_prefix("data:"))
                    .map(str::trim_start)
                    .collect::<Vec<_>>()
                    .join("\n");
                if data.is_empty() {
                    continue;
                }
                let event: Event = serde_json::from_str(&data).context("reading an event")?;
                if !on_event(event)? {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    async fn send<T: DeserializeOwned>(&self, request: reqwest::RequestBuilder) -> Result<T> {
        let response = request
            .send()
            .await
            .context("the daemon isn't answering; start it with `wb daemon`")?;
        if !response.status().is_success() {
            bail!("{}", error_of(response).await);
        }
        Ok(response.json().await?)
    }
}

async fn error_of(response: reqwest::Response) -> String {
    let status = response.status();
    let body: serde_json::Value = response.json().await.unwrap_or_default();
    body["error"]
        .as_str()
        .map_or_else(|| format!("the daemon answered {status}"), str::to_string)
}
