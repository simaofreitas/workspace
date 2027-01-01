//! `GET /today` against a stand-in pipeline MCP server that answers the four read tools the way the real one does.

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};
use workbench::config::Config;
use workbench::daemon::Daemon;
use workbench::pipeline::Credentials;
use workbench::store::Store;

#[derive(Default)]
struct Fake {
    called: Vec<String>,
    /// Each console call: its method, path, bearer and body, and the content type of a form post.
    console: Vec<(String, String, String, String)>,
    forms: Vec<String>,
    /// Tools that answer with an error, as list_changes does for someone without a GitHub login on Reviews.
    refuse: Vec<&'static str>,
}

type Shared = Arc<Mutex<Fake>>;

async fn fake_pipeline(refuse: Vec<&'static str>) -> (String, Shared) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let fake = Arc::new(Mutex::new(Fake {
        refuse,
        ..Fake::default()
    }));
    let router = Router::new()
        .route("/mcp", post(mcp))
        .route("/{*path}", axum::routing::any(console_page))
        .with_state(fake.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (base, fake)
}

async fn console_page(
    State(fake): State<Shared>,
    method: axum::http::Method,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
    body: String,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string()
    };
    let path = uri.path_and_query().unwrap().to_string();
    // A sign-in refresh looks for the pipeline's OAuth metadata; this stand-in has none.
    if path.starts_with("/.well-known/") {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    }
    let mut fake = fake.lock().unwrap();
    fake.console.push((
        method.to_string(),
        path.clone(),
        header("authorization"),
        body,
    ));
    if header("content-type").starts_with("application/x-www-form-urlencoded") {
        fake.forms.push(path.clone());
    }
    if path.starts_with("/api/lists/signals") {
        let refused = Json(json!({ "detail": "Not signed in" }));
        return (axum::http::StatusCode::UNAUTHORIZED, refused).into_response();
    }
    if uri.path() == "/today/media" {
        return (
            [(axum::http::header::CONTENT_TYPE, "video/mp4")],
            vec![0_u8, 0, 0, 24],
        )
            .into_response();
    }
    if uri.path().ends_with("/preview.jpg") {
        return (
            [(axum::http::header::CONTENT_TYPE, "image/jpeg")],
            vec![0xff_u8, 0xd8, 0xff],
        )
            .into_response();
    }
    if path.ends_with("/raw/") {
        return (
            [(axum::http::header::CONTENT_TYPE, "text/html")],
            "<h1>The plan</h1>",
        )
            .into_response();
    }
    Json(json!({ "briefing": { "left": 2 } })).into_response()
}

async fn mcp(State(fake): State<Shared>, Json(message): Json<Value>) -> Json<Value> {
    if message["method"] == "tools/list" {
        let tool = |name: &str, read: bool| json!({ "name": name, "annotations": { "readOnlyHint": read } });
        // Two pages, as a server with many tools sends them.
        let page = if message["params"]["cursor"] == "2" {
            json!({ "tools": [tool("publish_artifact", false)] })
        } else {
            json!({ "tools": [tool("get_work_brief", true), tool("list_proposals", true)], "nextCursor": "2" })
        };
        return Json(json!({ "jsonrpc": "2.0", "id": message["id"], "result": page }));
    }
    let name = message["params"]["name"].as_str().unwrap().to_string();
    let arguments = &message["params"]["arguments"];
    let mut fake = fake.lock().unwrap();
    fake.called.push(name.clone());
    let reply = |result: Value, error: bool| {
        Json(json!({
            "jsonrpc": "2.0", "id": message["id"],
            "result": { "content": [{ "type": "text", "text": result.to_string() }], "isError": error },
        }))
    };
    if fake.refuse.contains(&name.as_str()) {
        return reply(json!("The pipeline doesn't know your GitHub login."), true);
    }
    match name.as_str() {
        "get_work_brief" => {
            assert_eq!(arguments, &json!({}), "no item lists the person's issues");
            reply(
                json!({
                    "assigned": [
                        { "identifier": "SOL-5640", "ref": "linear:SOL-5640", "title": "Fix the sort order",
                          "state": "In Progress", "state_type": "started", "url": "https://linear.app/x/SOL-5640",
                          "branch": "simao/sol-5640-sort", "priority": "High", "cycle": "Cycle 12",
                          "pull_requests": ["solea#1300"],
                          "opportunity": { "ref": "notion:o1", "name": "Urgent problems get buried", "customers": 3, "evidence": 7 },
                          "proposal": null,
                          "open_questions": [{ "id": "q1", "ref": "notion:q1", "question": "Severity or age?", "blocking": true }],
                          "designs": [] },
                        { "identifier": "SOL-5700", "ref": "linear:SOL-5700", "title": "Bulk reschedule API",
                          "state": "Todo", "state_type": "unstarted", "branch": "simao/sol-5700",
                          "pull_requests": [], "opportunity": null, "proposal": null, "open_questions": [], "designs": [] },
                        { "identifier": "SOL-5701", "ref": "linear:SOL-5701", "title": "Started in the workbench",
                          "state": "Todo", "state_type": "unstarted", "pull_requests": [], "opportunity": null,
                          "proposal": null, "open_questions": [], "designs": [] },
                        { "identifier": "SOL-5500", "ref": "linear:SOL-5500", "title": "Shipped last week",
                          "state": "Done", "state_type": "completed", "completed_at": "2026-12-18T10:00:00Z",
                          "pull_requests": [], "opportunity": null, "proposal": null, "open_questions": [], "designs": [] },
                    ],
                    "steps": "…",
                }),
                false,
            )
        }
        "list_changes" => {
            assert_eq!(arguments["waiting_on_me"], true);
            reply(
                json!({
                    "changes": [{
                        "change": "SOL-5600", "ref": "change:SOL-5600", "title": "Keep the route order",
                        "linear": "SOL-5600", "draft": false, "updated": "2026-12-19T20:15:00Z",
                        "pull_requests": ["solea#1256", "web#88"], "requested_reviewers": ["simaofreitas"],
                        "merge": { "solea#1256": { "status": "Checks failing", "blockers": ["lint"] } },
                        "brief": { "author": "solea-bot", "stale": true },
                        "why": "Yours is the last review it waits on", "minutes": 6.4, "yours": ["solea#1256"],
                    }],
                    "total": 1, "next_cursor": null,
                }),
                false,
            )
        }
        "list_proposals" => {
            assert_eq!(arguments["status"], "Artifact review");
            reply(
                json!({
                    "proposals": [
                        { "id": "p1", "ref": "notion:p1", "name": "Bulk reschedule for weather days",
                          "status": "Artifact review", "area": "Scheduling", "size": "Small batch",
                          "designs": "https://x/designs/1", "created": "2026-12-18T16:30:00Z", "url": "https://notion.so/p1" },
                    ],
                    "total": 1, "next_cursor": null,
                }),
                false,
            )
        }
        "list_signals" => {
            assert_eq!(arguments["triage"], "Needs human");
            reply(
                json!({
                    "signals": [{ "id": "s1", "ref": "notion:s1", "summary": "TimeoutError in optimize_route",
                                  "quote": "Routes with 40 stops never load", "source": "Sentry", "speaker_role": "",
                                  "company": "Acme Pest", "type": "Bug", "url": "https://notion.so/s1",
                                  "created": "2026-12-19T21:50:00Z", "said_at": "" }],
                    "next_cursor": null,
                }),
                false,
            )
        }
        "get_today" => reply(
            json!({
                "built": "2026-12-20T06:00:00+00:00",
                "most_important": [
                    { "id": "review:SOL-5600", "title": "Review Jan's change", "why": "", "meta": "solea #1256",
                      "url": "https://x/reviews/change?key=SOL-5600", "mark": "" },
                    { "id": "review:branch:sf/fix", "title": "Merge your fix", "why": "It's approved.",
                      "meta": "solea #1644 · ready to merge", "url": "https://x/reviews/change?key=branch%3Asf%2Ffix",
                      "mark": "" },
                ],
                "if_time": [
                    { "id": "notion:proposal:p1", "title": "Review the designs", "why": "", "meta": "Proposal",
                      "url": "https://x/proposals/p1", "mark": "done" },
                    { "id": "notion:opportunity:o9", "title": "Look at the new Opportunity \"Portal requests fail\"",
                      "why": "", "meta": "New · 1 Signal", "url": "https://x/opportunities/o9", "mark": "" },
                    { "id": "notion:opportunity:o8", "title": "Seen", "why": "", "meta": "", "url": "", "mark": "tomorrow" },
                ],
                "columns": [], "url": "https://x/today",
            }),
            false,
        ),
        "publish_artifact" => reply(
            json!({ "done": "Published simao:bulk-reschedule v2." }),
            false,
        ),
        other => panic!("the daemon called {other}, which it shouldn't"),
    }
}

async fn daemon_for(base: &str, home: &Path, signed_in: bool) -> (String, Arc<Daemon>) {
    if signed_in {
        Credentials {
            url: base.into(),
            client_id: "mcp_client_1".into(),
            access_token: "mcp_at_0".into(),
            refresh_token: "mcp_rt_0".into(),
            expires_at: chrono::Utc::now() + chrono::Duration::hours(1),
        }
        .save(home)
        .unwrap();
    }
    std::fs::write(
        home.join("config.yaml"),
        format!("pipeline:\n  url: {base}\n"),
    )
    .unwrap();
    let config = Config::load_from(home.into()).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let daemon = Daemon::new(config.clone(), Store::open(&config.db_path()).unwrap());
    let router = workbench::api::router(daemon.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, daemon)
}

async fn today(url: &str) -> (u16, Value) {
    let response = reqwest::get(format!("{url}/today")).await.unwrap();
    (response.status().as_u16(), response.json().await.unwrap())
}

/// What the Super extension's `parse` checks before it shows an item.
fn the_extension_can_show(today: &Value) {
    assert!(today["generated_at"].is_string());
    for item in today["items"].as_array().expect("items") {
        for key in ["id", "kind", "title", "source", "updated_at", "detail"] {
            assert!(item[key].is_string(), "{key} of {item}");
        }
        assert!(["waiting", "running", "new"].contains(&item["group"].as_str().unwrap()));
        assert!(item["url"].is_string() || item["url"].is_null());
    }
}

fn ids(today: &Value, group: &str) -> Vec<String> {
    today["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["group"] == group)
        .map(|i| i["id"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn today_groups_live_items_in_the_extensions_shape() {
    let (base, fake) = fake_pipeline(vec![]).await;
    let home = tempfile::tempdir().unwrap();
    let (url, daemon) = daemon_for(&base, home.path(), true).await;
    // A thread already on SOL-5701 makes it running though Linear still says Todo.
    put_thread(&daemon, "linear:SOL-5701");

    let (status, body) = today(&url).await;
    assert_eq!(status, 200, "{body}");
    the_extension_can_show(&body);
    // The console's Today adds your own change and the Opportunity, and takes away the Proposal marked done there.
    assert_eq!(
        ids(&body, "waiting"),
        ["change:SOL-5600", "change:branch:sf/fix"]
    );
    assert_eq!(
        ids(&body, "running"),
        ["linear:SOL-5640", "linear:SOL-5701"]
    );
    assert_eq!(
        ids(&body, "new"),
        ["linear:SOL-5700", "notion:s1", "notion:o9"]
    );
    assert_eq!(body["problems"], json!([]));

    let items = body["items"].as_array().unwrap();
    let review = &items[0];
    assert_eq!(review["kind"], "pull_request");
    assert_eq!(review["title"], "Review: Keep the route order");
    assert_eq!(review["source"], "solea#1256");
    assert_eq!(review["url"], format!("{base}/reviews/change?key=SOL-5600"));
    let detail = review["detail"].as_str().unwrap();
    assert!(detail.starts_with("**Yours is the last review it waits on.** About 6 min to read."));
    assert!(detail.contains("- `solea#1256`: Checks failing (yours to review)\n  - lint"));
    assert!(detail.contains("before the newest commits"));

    let yours = &items[1];
    assert_eq!(yours["kind"], "change");
    assert_eq!(yours["title"], "Merge your fix");
    assert_eq!(yours["branch"], "sf/fix");
    assert_eq!(yours["source"], "solea #1644 · ready to merge");
    assert_eq!(
        yours["detail"],
        "**It's approved.**\n\nsolea #1644 · ready to merge"
    );
    let opportunity = items.last().unwrap();
    assert_eq!(opportunity["kind"], "opportunity");
    assert_eq!(opportunity["url"], "https://x/opportunities/o9");
    assert!(opportunity["branch"].is_null());

    let started = &items[2];
    assert_eq!(started["branch"], "simao/sol-5640-sort");
    let detail = started["detail"].as_str().unwrap();
    assert!(detail.starts_with("**In Progress**, High priority, in Cycle 12."));
    assert!(detail.contains("Urgent problems get buried: 7 Signals from 3 customers."));
    assert!(detail.contains("- Severity or age? (blocking)"));
    assert!(
        items[3]["thread"].is_string(),
        "the thread on SOL-5701 is named"
    );

    let signal = &items[5];
    assert_eq!(signal["kind"], "signal");
    assert_eq!(signal["source"], "Sentry");
    assert!(
        signal["detail"]
            .as_str()
            .unwrap()
            .contains("> Routes with 40 stops never load\n\n— Acme Pest")
    );

    let mut called = fake.lock().unwrap().called.clone();
    called.sort();
    assert_eq!(
        called,
        [
            "get_today",
            "get_work_brief",
            "list_changes",
            "list_proposals",
            "list_signals"
        ],
        "only the five read tools"
    );
}

#[tokio::test]
async fn a_source_that_fails_is_named_and_the_rest_still_show() {
    let (base, _fake) = fake_pipeline(vec!["list_changes"]).await;
    let home = tempfile::tempdir().unwrap();
    let (url, _daemon) = daemon_for(&base, home.path(), true).await;
    let (status, body) = today(&url).await;
    assert_eq!(status, 200, "{body}");
    the_extension_can_show(&body);
    // The change still comes from the console's Today; the Proposal is marked done there.
    assert_eq!(
        ids(&body, "waiting"),
        ["change:SOL-5600", "change:branch:sf/fix"]
    );
    let problems = body["problems"].as_array().unwrap();
    assert_eq!(problems.len(), 1);
    assert!(problems[0].as_str().unwrap().starts_with("Reviews: "));
}

#[tokio::test]
async fn without_a_sign_in_today_says_how_to_sign_in() {
    let (base, fake) = fake_pipeline(vec![]).await;
    let home = tempfile::tempdir().unwrap();
    let (url, _daemon) = daemon_for(&base, home.path(), false).await;
    let (status, body) = today(&url).await;
    assert_eq!(status, 502);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("wb pipeline login")
    );
    assert!(fake.lock().unwrap().called.is_empty());
}

fn put_thread(daemon: &Daemon, reference: &str) {
    use workbench::schema::{Origin, OriginKind, SCHEMA_VERSION, Thread, ThreadStatus};
    let now = chrono::Utc::now();
    daemon
        .store
        .put_thread(&Thread {
            schema_version: SCHEMA_VERSION,
            id: "thr_today0000001".into(),
            kind: "task".into(),
            title: "SOL-5701".into(),
            owner: "simao".into(),
            origin: Origin {
                kind: OriginKind::Linear,
                reference: reference.into(),
                url: None,
            },
            status: ThreadStatus::Running,
            repo: None,
            branch: Some("wb/thr_today0000001".into()),
            base_sha: None,
            base_ref: None,
            stages: vec![],
            sessions: vec![],
            watches: vec![reference.into()],
            seq: 0,
            created_at: now,
            updated_at: now,
        })
        .unwrap();
}

async fn send(url: &str, path: &str, body: Value) -> (u16, Value) {
    let response = reqwest::Client::new()
        .post(format!("{url}{path}"))
        .json(&body)
        .send()
        .await
        .unwrap();
    (response.status().as_u16(), response.json().await.unwrap())
}

fn sent(fake: &Shared, tool: &str) -> usize {
    fake.lock()
        .unwrap()
        .called
        .iter()
        .filter(|c| *c == tool)
        .count()
}

#[tokio::test]
async fn an_agents_write_waits_in_today_until_the_person_approves_it() {
    let (base, fake) = fake_pipeline(vec![]).await;
    let home = tempfile::tempdir().unwrap();
    let (url, _daemon) = daemon_for(&base, home.path(), true).await;
    let publish = json!({ "name": "bulk-reschedule", "body": "# v2" });

    let (status, asked) = send(
        &url,
        "/pipeline/proposed",
        json!({ "from": "super:chat-1", "tool": "publish_artifact", "arguments": publish, "why": "Refined the pitch" }),
    )
    .await;
    assert_eq!(status, 200, "{asked}");
    assert_eq!(asked["state"], "pending");
    assert_eq!(
        sent(&fake, "publish_artifact"),
        0,
        "nothing goes out before the person says so"
    );

    let (_, body) = today(&url).await;
    the_extension_can_show(&body);
    let first = &body["items"][0];
    let item = format!("write:{}", asked["id"].as_str().unwrap());
    assert_eq!(first["id"], item.as_str());
    assert_eq!(first["group"], "waiting");
    assert_eq!(first["kind"], "pipeline_write");
    assert_eq!(first["source"], "super:chat-1");
    let detail = first["detail"].as_str().unwrap();
    assert!(detail.contains("Refined the pitch") && detail.contains("\"bulk-reschedule\""));

    let (status, done) = send(
        &url,
        "/today/decisions",
        json!({ "item": item, "decision": "approve" }),
    )
    .await;
    assert_eq!(status, 200, "{done}");
    assert_eq!(done["done"], "Published simao:bulk-reschedule v2.");
    assert_eq!(sent(&fake, "publish_artifact"), 1);
    let (status, again) = send(
        &url,
        "/today/decisions",
        json!({ "item": item, "decision": "approve" }),
    )
    .await;
    assert_eq!(status, 400);
    assert!(again["error"].as_str().unwrap().contains("already done"));
    assert_eq!(
        sent(&fake, "publish_artifact"),
        1,
        "a second press sends nothing"
    );

    let record: Value = reqwest::get(format!(
        "{url}/pipeline/writes/{}",
        asked["id"].as_str().unwrap()
    ))
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(record["state"], "done");
    assert_eq!(record["asked_by"], "super:chat-1");
    let (_, body) = today(&url).await;
    assert_ne!(
        body["items"][0]["kind"], "pipeline_write",
        "it left Today once decided"
    );
}

#[tokio::test]
async fn a_denied_write_is_never_sent_and_keeps_the_note() {
    let (base, fake) = fake_pipeline(vec![]).await;
    let home = tempfile::tempdir().unwrap();
    let (url, _daemon) = daemon_for(&base, home.path(), true).await;
    let (_, asked) = send(
        &url,
        "/pipeline/proposed",
        json!({ "from": "super:chat-1", "tool": "publish_artifact", "arguments": {}, "why": "" }),
    )
    .await;
    let item = format!("write:{}", asked["id"].as_str().unwrap());
    let (status, done) = send(
        &url,
        "/today/decisions",
        json!({ "item": item, "decision": "request_changes", "note": "Keep the old title" }),
    )
    .await;
    assert_eq!(status, 200, "{done}");
    assert_eq!(done["done"], "Not sent: Keep the old title");
    assert_eq!(sent(&fake, "publish_artifact"), 0);
}

#[tokio::test]
async fn reads_run_at_once_and_each_tool_must_be_what_it_says() {
    let (base, _fake) = fake_pipeline(vec![]).await;
    let home = tempfile::tempdir().unwrap();
    let (url, _daemon) = daemon_for(&base, home.path(), true).await;
    let (status, brief) = send(&url, "/pipeline/read", json!({ "tool": "get_work_brief" })).await;
    assert_eq!(status, 200);
    assert!(brief["assigned"].is_array());
    let (status, refused) = send(
        &url,
        "/pipeline/read",
        json!({ "tool": "publish_artifact", "arguments": {} }),
    )
    .await;
    assert_eq!(status, 502);
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("pipeline_write")
    );
    let (status, refused) = send(
        &url,
        "/pipeline/proposed",
        json!({ "from": "x", "tool": "list_proposals", "arguments": {} }),
    )
    .await;
    assert_eq!(status, 400);
    assert!(refused["error"].as_str().unwrap().contains("only reads"));
    let (status, refused) = send(
        &url,
        "/pipeline/proposed",
        json!({ "from": "x", "tool": "delete_everything", "arguments": {} }),
    )
    .await;
    assert_eq!(status, 400);
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("no tool called delete_everything")
    );
}

#[tokio::test]
async fn the_consoles_page_calls_go_through_with_the_persons_sign_in() {
    let (base, fake) = fake_pipeline(vec![]).await;
    let home = tempfile::tempdir().unwrap();
    let (url, _daemon) = daemon_for(&base, home.path(), true).await;
    let http = reqwest::Client::new();

    let read = http
        .get(format!("{url}/console/api/today?fresh=1"))
        .send()
        .await
        .unwrap();
    assert_eq!(read.status().as_u16(), 200);
    assert_eq!(
        read.json::<Value>().await.unwrap(),
        json!({ "briefing": { "left": 2 } })
    );
    let marked = http
        .post(format!("{url}/console/api/today"))
        .body(r#"{"action":"done","item":"review:SOL-1"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(marked.status().as_u16(), 200);
    // The pipeline's own refusal comes back as it is.
    let refused = http
        .get(format!("{url}/console/api/lists/signals"))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status().as_u16(), 401);
    let climbing = http
        .get(format!("{url}/console/api/today/%2E%2E/%2E%2E/mcp"))
        .send()
        .await
        .unwrap();
    assert_ne!(climbing.status().as_u16(), 200);

    let calls = fake.lock().unwrap().console.clone();
    assert_eq!(
        calls,
        [
            (
                "GET".into(),
                "/api/today?fresh=1".into(),
                "Bearer mcp_at_0".into(),
                String::new()
            ),
            (
                "POST".into(),
                "/api/today".into(),
                "Bearer mcp_at_0".into(),
                r#"{"action":"done","item":"review:SOL-1"}"#.into()
            ),
            (
                "GET".into(),
                "/api/lists/signals".into(),
                "Bearer mcp_at_0".into(),
                String::new()
            ),
        ]
    );
}

#[tokio::test]
async fn a_picture_comes_only_from_the_peoples_picture_hosts() {
    let (base, _fake) = fake_pipeline(vec![]).await;
    let home = tempfile::tempdir().unwrap();
    let (url, _daemon) = daemon_for(&base, home.path(), true).await;
    // The stand-in pipeline's own site is the pipeline's, so a foreign host stands in for any other.
    for asked in [
        "https://example.com/me.png".to_string(),
        "http://lh3.googleusercontent.com/a/x".into(),
        "nonsense".into(),
    ] {
        let answer = reqwest::Client::new()
            .get(format!("{url}/console/picture"))
            .query(&[("url", asked.as_str())])
            .send()
            .await
            .unwrap();
        assert_eq!(answer.status().as_u16(), 400, "{asked}");
    }
}

#[tokio::test]
async fn the_consoles_forms_and_framed_pages_come_back_as_they_are() {
    let (base, fake) = fake_pipeline(vec![]).await;
    let home = tempfile::tempdir().unwrap();
    let (url, _daemon) = daemon_for(&base, home.path(), true).await;
    let http = reqwest::Client::new();

    let reminded = http
        .post(format!("{url}/console/remind"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("path=%2Ftoday&csrf=")
        .send()
        .await
        .unwrap();
    assert_eq!(reminded.status().as_u16(), 200);
    let page = http
        .get(format!("{url}/console/artifacts/pedro/plan/raw/"))
        .send()
        .await
        .unwrap();
    assert_eq!(page.headers()["content-type"], "text/html");
    assert_eq!(page.text().await.unwrap(), "<h1>The plan</h1>");
    // A thumbnail on the pipeline's own site comes as the signed-in person.
    let picture: Value = http
        .get(format!("{url}/console/picture"))
        .query(&[(
            "url",
            format!("{base}/artifacts/pedro/plan/preview.jpg?v=2"),
        )])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(picture["data"], "data:image/jpeg;base64,/9j/", "{picture}");
    // A pull request's screen recording comes the same way.
    let recording: Value = http
        .get(format!("{url}/console/picture"))
        .query(&[(
            "url",
            format!("{base}/today/media?pull=Solea-AI%2Fsolea%231&url=x"),
        )])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        recording["data"], "data:video/mp4;base64,AAAAGA==",
        "{recording}"
    );

    let removed = http
        .delete(format!("{url}/console/api/artifacts/pedro/plan"))
        .send()
        .await
        .unwrap();
    assert_eq!(removed.status().as_u16(), 200);

    let fake = fake.lock().unwrap();
    assert_eq!(fake.forms, ["/remind"]);
    assert!(
        fake.console
            .iter()
            .any(|c| c.0 == "DELETE" && c.1 == "/api/artifacts/pedro/plan")
    );
    let thumbnail = fake
        .console
        .iter()
        .find(|c| c.1.ends_with("preview.jpg?v=2"))
        .unwrap();
    assert_eq!(thumbnail.2, "Bearer mcp_at_0");
}

#[tokio::test]
async fn the_page_can_leave_a_report_in_the_log() {
    let (base, _fake) = fake_pipeline(vec![]).await;
    let home = tempfile::tempdir().unwrap();
    let (url, _daemon) = daemon_for(&base, home.path(), true).await;
    let answer = reqwest::Client::new()
        .post(format!("{url}/console-log"))
        .body("TypeError at /artifacts/x: the operation is insecure")
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status().as_u16(), 204);
}
