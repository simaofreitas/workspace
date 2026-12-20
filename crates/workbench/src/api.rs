//! The daemon's HTTP API on 127.0.0.1. The CLI uses it today; the desktop app will use the same routes.
//! `GET /threads/{id}/feed?after=n` streams a thread's events as server-sent events: everything after `n` from the
//! store, then each new one live, so a client that reconnects misses nothing.

use crate::daemon::{Daemon, Shipped, StartThread};
use crate::pipeline::Decision;
use crate::schema::{Artifact, Event, PipelineWrite, Session, Thread};
use axum::extract::{Path, Query, State};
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
        .route("/today/decisions", post(decide_item))
        .route("/today", get(today))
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
        .await?;
    Ok(Json(serde_json::json!({ "done": done })))
}

/// What waits on the person, what runs and what is new, read live from the pipeline. Read-only. A source that can't
/// be read is named in `problems`; only when none can (not signed in, say) does it answer 502.
async fn today(State(daemon): State<Arc<Daemon>>) -> Answer<crate::pipeline::today::Today> {
    let threads = daemon.store.list_threads(200)?;
    daemon
        .pipeline
        .today(&threads)
        .await
        .map(Json)
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("{e:#}")))
}
