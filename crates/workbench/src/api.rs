//! The daemon's HTTP API on 127.0.0.1. The CLI uses it today; the desktop app will use the same routes.
//! `GET /threads/{id}/feed?after=n` streams a thread's events as server-sent events: everything after `n` from the
//! store, then each new one live, so a client that reconnects misses nothing.

use crate::daemon::{Daemon, Shipped, StartThread};
use crate::pipeline::{Decision, proposed};
use crate::schema::{Artifact, Event, PipelineWrite, Session, Thread};
use axum::extract::{Path, Query, RawQuery, State};
use axum::http::StatusCode;
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::stream::{self, Stream, StreamExt};
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::sync::Arc;
use tokio_stream::wrappers::BroadcastStream;

pub fn router(daemon: Arc<Daemon>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/threads", get(list_threads).post(start_thread))
        .route("/threads/{id}", get(get_thread))
        .route("/threads/{id}/events", get(events))
        .route("/threads/{id}/feed", get(feed))
        .route("/threads/{id}/say", post(say))
        .route("/threads/{id}/stop", post(stop))
        .route("/threads/{id}/ship", post(ship))
        .route("/threads/{id}/artifacts", get(thread_artifacts))
        .route(
            "/sessions/{id}/artifacts",
            get(session_artifacts).post(publish),
        )
        .route("/sessions/{id}/artifacts/{artifact}", get(read_artifact))
        .route("/gates/{id}", post(decide))
        .route("/pipeline", get(pipeline_status))
        .route("/pipeline/brief", get(pipeline_brief))
        .route("/pipeline/writes", get(pipeline_writes))
        .route("/pipeline/writes/{id}", get(pipeline_write))
        .route("/pipeline/read", post(pipeline_read))
        .route("/pipeline/proposed", post(propose_write))
        .route("/today/decisions", post(decide_item))
        .route("/today", get(today))
        .route("/console/picture", get(console_picture))
        .route("/console-log", post(console_log))
        .route("/console/{*path}", axum::routing::any(console_call))
        .with_state(daemon)
}

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> Self {
        Self(StatusCode::BAD_REQUEST, format!("{error:#}"))
    }
}

type Answer<T> = Result<Json<T>, ApiError>;

async fn health(State(daemon): State<Arc<Daemon>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "ok": true, "home": daemon.home(), "owner": daemon.config.owner }))
}

async fn start_thread(
    State(daemon): State<Arc<Daemon>>,
    Json(request): Json<StartThread>,
) -> Answer<Thread> {
    Ok(Json(daemon.start_thread(request)?))
}

async fn list_threads(State(daemon): State<Arc<Daemon>>) -> Answer<Vec<Thread>> {
    Ok(Json(daemon.store.list_threads(50)?))
}

#[derive(Serialize)]
struct ThreadView {
    thread: Thread,
    sessions: Vec<Session>,
}

async fn get_thread(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
) -> Answer<ThreadView> {
    let thread = daemon
        .store
        .get_thread(&id)?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no thread {id}")))?;
    let sessions = daemon.store.sessions_of(&id)?;
    Ok(Json(ThreadView { thread, sessions }))
}

#[derive(Deserialize)]
struct After {
    #[serde(default)]
    after: u64,
}

async fn events(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
    Query(q): Query<After>,
) -> Answer<Vec<Event>> {
    Ok(Json(daemon.store.events_after(&id, q.after, 10_000)?))
}

async fn feed(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
    Query(q): Query<After>,
) -> Result<Sse<impl Stream<Item = Result<SseEvent, Infallible>>>, ApiError> {
    // Subscribe before reading the backlog, so nothing falls between the two; the seq check drops what both carry.
    let live = BroadcastStream::new(daemon.subscribe());
    let backlog = daemon.store.events_after(&id, q.after, 100_000)?;
    let mut last = backlog.last().map_or(q.after, |e| e.seq);
    let thread = id.clone();
    let live = live.filter_map(move |item| {
        let keep = match item {
            Ok(event) if event.thread == thread && event.seq > last => {
                last = event.seq;
                Some(event)
            }
            _ => None,
        };
        async move { keep }
    });
    let events = stream::iter(backlog).chain(live).map(|event| {
        let body = serde_json::to_string(&event).unwrap_or_default();
        Ok(SseEvent::default().id(event.seq.to_string()).data(body))
    });
    Ok(Sse::new(events).keep_alive(KeepAlive::default()))
}

#[derive(Deserialize)]
struct Say {
    text: String,
    /// The role to talk to; the newest running session when absent.
    #[serde(default)]
    role: Option<String>,
}

async fn say(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
    Json(body): Json<Say>,
) -> Answer<serde_json::Value> {
    daemon.say(&id, body.role.as_deref(), &body.text)?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn stop(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
) -> Answer<serde_json::Value> {
    daemon.stop(&id)?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
struct Ship {
    /// Ready for review rather than a draft.
    #[serde(default)]
    ready: bool,
}

async fn ship(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
    Json(body): Json<Ship>,
) -> Answer<Shipped> {
    // Pushing and gh can take a while; keep them off the async workers.
    let shipped = tokio::task::spawn_blocking(move || daemon.ship(&id, body.ready))
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(shipped))
}

async fn thread_artifacts(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
) -> Answer<Vec<Artifact>> {
    Ok(Json(daemon.store.artifacts_of(&id)?))
}

async fn session_artifacts(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
) -> Answer<Vec<Artifact>> {
    Ok(Json(daemon.visible_artifacts(&id)?))
}

#[derive(Deserialize)]
struct Publish {
    kind: String,
    title: String,
    body: String,
}

async fn publish(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
    Json(body): Json<Publish>,
) -> Answer<Artifact> {
    Ok(Json(daemon.publish(
        &id,
        &body.kind,
        &body.title,
        &body.body,
    )?))
}

async fn read_artifact(
    State(daemon): State<Arc<Daemon>>,
    Path((id, artifact)): Path<(String, String)>,
) -> Answer<Artifact> {
    let found = daemon
        .visible_artifacts(&id)?
        .into_iter()
        .find(|a| a.id == artifact);
    found.map(Json).ok_or_else(|| {
        ApiError(
            StatusCode::NOT_FOUND,
            format!("no artifact {artifact} you can read"),
        )
    })
}

#[derive(Deserialize)]
struct Decide {
    /// `allow`, `always`, `deny`, or an option id the agent offered.
    choice: String,
}

async fn decide(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
    Json(body): Json<Decide>,
) -> Answer<serde_json::Value> {
    daemon.decide(&id, &body.choice)?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn pipeline_status(State(daemon): State<Arc<Daemon>>) -> Json<crate::pipeline::Status> {
    Json(daemon.pipeline.status())
}

#[derive(Deserialize)]
struct BriefFor {
    /// The piece of work; without it, the person's own open issues.
    #[serde(default)]
    item: Option<String>,
}

async fn pipeline_brief(
    State(daemon): State<Arc<Daemon>>,
    Query(q): Query<BriefFor>,
) -> Answer<serde_json::Value> {
    let item = q.item.filter(|i| !i.trim().is_empty());
    daemon
        .pipeline
        .work_brief(item.as_deref())
        .await
        .map(Json)
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("{e:#}")))
}

async fn pipeline_writes(State(daemon): State<Arc<Daemon>>) -> Answer<Vec<PipelineWrite>> {
    Ok(Json(daemon.store.pipeline_writes(200)?))
}

#[derive(Deserialize)]
struct DecideItem {
    item: String,
    decision: Decision,
    #[serde(default)]
    note: String,
}

/// The person pressed Approve or Request changes. That press is the approval, so nothing asks again.
async fn decide_item(
    State(daemon): State<Arc<Daemon>>,
    Json(body): Json<DecideItem>,
) -> Answer<serde_json::Value> {
    let done = daemon
        .pipeline
        .decide(
            &daemon.store,
            &daemon.config.owner,
            &body.item,
            body.decision,
            &body.note,
        )
        .await;
    if let Some(id) = body.item.strip_prefix(proposed::PREFIX) {
        tell_the_agent(&daemon, id);
    }
    Ok(Json(serde_json::json!({ "done": done? })))
}

/// The pipeline's own page calls, made as the signed-in person: how Today in super.engineering draws the console's Today
/// without holding a sign-in itself. The pipeline's answer goes back as it is.
async fn console_call(
    State(daemon): State<Arc<Daemon>>,
    method: axum::http::Method,
    Path(path): Path<String>,
    RawQuery(query): RawQuery,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = match query {
        Some(query) => format!("{path}?{query}"),
        None => path,
    };
    // The console also puts and deletes (an artifact's tags, its parent, the page itself).
    let Ok(method) = reqwest::Method::from_bytes(method.as_str().as_bytes()) else {
        return ApiError(StatusCode::METHOD_NOT_ALLOWED, format!("no {method}")).into_response();
    };
    let content_type = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    let body = (!body.is_empty()).then_some(body);
    match daemon
        .pipeline
        .console(method, &path, content_type, body)
        .await
    {
        Ok(answer) => (
            StatusCode::from_u16(answer.status).unwrap_or(StatusCode::BAD_GATEWAY),
            [(axum::http::header::CONTENT_TYPE, answer.content_type)],
            answer.body,
        )
            .into_response(),
        Err(error) => ApiError(StatusCode::BAD_GATEWAY, format!("{error:#}")).into_response(),
    }
}

/// Where the console's pictures come from: Google sign-in photos, GitHub and Slack avatars, and the screenshots in pull
/// requests, which GitHub serves through its image proxy and attachment hosts.
const PICTURE_HOSTS: &[&str] = &[
    "lh3.googleusercontent.com",
    "avatars.githubusercontent.com",
    "ca.slack-edge.com",
    "secure.gravatar.com",
    "camo.githubusercontent.com",
    "user-images.githubusercontent.com",
    "private-user-images.githubusercontent.com",
];
/// A data URL is a third larger than its picture, and Super takes at most 8 MiB in one answer.
const LARGEST_PICTURE: usize = 5 << 20;

#[derive(Deserialize)]
struct PictureQuery {
    url: String,
}

/// A picture as a `data:` URL. Super's HTML pages run offline, so an `<img>` there can't load it from the web. One on the
/// pipeline's own site, such as an artifact's thumbnail, comes as the signed-in person.
async fn console_picture(
    State(daemon): State<Arc<Daemon>>,
    Query(query): Query<PictureQuery>,
) -> Answer<serde_json::Value> {
    let refused = |why: String| ApiError(StatusCode::BAD_REQUEST, why);
    let unreachable = |why: String| ApiError(StatusCode::BAD_GATEWAY, why);
    let url = reqwest::Url::parse(&query.url).map_err(|_| refused("not a link".into()))?;
    let pipeline = reqwest::Url::parse(&daemon.pipeline.status().url).ok();
    let own = pipeline.is_some_and(|p| p.origin() == url.origin());
    let (kind, bytes) = if own {
        let path = &query.url[url.origin().ascii_serialization().len() + 1..];
        let answer = daemon
            .pipeline
            .console(reqwest::Method::GET, path, None, None)
            .await
            .map_err(|e| unreachable(format!("{e:#}")))?;
        if answer.status != 200 {
            return Err(unreachable(format!(
                "the pipeline answered {}",
                answer.status
            )));
        }
        (answer.content_type, answer.body)
    } else {
        if url.scheme() != "https" || !url.host_str().is_some_and(|h| PICTURE_HOSTS.contains(&h)) {
            return Err(refused(format!(
                "pictures come only from the pipeline and {}",
                PICTURE_HOSTS.join(", ")
            )));
        }
        let response = reqwest::get(url)
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| unreachable(format!("{e:#}")))?;
        let kind = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        (
            kind,
            response
                .bytes()
                .await
                .map_err(|e| unreachable(format!("{e:#}")))?,
        )
    };
    // Pull requests carry screen recordings beside screenshots; both come as the pipeline's media.
    if !kind.starts_with("image/") && !kind.starts_with("video/") {
        return Err(unreachable("not a picture or video".into()));
    }
    if bytes.len() > LARGEST_PICTURE {
        return Err(unreachable("picture too large".into()));
    }
    use base64::Engine;
    let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(Json(
        serde_json::json!({ "data": format!("data:{kind};base64,{data}") }),
    ))
}

/// The longest report a page may leave in the daemon's log.
const LONGEST_REPORT: usize = 4000;

/// A problem the Workbench page in super.engineering ran into, kept in the daemon's log: Super shows a page's errors to
/// nobody, so this is where they can be read.
async fn console_log(body: String) -> StatusCode {
    let report: String = body.chars().take(LONGEST_REPORT).collect();
    tracing::warn!(target: "workbench::page", "{report}");
    StatusCode::NO_CONTENT
}

/// What waits on the person, what runs and what is new, read live from the pipeline. Read-only. A source that can't
/// be read is named in `problems`; only when none can (not signed in, say) does it answer 502.
async fn today(State(daemon): State<Arc<Daemon>>) -> Answer<crate::pipeline::today::Today> {
    let threads = daemon.store.list_threads(200)?;
    // Writes agents asked for come from the store, so they show even when the pipeline can't be read.
    let writes = proposed::waiting(&daemon.store, &threads)?;
    let mut today = match daemon.pipeline.today(&threads).await {
        Ok(today) => today,
        Err(error) if !writes.is_empty() => crate::pipeline::today::Today {
            generated_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            items: Vec::new(),
            problems: vec![format!("{error:#}")],
        },
        Err(error) => return Err(ApiError(StatusCode::BAD_GATEWAY, format!("{error:#}"))),
    };
    today.items.splice(0..0, writes);
    Ok(Json(today))
}

async fn pipeline_write(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
) -> Answer<PipelineWrite> {
    let found = daemon.store.get_pipeline_write(&id)?;
    found
        .map(Json)
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no write {id}")))
}

#[derive(Deserialize)]
struct PipelineCall {
    tool: String,
    #[serde(default = "no_arguments")]
    arguments: serde_json::Value,
}

fn no_arguments() -> serde_json::Value {
    serde_json::json!({})
}

/// An agent reads the pipeline as the person. Only tools the pipeline marks read-only run here.
async fn pipeline_read(
    State(daemon): State<Arc<Daemon>>,
    Json(body): Json<PipelineCall>,
) -> Answer<serde_json::Value> {
    daemon
        .pipeline
        .read(&body.tool, body.arguments)
        .await
        .map(Json)
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("{e:#}")))
}

#[derive(Deserialize)]
struct Propose {
    /// The asking agent's workbench session, or a label such as `super:<chat>` for one outside the workbench.
    from: String,
    tool: String,
    #[serde(default = "no_arguments")]
    arguments: serde_json::Value,
    #[serde(default)]
    why: String,
}

/// An agent asks to change the pipeline. It is kept, waiting on the person in Today; nothing goes out.
async fn propose_write(
    State(daemon): State<Arc<Daemon>>,
    Json(body): Json<Propose>,
) -> Answer<PipelineWrite> {
    let thread = daemon.store.get_session(&body.from)?.map(|s| s.thread);
    let asked = proposed::Asked {
        owner: &daemon.config.owner,
        by: &body.from,
        thread: thread.as_deref(),
        why: &body.why,
    };
    let record = daemon
        .pipeline
        .propose(&daemon.store, asked, &body.tool, body.arguments)
        .await?;
    Ok(Json(record))
}

/// Tell the workbench agent that asked for a write what the person decided, when it is still running.
fn tell_the_agent(daemon: &Daemon, id: &str) {
    let Ok(Some(write)) = daemon.store.get_pipeline_write(id) else {
        return;
    };
    let Some(thread) = write.thread.as_deref() else {
        return;
    };
    let role = daemon
        .store
        .get_session(&write.asked_by)
        .ok()
        .flatten()
        .map(|s| s.role);
    let outcome = serde_json::to_value(write.state).unwrap_or_default();
    let text = format!(
        "Your pipeline write {} ({}) is {}: {}",
        write.id,
        write.tool,
        outcome.as_str().unwrap_or("decided"),
        write.answer
    );
    let _ = daemon.say(thread, role.as_deref(), &text);
}
