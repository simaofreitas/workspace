//! The daemon's HTTP API on 127.0.0.1. The CLI uses it today; the desktop app will use the same routes.
//! `GET /threads/{id}/feed?after=n` streams a thread's events as server-sent events: everything after `n` from the
//! store, then each new one live, so a client that reconnects misses nothing.

use crate::daemon::{Daemon, StartThread};
use crate::schema::{Event, Session, Thread};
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
        .route("/gates/{id}", post(decide))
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
}

async fn say(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
    Json(body): Json<Say>,
) -> Answer<serde_json::Value> {
    daemon.say(&id, &body.text)?;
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
