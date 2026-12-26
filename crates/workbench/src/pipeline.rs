//! The product pipeline, reached through its MCP server. The daemon signs in once per person with the server's OAuth
//! (dynamic registration, PKCE, one-hour access tokens and rotating refresh tokens) and calls its tools as that person.
//! Agents never see the token: the daemon reads what they need and hands it to them as artifacts.
//!
//! `wb pipeline login` runs the sign-in and writes `pipeline.json` (owner-only) in the workbench home. From then on
//! only the daemon refreshes it, since each refresh token works once.

pub mod proposed;
pub mod today;

use crate::schema::{Origin, OriginKind, PipelineWrite, SCHEMA_VERSION, WriteState, new_id};
use crate::store::Store;
use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Duration, Utc};
use rand::Rng;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;

pub const DEFAULT_URL: &str = "https://productpipeline.solea.ai";
const CLIENT_NAME: &str = "Solea workbench";
const SCOPE: &str = "pipeline";
const PROTOCOL: &str = "2025-06-18";
/// How long a person has to finish signing in in the browser.
const SIGN_IN_WAIT: std::time::Duration = std::time::Duration::from_secs(300);
/// Refresh an access token this long before it runs out.
const REFRESH_EARLY: Duration = Duration::seconds(60);

/// What the workbench keeps of a sign-in: who the server is, the client it registered as, and the tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Credentials {
    pub url: String,
    pub client_id: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: DateTime<Utc>,
}

impl Credentials {
    pub fn path(home: &Path) -> PathBuf {
        home.join("pipeline.json")
    }

    pub fn load(home: &Path) -> Result<Option<Self>> {
        let path = Self::path(home);
        if !path.exists() {
            return Ok(None);
        }
        let text = std::fs::read_to_string(&path)?;
        Ok(Some(
            serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))?,
        ))
    }

    /// Write the file readable by its owner only.
    pub fn save(&self, home: &Path) -> Result<()> {
        std::fs::create_dir_all(home)?;
        let path = Self::path(home);
        let text = serde_json::to_string_pretty(self)?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        use std::io::Write;
        options.open(&path)?.write_all(text.as_bytes())?;
        Ok(())
    }

    pub fn forget(home: &Path) -> Result<bool> {
        let path = Self::path(home);
        if path.exists() {
            std::fs::remove_file(path)?;
            return Ok(true);
        }
        Ok(false)
    }
}

#[derive(Deserialize)]
struct ServerMetadata {
    authorization_endpoint: String,
    token_endpoint: String,
    registration_endpoint: String,
}

#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: String,
    expires_in: i64,
}

#[derive(Deserialize)]
struct Registered {
    client_id: String,
}

/// A sign-in under way: the address to open in the browser, then `finish` waits for the browser to come back.
pub struct SignIn {
    pub authorize_url: String,
    url: String,
    listener: tokio::net::TcpListener,
    redirect_uri: String,
    client_id: String,
    verifier: String,
    state: String,
    token_endpoint: String,
}

/// Register this machine as an OAuth client of the pipeline and prepare the browser sign-in.
pub async fn begin_sign_in(url: &str) -> Result<SignIn> {
    let url = url.trim_end_matches('/').to_string();
    let http = reqwest::Client::new();
    let metadata: ServerMetadata = http
        .get(format!("{url}/.well-known/oauth-authorization-server"))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .with_context(|| format!("reaching the pipeline at {url}"))?
        .json()
        .await
        .context("reading the pipeline's sign-in settings")?;
    // RFC 8252: a loopback redirect on a port of our choosing; the server accepts any port for 127.0.0.1.
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let redirect_uri = format!(
        "http://127.0.0.1:{}/callback",
        listener.local_addr()?.port()
    );
    let registered: Registered = http
        .post(&metadata.registration_endpoint)
        .json(&json!({
            "client_name": CLIENT_NAME,
            "redirect_uris": [redirect_uri],
            "token_endpoint_auth_method": "none",
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
        }))
        .send()
        .await?
        .error_for_status()
        .context("registering the workbench with the pipeline")?
        .json()
        .await?;
    let verifier = random_token(64);
    let state = random_token(24);
    let authorize_url = Url::parse_with_params(
        &metadata.authorization_endpoint,
        &[
            ("response_type", "code"),
            ("client_id", registered.client_id.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("code_challenge", challenge(&verifier).as_str()),
            ("code_challenge_method", "S256"),
            ("state", state.as_str()),
            ("scope", SCOPE),
            ("resource", format!("{url}/mcp").as_str()),
        ],
    )?
    .to_string();
    Ok(SignIn {
        authorize_url,
        url,
        listener,
        redirect_uri,
        client_id: registered.client_id,
        verifier,
        state,
        token_endpoint: metadata.token_endpoint,
    })
}

impl SignIn {
    /// Wait for the browser to come back with a code, swap it for tokens and keep them in `home`.
    pub async fn finish(self, home: &Path) -> Result<Credentials> {
        let query = tokio::time::timeout(SIGN_IN_WAIT, callback(&self.listener))
            .await
            .context("the sign-in took longer than five minutes; run it again")??;
        let params: std::collections::HashMap<String, String> =
            Url::parse(&format!("http://x{query}"))?
                .query_pairs()
                .into_owned()
                .collect();
        if params.get("state") != Some(&self.state) {
            bail!("the browser came back from a different sign-in; run it again");
        }
        if let Some(error) = params.get("error") {
            let why = params.get("error_description").cloned().unwrap_or_default();
            bail!("the pipeline turned the sign-in down: {error} {why}");
        }
        let code = params
            .get("code")
            .context("the browser came back without a code")?;
        let tokens: Tokens = reqwest::Client::new()
            .post(&self.token_endpoint)
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code.as_str()),
                ("redirect_uri", self.redirect_uri.as_str()),
                ("client_id", self.client_id.as_str()),
                ("code_verifier", self.verifier.as_str()),
            ])
            .send()
            .await?
            .error_for_status()
            .context("swapping the sign-in code for tokens")?
            .json()
            .await?;
        let credentials = Credentials {
            url: self.url,
            client_id: self.client_id,
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
            expires_at: Utc::now() + Duration::seconds(tokens.expires_in),
        };
        credentials.save(home)?;
        Ok(credentials)
    }
}

/// Answer one request on the loopback listener and return its path and query. Requests that aren't the callback,
/// such as a browser asking for a favicon, get a 404 and the wait goes on.
async fn callback(listener: &tokio::net::TcpListener) -> Result<String> {
    loop {
        let (mut socket, _) = listener.accept().await?;
        let mut buffer = vec![0u8; 8192];
        let read = socket.read(&mut buffer).await?;
        let request = String::from_utf8_lossy(&buffer[..read]);
        let target = request
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or("")
            .to_string();
        if !target.starts_with("/callback") {
            let _ = socket
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
            continue;
        }
        let page = "<!doctype html><meta charset=utf-8><title>Workbench</title>\
            <body style=\"font:16px system-ui;margin:4rem\">Signed in to the product pipeline. You can close this tab.";
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
            page.len()
        );
        let _ = socket.write_all(reply.as_bytes()).await;
        return Ok(target);
    }
}

/// Open an address in the person's browser.
pub fn open_in_browser(url: &str) -> bool {
    let command = if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg(url).status()
    } else if cfg!(target_os = "windows") {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .status()
    } else {
        std::process::Command::new("xdg-open").arg(url).status()
    };
    command.is_ok_and(|status| status.success())
}

fn random_token(length: usize) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";
    let mut rng = rand::rng();
    (0..length)
        .map(|_| ALPHABET[rng.random_range(0..ALPHABET.len())] as char)
        .collect()
}

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Where the sign-in stands, as `wb pipeline status` and the app show it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Status {
    pub url: String,
    pub signed_in: bool,
}

/// What the console answered one of its calls with.
pub struct ConsoleAnswer {
    pub status: u16,
    pub content_type: String,
    pub body: axum::body::Bytes,
}

/// The daemon's link to the pipeline. It refreshes tokens on its own, one call at a time.
pub struct Client {
    home: PathBuf,
    url: String,
    http: reqwest::Client,
    credentials: Mutex<()>,
}

impl Client {
    pub fn new(home: PathBuf, url: &str) -> Self {
        Self {
            home,
            url: url.trim_end_matches('/').to_string(),
            http: reqwest::Client::new(),
            credentials: Mutex::new(()),
        }
    }

    pub fn status(&self) -> Status {
        let signed_in = Credentials::load(&self.home)
            .ok()
            .flatten()
            .is_some_and(|c| c.url == self.url);
        Status {
            url: self.url.clone(),
            signed_in,
        }
    }

    /// The brief for a piece of work (`SOL-1234`, `owner/repo#123`, or a link to a change, Opportunity, Proposal or
    /// Signal), or without one the person's own open Linear issues.
    pub async fn work_brief(&self, item: Option<&str>) -> Result<Value> {
        let arguments = match item {
            Some(item) => json!({ "item": pipeline_item(item) }),
            None => json!({}),
        };
        self.call_tool("get_work_brief", arguments).await
    }

    /// A Proposal's status as the pipeline has it now.
    async fn proposal_status(&self, id: &str) -> Result<String> {
        let mut arguments = json!({ "limit": 200 });
        loop {
            let page = self.call_tool("list_proposals", arguments.clone()).await?;
            let found = page["proposals"]
                .as_array()
                .and_then(|all| all.iter().find(|p| p["id"] == id));
            if let Some(proposal) = found {
                return Ok(proposal["status"].as_str().unwrap_or("").to_string());
            }
            match page["next_cursor"].as_str() {
                Some(cursor) => arguments["cursor"] = json!(cursor),
                None => bail!("the pipeline has no Proposal {id}"),
            }
        }
    }

    /// Send the person's decision on an item to the pipeline, and return what it answered.
    pub async fn decide(
        &self,
        store: &Store,
        by: &str,
        item: &str,
        decision: Decision,
        note: &str,
    ) -> Result<String> {
        if let Some(id) = item.strip_prefix(proposed::PREFIX) {
            return self.decide_write(store, by, id, decision, note).await;
        }
        let id = proposal_id(item)?;
        let current = self.proposal_status(id).await?;
        if !DECIDABLE.contains(&current.as_str()) {
            bail!(
                "this Proposal is in {current:?}; it can be decided here only in {}",
                DECIDABLE.join(" or ")
            );
        }
        let mut arguments = json!({ "proposal_id": id, "status": decision.proposal_status() });
        if !note.trim().is_empty() {
            arguments["reason"] = json!(note.trim());
        }
        let record = PipelineWrite::new(by, item, "set_proposal_status", arguments);
        self.write(store, record).await
    }

    /// The only way to change something in the pipeline: every write is on record before it goes out.
    /// A write an agent asked for goes through here too, once the person approves it.
    async fn write(&self, store: &Store, mut record: PipelineWrite) -> Result<String> {
        record.state = WriteState::Sent;
        store.put_pipeline_write(&record)?;
        let answer = self.call_tool(&record.tool, record.arguments.clone()).await;
        (record.state, record.answer) = match &answer {
            Ok(value) => (
                WriteState::Done,
                value["done"]
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_string),
            ),
            Err(error) => (WriteState::Failed, format!("{error:#}")),
        };
        record.answered_at = Some(Utc::now());
        store.put_pipeline_write(&record)?;
        answer.map(|_| record.answer)
    }

    /// Call one of the pipeline's tools as the signed-in person and return its JSON result. Private, so that writes
    /// can't go around `write`.
    async fn call_tool(&self, name: &str, arguments: Value) -> Result<Value> {
        let answer = self
            .rpc(
                "tools/call",
                json!({ "name": name, "arguments": arguments }),
                name,
            )
            .await?;
        tool_result(name, &answer)
    }

    /// One JSON-RPC call to the pipeline's MCP server as the signed-in person, refreshing the sign-in once if refused.
    async fn rpc(&self, method: &str, params: Value, name: &str) -> Result<Value> {
        let message = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        let mut token = self.access_token(false).await?;
        let mut response = self.post_mcp(&token, &message).await?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            token = self.access_token(true).await?;
            response = self.post_mcp(&token, &message).await?;
        }
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            bail!("the pipeline no longer accepts this sign-in; run `wb pipeline login`");
        }
        let answer: Value = response
            .error_for_status()
            .with_context(|| format!("calling the pipeline's {name}"))?
            .json()
            .await?;
        Ok(answer)
    }

    /// One of the console's own calls (`/<path>`) as the signed-in person, for its web app in super.engineering: its API,
    /// its few form posts, and the pages it frames. The pipeline takes an MCP connection's token on those and refuses
    /// the rest, so its answer comes back as it is.
    pub async fn console(
        &self,
        method: reqwest::Method,
        path: &str,
        content_type: Option<&str>,
        body: Option<axum::body::Bytes>,
    ) -> Result<ConsoleAnswer> {
        // A page's own address may end in a slash (an artifact's `raw/`); no other part may be empty or climb.
        let route = path.split('?').next().unwrap_or_default();
        let route = route.strip_suffix('/').unwrap_or(route);
        if route
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        {
            bail!("not a console path: {path}");
        }
        let url = format!("{}/{path}", self.url);
        let send = |token: String| {
            let mut request = self
                .http
                .request(method.clone(), &url)
                .bearer_auth(token)
                .header("Accept", "application/json, text/html;q=0.9, */*;q=0.8");
            if let Some(body) = &body {
                request = request
                    .header("Content-Type", content_type.unwrap_or("application/json"))
                    .body(body.clone());
            }
            request.send()
        };
        let reach = || format!("reaching the pipeline at {}", self.url);
        let mut response = send(self.access_token(false).await?)
            .await
            .with_context(reach)?;
        // A route the pipeline keeps from MCP connections refuses a fresh token too, so its answer stands.
        if response.status() == reqwest::StatusCode::UNAUTHORIZED
            && let Ok(token) = self.access_token(true).await
        {
            response = send(token).await.with_context(reach)?;
        }
        Ok(ConsoleAnswer {
            status: response.status().as_u16(),
            content_type: response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/json")
                .to_string(),
            body: response.bytes().await.with_context(reach)?,
        })
    }

    async fn post_mcp(&self, token: &str, message: &Value) -> Result<reqwest::Response> {
        self.http
            .post(format!("{}/mcp", self.url))
            .bearer_auth(token)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", PROTOCOL)
            .json(message)
            .send()
            .await
            .with_context(|| format!("reaching the pipeline at {}", self.url))
    }

    /// A current access token, refreshing it first when it is about to run out or `force` says the server refused it.
    async fn access_token(&self, force: bool) -> Result<String> {
        let _one_at_a_time = self.credentials.lock().await;
        let mut credentials = Credentials::load(&self.home)?
            .filter(|c| c.url == self.url)
            .context("not signed in to the product pipeline; run `wb pipeline login`")?;
        if !force && credentials.expires_at - REFRESH_EARLY > Utc::now() {
            return Ok(credentials.access_token);
        }
        let metadata: ServerMetadata = self
            .http
            .get(format!(
                "{}/.well-known/oauth-authorization-server",
                self.url
            ))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let response = self
            .http
            .post(&metadata.token_endpoint)
            .form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", credentials.refresh_token.as_str()),
                ("client_id", credentials.client_id.as_str()),
            ])
            .send()
            .await?;
        if response.status().is_client_error() {
            bail!(
                "the pipeline sign-in has ended (disconnected on Tokens, or expired); run `wb pipeline login`"
            );
        }
        let tokens: Tokens = response.error_for_status()?.json().await?;
        credentials.access_token = tokens.access_token;
        credentials.refresh_token = tokens.refresh_token;
        credentials.expires_at = Utc::now() + Duration::seconds(tokens.expires_in);
        credentials.save(&self.home)?;
        Ok(credentials.access_token)
    }
}

/// The Proposal statuses a decision is for: the ones the pipeline counts as being validated. Later ones are already
/// at the betting table or being built, and a decision would move them back.
const DECIDABLE: [&str; 2] = ["Artifact review", "Prototyping"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Approve,
    RequestChanges,
}

impl Decision {
    /// From the pipeline's own `PROPOSAL_STATUSES`. `Aligned` sends it to the betting table; the bet is made there.
    fn proposal_status(self) -> &'static str {
        match self {
            Self::Approve => "Aligned",
            Self::RequestChanges => "Drafting",
        }
    }
}

impl PipelineWrite {
    /// A write the person asked for themselves, ready to send.
    pub fn new(by: &str, item: &str, tool: &str, arguments: Value) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            id: new_id("wrt"),
            item: item.into(),
            tool: tool.into(),
            arguments,
            by: by.into(),
            asked_by: String::new(),
            thread: None,
            why: String::new(),
            state: WriteState::Sent,
            answer: String::new(),
            at: Utc::now(),
            answered_at: None,
        }
    }
}

fn proposal_id(item: &str) -> Result<&str> {
    if item.starts_with("pr:") || item.starts_with("change:") {
        bail!("the pipeline has no way to record a decision on a pull request yet");
    }
    ["notion:", "proposal:"]
        .iter()
        .find_map(|prefix| item.strip_prefix(prefix))
        .with_context(|| format!("{item} is not something to approve"))
}

/// The JSON a tools/call answered with: its structured content, else its text parsed as JSON.
fn tool_result(name: &str, answer: &Value) -> Result<Value> {
    if let Some(error) = answer.get("error") {
        bail!(
            "the pipeline refused {name}: {}",
            error["message"].as_str().unwrap_or("no reason given")
        );
    }
    let result = &answer["result"];
    let text = result["content"][0]["text"].as_str().unwrap_or("");
    if result["isError"].as_bool() == Some(true) {
        bail!("{name}: {text}");
    }
    if let Some(structured) = result.get("structuredContent") {
        return Ok(structured.clone());
    }
    Ok(serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string())))
}

/// The item as `get_work_brief` takes it: workbench refs like `linear:SOL-1234` or `pr:owner/repo#12` lose their
/// prefix; issues, pull requests and links pass through.
pub fn pipeline_item(item: &str) -> String {
    let item = item.trim();
    let item = ["linear:", "pr:"]
        .iter()
        .find_map(|prefix| item.strip_prefix(prefix))
        .unwrap_or(item);
    if is_issue(item) {
        item.to_uppercase()
    } else {
        item.to_string()
    }
}

/// What a thread started from this piece of work came from, with the ref its `watches` follow.
pub fn origin_of(item: &str) -> Origin {
    let item = pipeline_item(item);
    let (kind, reference) = if is_issue(&item) {
        (OriginKind::Linear, format!("linear:{item}"))
    } else if let Some(pr) = pull_request(&item) {
        (OriginKind::PullRequest, format!("pr:{pr}"))
    } else if item.contains("/opportunities") {
        (OriginKind::Opportunity, item.clone())
    } else if item.contains("/proposals") {
        (OriginKind::Proposal, item.clone())
    } else if item.contains("/signals") {
        (OriginKind::Signal, item.clone())
    } else {
        (OriginKind::Manual, item.clone())
    };
    let url = item.starts_with("https://").then(|| item.clone());
    Origin {
        kind,
        reference,
        url,
    }
}

fn is_issue(item: &str) -> bool {
    let Some((team, number)) = item.split_once('-') else {
        return false;
    };
    !team.is_empty()
        && team.chars().all(|c| c.is_ascii_alphabetic())
        && !number.is_empty()
        && number.chars().all(|c| c.is_ascii_digit())
}

/// `owner/repo#12`, from that form or from a github.com pull request link.
fn pull_request(item: &str) -> Option<String> {
    if let Some(path) = item.strip_prefix("https://github.com/") {
        let parts: Vec<&str> = path.split('/').collect();
        if parts.len() >= 4 && parts[2] == "pull" && parts[3].chars().all(|c| c.is_ascii_digit()) {
            return Some(format!("{}/{}#{}", parts[0], parts[1], parts[3]));
        }
        return None;
    }
    let (repo, number) = item.split_once('#')?;
    (repo.split('/').count() == 2
        && !number.is_empty()
        && number.chars().all(|c| c.is_ascii_digit()))
    .then(|| item.to_string())
}

/// A short title for the brief: the issue's, else its Opportunity's or Signal's.
pub fn brief_title(brief: &Value) -> Option<String> {
    let issue = &brief["issue"];
    if let Some(title) = issue["title"].as_str() {
        let id = issue["identifier"].as_str().unwrap_or("");
        return Some(format!("{id} {title}").trim().to_string());
    }
    brief["opportunity"]["name"]
        .as_str()
        .or_else(|| brief["signal"]["summary"].as_str())
        .map(str::to_string)
}

/// The brief as text for an agent's first prompt: why the work exists, in the customers' words, and what is open.
pub fn brief_markdown(brief: &Value) -> String {
    let mut out = String::new();
    let line = |out: &mut String, text: String| {
        out.push_str(&text);
        out.push('\n');
    };
    let issue = &brief["issue"];
    if let Some(id) = issue["identifier"].as_str() {
        let title = issue["title"].as_str().unwrap_or("");
        let state = issue["state"]
            .as_str()
            .map(|s| format!(" ({s})"))
            .unwrap_or_default();
        line(&mut out, format!("Issue {id}: {title}{state}"));
    }
    let opportunity = &brief["opportunity"];
    if let Some(name) = opportunity["name"].as_str() {
        line(&mut out, format!("\nProblem: {name}"));
        if let Some(summary) = opportunity["summary"].as_str().filter(|s| !s.is_empty()) {
            line(&mut out, summary.to_string());
        }
        if let (Some(customers), Some(evidence)) = (
            opportunity["customers"].as_i64(),
            opportunity["evidence"].as_i64(),
        ) {
            line(
                &mut out,
                format!("{evidence} Signals from {customers} customers."),
            );
        }
    }
    if let Some(signal) = brief.get("signal").filter(|s| s.is_object()) {
        line(&mut out, "\nThe Signal this started from:".into());
        quote(&mut out, signal);
    }
    let signals = list(brief, "signals");
    if !signals.is_empty() {
        line(&mut out, "\nWhat customers said:".into());
        for signal in signals {
            quote(&mut out, signal);
        }
    }
    for proposal in list(brief, "proposals") {
        let name = proposal["name"].as_str().unwrap_or("Proposal");
        let status = proposal["status"].as_str().unwrap_or("");
        line(&mut out, format!("\nProposal: {name} ({status})"));
        if let Some(body) = proposal["body"].as_str().filter(|b| !b.is_empty()) {
            line(&mut out, body.trim().to_string());
        }
    }
    let designs = list(brief, "designs");
    if !designs.is_empty() {
        line(&mut out, "\nDesigns:".into());
        for design in designs {
            let title = design["title"].as_str().unwrap_or("Design");
            let url = design["url"].as_str().unwrap_or("");
            line(&mut out, format!("- {title}: {url}"));
        }
    }
    let questions = list(brief, "open_questions");
    if !questions.is_empty() {
        line(
            &mut out,
            "\nOpen questions (ask the person rather than guess):".into(),
        );
        for question in questions {
            let text = question["question"].as_str().unwrap_or("");
            let blocking = if question["blocking"].as_bool() == Some(true) {
                " (blocking)"
            } else {
                ""
            };
            line(&mut out, format!("- {text}{blocking}"));
        }
    }
    for decision in list(brief, "decisions") {
        let text = decision["decision"].as_str().unwrap_or("");
        line(&mut out, format!("\nDecided: {text}"));
    }
    let prs = list(brief, "pull_requests");
    if !prs.is_empty() {
        line(&mut out, "\nPull requests already open:".into());
        for pr in prs {
            let repo = pr["repo"].as_str().unwrap_or("");
            let number = pr["number"].as_i64().unwrap_or(0);
            line(&mut out, format!("- {repo}#{number}"));
        }
    }
    if let Some(who) = brief["picked_up_by"]["email"].as_str() {
        line(&mut out, format!("\nAlready picked up by {who}."));
    }
    out.trim().to_string()
}

fn list<'a>(brief: &'a Value, key: &str) -> &'a [Value] {
    brief[key].as_array().map_or(&[], Vec::as_slice)
}

fn quote(out: &mut String, signal: &Value) {
    let text = signal["quote"]
        .as_str()
        .filter(|q| !q.is_empty())
        .or_else(|| signal["summary"].as_str())
        .unwrap_or("");
    let who = signal["speaker_role"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("customer");
    let source = signal["source"].as_str().unwrap_or("");
    out.push_str(&format!("- \"{}\" ({who}, {source})\n", text.trim()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_items_become_origins_with_refs() {
        let issue = origin_of("sol-5845");
        assert_eq!(issue.kind, OriginKind::Linear);
        assert_eq!(issue.reference, "linear:SOL-5845");
        let pr = origin_of("https://github.com/Solea-AI/solea/pull/1256");
        assert_eq!(pr.kind, OriginKind::PullRequest);
        assert_eq!(pr.reference, "pr:Solea-AI/solea#1256");
        assert_eq!(
            origin_of("Solea-AI/solea#7").reference,
            "pr:Solea-AI/solea#7"
        );
        let opportunity = origin_of("https://productpipeline.solea.ai/opportunities/abc");
        assert_eq!(opportunity.kind, OriginKind::Opportunity);
        assert!(opportunity.url.is_some());
    }

    #[test]
    fn workbench_refs_are_sent_as_the_pipeline_takes_them() {
        assert_eq!(pipeline_item("linear:SOL-1"), "SOL-1");
        assert_eq!(pipeline_item("pr:a/b#2"), "a/b#2");
        assert_eq!(pipeline_item(" sol-3 "), "SOL-3");
    }

    #[test]
    fn the_pkce_challenge_is_the_verifiers_sha256() {
        // RFC 7636, appendix B.
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn tool_results_come_from_structured_content_or_text() {
        let structured = json!({ "result": { "content": [{ "type": "text", "text": "{}" }], "structuredContent": { "a": 1 } } });
        assert_eq!(tool_result("t", &structured).unwrap(), json!({ "a": 1 }));
        let text = json!({ "result": { "content": [{ "type": "text", "text": "{\"b\":2}" }], "isError": false } });
        assert_eq!(tool_result("t", &text).unwrap(), json!({ "b": 2 }));
        let refused = json!({ "result": { "content": [{ "type": "text", "text": "No such issue" }], "isError": true } });
        assert!(tool_result("t", &refused).is_err());
    }

    #[test]
    fn a_brief_reads_as_text_for_the_agent() {
        let brief = json!({
            "issue": { "identifier": "SOL-5640", "title": "Reschedule from the visit", "state": "Todo" },
            "opportunity": { "name": "Reschedule without the calendar", "summary": "Offices bounce between screens.", "customers": 4, "evidence": 9 },
            "signals": [{ "quote": "I have to open the calendar every time", "speaker_role": "office manager", "source": "Intercom" }],
            "proposals": [{ "name": "Visit actions", "status": "Shaped", "body": "Add reschedule to the visit menu." }],
            "designs": [{ "title": "Three directions", "url": "https://x/designs/1" }],
            "open_questions": [{ "question": "Notify the customer?", "blocking": true }],
            "decisions": [], "pull_requests": [{ "repo": "Solea-AI/solea", "number": 12 }],
            "picked_up_by": null,
        });
        let text = brief_markdown(&brief);
        assert!(text.starts_with("Issue SOL-5640: Reschedule from the visit (Todo)"));
        assert!(text.contains("9 Signals from 4 customers."));
        assert!(
            text.contains("\"I have to open the calendar every time\" (office manager, Intercom)")
        );
        assert!(text.contains("- Notify the customer? (blocking)"));
        assert!(text.contains("- Solea-AI/solea#12"));
        assert_eq!(
            brief_title(&brief).unwrap(),
            "SOL-5640 Reschedule from the visit"
        );
    }
}
