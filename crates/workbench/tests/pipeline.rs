//! Signing in to the product pipeline and reading briefs from it, against a stand-in pipeline that speaks the same
//! OAuth and MCP as the real one: discovery, dynamic registration, PKCE, rotating refresh tokens, stateless JSON MCP.

use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use workbench::client::Daemon as Client;
use workbench::config::Config;
use workbench::daemon::{Daemon, StartThread};
use workbench::pipeline::{self, Credentials};
use workbench::schema::{EventType, OriginKind, ThreadStatus};
use workbench::store::Store;
use workbench::worktree::Base;

#[derive(Default)]
struct Fake {
    base: String,
    challenge: String,
    redirect: String,
    /// Access tokens the server takes, and refresh tokens it will swap once each.
    access: Vec<String>,
    refresh: Vec<String>,
    issued: u32,
    asked_for: Vec<Value>,
    /// The one Proposal's status, on the second page of the list; None makes `set_proposal_status` refuse.
    proposal: Option<String>,
    moved: Vec<Value>,
}

type Shared = Arc<Mutex<Fake>>;

async fn fake_pipeline() -> (String, Shared) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let fake = Arc::new(Mutex::new(Fake {
        base: base.clone(),
        ..Fake::default()
    }));
    let router = Router::new()
        .route("/.well-known/oauth-authorization-server", get(metadata))
        .route("/oauth/register", post(register))
        .route("/oauth/authorize", get(authorize))
        .route("/oauth/token", post(token))
        .route("/mcp", post(mcp))
        .with_state(fake.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (base, fake)
}

async fn metadata(State(fake): State<Shared>) -> Json<Value> {
    let base = fake.lock().unwrap().base.clone();
    Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/oauth/authorize"),
        "token_endpoint": format!("{base}/oauth/token"),
        "registration_endpoint": format!("{base}/oauth/register"),
        "code_challenge_methods_supported": ["S256"],
    }))
}

async fn register(State(fake): State<Shared>, Json(body): Json<Value>) -> Json<Value> {
    assert_eq!(body["token_endpoint_auth_method"], "none");
    let uri = body["redirect_uris"][0].as_str().unwrap().to_string();
    assert!(uri.starts_with("http://127.0.0.1:"), "a loopback redirect");
    fake.lock().unwrap().redirect = uri;
    Json(json!({ "client_id": "mcp_client_1", "redirect_uris": body["redirect_uris"] }))
}

/// Stands in for Google sign-in and the Allow page: the person allows at once.
async fn authorize(
    State(fake): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Redirect {
    assert_eq!(q["code_challenge_method"], "S256");
    assert_eq!(q["client_id"], "mcp_client_1");
    let mut fake = fake.lock().unwrap();
    assert_eq!(q["redirect_uri"], fake.redirect);
    fake.challenge = q["code_challenge"].clone();
    Redirect::to(&format!(
        "{}?code=mcp_code_1&state={}",
        q["redirect_uri"], q["state"]
    ))
}

async fn token(State(fake): State<Shared>, Form(form): Form<HashMap<String, String>>) -> Response {
    let mut fake = fake.lock().unwrap();
    match form["grant_type"].as_str() {
        "authorization_code" => {
            let digest = Sha256::digest(form["code_verifier"].as_bytes());
            let s256 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
            if form["code"] != "mcp_code_1" || s256 != fake.challenge {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_grant" })),
                )
                    .into_response();
            }
        }
        "refresh_token" => {
            let Some(at) = fake
                .refresh
                .iter()
                .position(|r| *r == form["refresh_token"])
            else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_grant" })),
                )
                    .into_response();
            };
            fake.refresh.remove(at);
        }
        _ => return StatusCode::BAD_REQUEST.into_response(),
    }
    fake.issued += 1;
    let (access, refresh) = (
        format!("mcp_at_{}", fake.issued),
        format!("mcp_rt_{}", fake.issued),
    );
    fake.access.push(access.clone());
    fake.refresh.push(refresh.clone());
    Json(json!({ "access_token": access, "refresh_token": refresh, "token_type": "Bearer", "expires_in": 3600 }))
        .into_response()
}

async fn mcp(
    State(fake): State<Shared>,
    headers: HeaderMap,
    Json(message): Json<Value>,
) -> Response {
    let bearer = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    let mut fake = fake.lock().unwrap();
    if !fake.access.iter().any(|a| a == bearer) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalid_token" })),
        )
            .into_response();
    }
    assert_eq!(message["method"], "tools/call");
    let arguments = message["params"]["arguments"].clone();
    let answer = |text: Value, error: bool| {
        Json(json!({
            "jsonrpc": "2.0",
            "id": message["id"],
            "result": { "content": [{ "type": "text", "text": text.to_string() }], "isError": error },
        }))
        .into_response()
    };
    match message["params"]["name"].as_str().unwrap() {
        "list_proposals" if arguments["cursor"] == "2" => {
            let status = fake.proposal.clone().unwrap_or("Artifact review".into());
            return answer(
                json!({ "proposals": [{ "id": "p-1", "status": status }], "next_cursor": null }),
                false,
            );
        }
        "list_proposals" => {
            return answer(
                json!({ "proposals": [{ "id": "p-0", "status": "Shipped" }], "next_cursor": "2" }),
                false,
            );
        }
        "set_proposal_status" => {
            fake.moved.push(arguments.clone());
            if fake.proposal.is_none() {
                return answer(json!("You can't do that from your account."), true);
            }
            let status = arguments["status"].as_str().unwrap().to_string();
            let done = format!("Moved to {status}.");
            fake.proposal = Some(status);
            return answer(json!({ "done": done }), false);
        }
        name => assert_eq!(name, "get_work_brief"),
    }
    fake.asked_for.push(arguments.clone());
    let brief = json!({
        "item": { "kind": "issue", "value": arguments["item"] },
        "issue": { "identifier": arguments["item"], "title": "Reschedule from the visit", "state": "Todo" },
        "opportunity": { "name": "Reschedule without the calendar", "summary": "", "customers": 4, "evidence": 9 },
        "signals": [{ "quote": "I open the calendar every time", "speaker_role": "office manager", "source": "Intercom" }],
        "proposals": [], "bets": [], "designs": [], "decisions": [],
        "open_questions": [{ "id": "q1", "question": "Notify the customer?", "blocking": true }],
        "picked_up_by": null, "pull_requests": [],
    });
    Json(json!({
        "jsonrpc": "2.0",
        "id": message["id"],
        "result": { "content": [{ "type": "text", "text": brief.to_string() }], "structuredContent": brief, "isError": false },
    }))
    .into_response()
}

/// What the browser does: follow the authorize address and its redirect back to the workbench.
async fn allow_in_browser(url: String) {
    let response = reqwest::get(url).await.unwrap();
    assert!(response.status().is_success());
    assert!(response.text().await.unwrap().contains("Signed in"));
}

#[tokio::test]
async fn signing_in_reads_briefs_and_refreshes_tokens_once_each() {
    let (base, fake) = fake_pipeline().await;
    let home = tempfile::tempdir().unwrap();

    let sign_in = pipeline::begin_sign_in(&base).await.unwrap();
    let browser = tokio::spawn(allow_in_browser(sign_in.authorize_url.clone()));
    let credentials = sign_in.finish(home.path()).await.unwrap();
    browser.await.unwrap();
    assert_eq!(credentials.access_token, "mcp_at_1");
    assert_eq!(
        Credentials::load(home.path()).unwrap().unwrap(),
        credentials
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(Credentials::path(home.path()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "only its owner reads the tokens");
    }

    let client = pipeline::Client::new(home.path().into(), &base);
    assert!(client.status().signed_in);
    let brief = client.work_brief(Some("linear:SOL-5640")).await.unwrap();
    assert_eq!(brief["issue"]["title"], "Reschedule from the visit");
    assert_eq!(
        fake.lock().unwrap().asked_for[0],
        json!({ "item": "SOL-5640" })
    );

    // An access token about to run out is refreshed first, and the new refresh token replaces the used one.
    let mut stale = Credentials::load(home.path()).unwrap().unwrap();
    stale.expires_at = chrono::Utc::now();
    stale.save(home.path()).unwrap();
    client.work_brief(None).await.unwrap();
    let refreshed = Credentials::load(home.path()).unwrap().unwrap();
    assert_eq!(
        (
            refreshed.access_token.as_str(),
            refreshed.refresh_token.as_str()
        ),
        ("mcp_at_2", "mcp_rt_2")
    );

    // A token the server stopped taking is refreshed once and the call retried.
    fake.lock().unwrap().access.clear();
    client.work_brief(Some("SOL-1")).await.unwrap();
    assert_eq!(
        Credentials::load(home.path())
            .unwrap()
            .unwrap()
            .access_token,
        "mcp_at_3"
    );

    // Disconnected on the Tokens page: the refresh is turned down and the error says to sign in again.
    {
        let mut fake = fake.lock().unwrap();
        fake.access.clear();
        fake.refresh.clear();
    }
    let error = client.work_brief(Some("SOL-1")).await.unwrap_err();
    assert!(
        format!("{error:#}").contains("wb pipeline login"),
        "{error:#}"
    );
}

#[tokio::test]
async fn without_a_sign_in_the_brief_says_how_to_get_one() {
    let home = tempfile::tempdir().unwrap();
    let client = pipeline::Client::new(home.path().into(), "http://127.0.0.1:9");
    assert!(!client.status().signed_in);
    let error = client.work_brief(Some("SOL-1")).await.unwrap_err();
    assert!(format!("{error:#}").contains("wb pipeline login"));
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn a_thread_started_from_an_issue_gets_its_brief() {
    let (base, _fake) = fake_pipeline().await;
    let home = tempfile::tempdir().unwrap();
    Credentials {
        url: base.clone(),
        client_id: "mcp_client_1".into(),
        access_token: "mcp_at_0".into(),
        refresh_token: "mcp_rt_0".into(),
        expires_at: chrono::Utc::now(),
    }
    .save(home.path())
    .unwrap();
    _fake.lock().unwrap().refresh.push("mcp_rt_0".into());
    std::fs::write(
        home.path().join("config.yaml"),
        format!(
            "agents:\n  fake: {}\nwb: {}\npipeline:\n  url: {base}\nthreads:\n  solo:\n    stages:\n      - name: work\n        roles:\n          agent: {{ agent: fake, auto_allow: true }}\n",
            env!("CARGO_BIN_EXE_wb-fake-agent"),
            env!("CARGO_BIN_EXE_wb")
        ),
    )
    .unwrap();
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "--quiet", "-b", "main"]);
    git(
        repo.path(),
        &[
            "-c",
            "user.email=t@example.com",
            "-c",
            "user.name=T",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "start",
        ],
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = Config::load_from(home.path().into()).unwrap();
    config.port = listener.local_addr().unwrap().port();
    let daemon = Daemon::new(config.clone(), Store::open(&config.db_path()).unwrap());
    let router = workbench::api::router(daemon.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = Client::new(&config);
    assert!(client.pipeline().await.unwrap().signed_in);

    let thread = client
        .start(&StartThread {
            task: String::new(),
            repo: Some(repo.path().to_string_lossy().into()),
            agent: Some("fake".into()),
            base: Base::Here,
            kind: Some("solo".into()),
            work: Some("sol-5640".into()),
        })
        .await
        .unwrap();
    assert_eq!(thread.origin.kind, OriginKind::Linear);
    assert_eq!(thread.watches, vec!["linear:SOL-5640".to_string()]);

    client
        .follow(&thread.id, 0, |event| {
            let over = event.kind == EventType::ThreadStatus
                && matches!(
                    event.data["status"].as_str(),
                    Some("done" | "failed" | "stopped")
                );
            Ok(!over)
        })
        .await
        .unwrap();
    let view = client.thread(&thread.id).await.unwrap();
    assert_eq!(view.thread.status, ThreadStatus::Done);
    assert_eq!(view.thread.title, "SOL-5640 Reschedule from the visit");

    let artifacts = client.artifacts(&thread.id).await.unwrap();
    let brief = artifacts
        .iter()
        .find(|a| a.kind == "brief")
        .expect("the brief is kept on the thread");
    assert_eq!(brief.produced_by, "pipeline");
    let body: Value = serde_json::from_str(&brief.body).unwrap();
    assert_eq!(
        body["open_questions"][0]["question"],
        "Notify the customer?"
    );

    // The agent got the task after the brief, and wrote it in its worktree.
    let tree = view.sessions[0].worktree.clone().unwrap();
    let written =
        std::fs::read_to_string(Path::new(&tree.path).join("fake-work-agent.txt")).unwrap();
    assert_eq!(written.trim(), "Pick up sol-5640: do what its brief asks.");
}

async fn daemon_signed_in_to(base: &str, home: &Path) -> String {
    Credentials {
        url: base.into(),
        client_id: "mcp_client_1".into(),
        access_token: "mcp_at_0".into(),
        refresh_token: "mcp_rt_0".into(),
        expires_at: chrono::Utc::now() + chrono::Duration::hours(1),
    }
    .save(home)
    .unwrap();
    std::fs::write(
        home.join("config.yaml"),
        format!("pipeline:\n  url: {base}\n"),
    )
    .unwrap();
    let config = Config::load_from(home.into()).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let daemon = Daemon::new(config.clone(), Store::open(&config.db_path()).unwrap());
    let router = workbench::api::router(daemon);
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}

async fn decide(url: &str, item: &str, decision: &str, note: &str) -> (u16, Value) {
    let response = reqwest::Client::new()
        .post(format!("{url}/today/decisions"))
        .json(&json!({ "item": item, "decision": decision, "note": note }))
        .send()
        .await
        .unwrap();
    (response.status().as_u16(), response.json().await.unwrap())
}

async fn writes(url: &str) -> Vec<Value> {
    let response = reqwest::get(format!("{url}/pipeline/writes"))
        .await
        .unwrap();
    response.json().await.unwrap()
}

#[tokio::test]
async fn a_decision_moves_a_proposal_once_and_is_kept() {
    let (base, fake) = fake_pipeline().await;
    let home = tempfile::tempdir().unwrap();
    let url = daemon_signed_in_to(&base, home.path()).await;
    {
        let mut fake = fake.lock().unwrap();
        fake.access.push("mcp_at_0".into());
        fake.proposal = Some("Artifact review".into());
    }

    let (status, body) = decide(&url, "notion:p-1", "approve", "").await;
    assert_eq!((status, &body["done"]), (200, &json!("Moved to Aligned.")));

    // Now at the betting table: a second press must not move it, or write anything.
    let (status, body) = decide(&url, "notion:p-1", "request_changes", "Too big").await;
    assert_eq!(status, 400);
    assert!(
        body["error"].as_str().unwrap().contains("Aligned"),
        "{body}"
    );

    fake.lock().unwrap().proposal = Some("Prototyping".into());
    let (status, _) = decide(&url, "proposal:p-1", "request_changes", " Too big ").await;
    assert_eq!(status, 200);
    assert_eq!(
        fake.lock().unwrap().moved,
        vec![
            json!({ "proposal_id": "p-1", "status": "Aligned" }),
            json!({ "proposal_id": "p-1", "status": "Drafting", "reason": "Too big" }),
        ]
    );
    let kept = writes(&url).await;
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[0]["item"], "proposal:p-1");
    assert_eq!(kept[0]["state"], "done");
    assert_eq!(kept[0]["answer"], "Moved to Drafting.");
    assert_eq!(kept[0]["arguments"]["reason"], "Too big");
}

#[tokio::test]
async fn a_refused_decision_is_kept_and_one_with_nowhere_to_go_sends_nothing() {
    let (base, fake) = fake_pipeline().await;
    let home = tempfile::tempdir().unwrap();
    let url = daemon_signed_in_to(&base, home.path()).await;
    fake.lock().unwrap().access.push("mcp_at_0".into());

    for (item, says) in [
        ("pr:Solea-AI/solea#12", "pull request"),
        ("linear:SOL-1", "not something to approve"),
        ("notion:p-9", "no Proposal p-9"),
    ] {
        let (status, body) = decide(&url, item, "approve", "").await;
        assert_eq!(status, 400);
        assert!(body["error"].as_str().unwrap().contains(says), "{body}");
    }
    assert!(writes(&url).await.is_empty());

    let (status, _) = decide(&url, "notion:p-1", "approve", "").await;
    assert_eq!(status, 400);
    let kept = writes(&url).await;
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0]["state"], "failed");
    assert!(kept[0]["answer"].as_str().unwrap().contains("your account"));
}
