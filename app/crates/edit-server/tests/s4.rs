//! Slice 4: signing in (PKCE and a device code), a refused token renewed, the relay, R2 (presigned, multipart,
//! resumed from its journal), Convex, the channels and groups under the kinds rule, seen and Done, avatars and the
//! YouTube sign-in from Chrome. Everything answers from a mock accounts site, relay and R2 in this process.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice
)]

mod common;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use common::{bare, Client, Home};
use edit_server::accounts::base64url;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// What a test waits for at most.
const PATIENCE: Duration = Duration::from_secs(30);

/// The log, the YouTube sign-in's Chrome folder and the avatars' memory are the process's: tests take turns.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// ── The mock accounts site, relay and R2 ──

#[derive(Default)]
struct World {
    base: String,
    perms: Vec<String>,
    admin: bool,
    /// The PKCE challenge from the authorize URL the browser was sent to.
    challenge: Option<String>,
    /// The device code was approved on the site.
    approved: bool,
    issued: u32,
    access: HashSet<String>,
    refresh: HashSet<String>,
    /// Access tokens the relay turns away (401).
    refuse: HashSet<String>,
    grants: Vec<String>,
    revoked: Vec<String>,
    objects: HashMap<String, Vec<u8>>,
    uploads: HashMap<String, HashMap<u64, Vec<u8>>>,
    creates: u32,
    part_puts: HashMap<u64, u32>,
    /// A part R2 refuses once (403).
    fail_part: Option<u64>,
    convex: Vec<(String, String, Value)>,
    answers: HashMap<String, Value>,
    relay_gets: Vec<String>,
    /// Whose sign-ins are made ("": person-1).
    sub: String,
    /// What a renewal is refused with beside `invalid_grant`: its person was removed from the team.
    removed: Value,
    /// What the accounts site was told of clearing (`/app/removed`).
    cleared: Vec<Value>,
}

type Shared = Arc<StdMutex<World>>;

fn refused(status: StatusCode, error: &str) -> Response {
    (status, Json(json!({ "error": error }))).into_response()
}

fn jwt(world: &World, n: u32) -> String {
    let claims = json!({
        "sub": if world.sub.is_empty() { "person-1" } else { &world.sub },
        "email": "sam@example.com",
        "name": "Sam",
        "perms": world.perms,
        "admin": world.admin,
        "n": n,
    });
    format!(
        "{}.{}.sig{n}",
        base64url(br#"{"alg":"none"}"#),
        base64url(claims.to_string().as_bytes())
    )
}

fn issue(world: &mut World) -> Value {
    world.issued += 1;
    let n = world.issued;
    let access = jwt(world, n);
    let refresh = format!("refresh-{n}-abcdefgh");
    world.access.insert(access.clone());
    world.refresh.insert(refresh.clone());
    json!({
        "access_token": access,
        "refresh_token": refresh,
        "expires_in": 3600,
        "token_type": "Bearer",
        "user": { "email": "sam@example.com", "name": "Sam" },
    })
}

async fn token(State(world): State<Shared>, Json(body): Json<Value>) -> Response {
    let mut world = world.lock().unwrap();
    let grant = body["grant_type"].as_str().unwrap_or_default().to_owned();
    world.grants.push(grant.clone());
    match grant.as_str() {
        "authorization_code" => {
            let verifier = body["code_verifier"].as_str().unwrap_or_default();
            let challenge = base64url(&Sha256::digest(verifier.as_bytes()));
            if body["code"] != "good-code" || world.challenge.as_deref() != Some(challenge.as_str())
            {
                return refused(StatusCode::BAD_REQUEST, "invalid_grant");
            }
            Json(issue(&mut world)).into_response()
        }
        "refresh_token" => {
            if !world.removed.is_null() {
                assert_eq!(body["clears"], "1", "this Edit says it knows what to do");
                let said = json!({ "error": "invalid_grant", "removed": world.removed });
                return (StatusCode::BAD_REQUEST, Json(said)).into_response();
            }
            let given = body["refresh_token"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            if !world.refresh.remove(&given) {
                return refused(StatusCode::BAD_REQUEST, "invalid_grant");
            }
            Json(issue(&mut world)).into_response()
        }
        "urn:ietf:params:oauth:grant-type:device_code" => {
            if !world.approved {
                return refused(StatusCode::BAD_REQUEST, "authorization_pending");
            }
            world.approved = false;
            Json(issue(&mut world)).into_response()
        }
        _ => refused(StatusCode::BAD_REQUEST, "unsupported_grant_type"),
    }
}

async fn device(State(world): State<Shared>) -> Json<Value> {
    let base = world.lock().unwrap().base.clone();
    Json(json!({
        "device_code": "device-1",
        "user_code": "ABCD-EFGH",
        "verification_uri": format!("{base}/device"),
        "verification_uri_complete": format!("{base}/device?code=ABCD-EFGH"),
        "expires_in": 600,
        "interval": 0.02,
    }))
}

async fn revoke(State(world): State<Shared>, Json(body): Json<Value>) -> Json<Value> {
    let given = body["token"].as_str().unwrap_or_default().to_owned();
    world.lock().unwrap().revoked.push(given);
    Json(json!({}))
}

/// The relay's check of the bearer token: whether it's one it takes.
fn signed(world: &World, headers: &HeaderMap) -> bool {
    let given = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default();
    !world.refuse.contains(given) && world.access.contains(given)
}

async fn r2(
    State(world): State<Shared>,
    Path(route): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut world = world.lock().unwrap();
    if !signed(&world, &headers) {
        return refused(StatusCode::UNAUTHORIZED, "sign in again");
    }
    let key = body["key"].as_str().unwrap_or_default().to_owned();
    let base = world.base.clone();
    let answer = match route.as_str() {
        "url" => json!({ "url": format!("{base}/r2/{key}") }),
        "head" => match world.objects.get(&key) {
            Some(bytes) => {
                json!({ "exists": true, "size": bytes.len(), "etag": format!("\"e{}\"", bytes.len()) })
            }
            None => json!({ "exists": false }),
        },
        "list" => {
            let prefix = body["prefix"].as_str().unwrap_or_default();
            let mut objects: Vec<Value> = world
                .objects
                .iter()
                .filter(|(key, _)| key.starts_with(prefix))
                .map(|(key, bytes)| json!({ "key": key, "size": bytes.len() }))
                .collect();
            objects.sort_by(|a, b| a["key"].as_str().cmp(&b["key"].as_str()));
            json!({ "objects": objects })
        }
        "delete" => {
            for key in body["keys"].as_array().into_iter().flatten() {
                world.objects.remove(key.as_str().unwrap_or_default());
            }
            json!({ "ok": true })
        }
        "multipart/create" => {
            world.creates += 1;
            let id = format!("upload-{}", world.creates);
            world.uploads.insert(id.clone(), HashMap::new());
            json!({ "uploadId": id })
        }
        "multipart/urls" => {
            let id = body["uploadId"].as_str().unwrap_or_default();
            let urls: serde_json::Map<String, Value> = body["parts"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|n| (n.to_string(), json!(format!("{base}/part/{id}/{n}"))))
                .collect();
            json!({ "urls": urls })
        }
        "multipart/complete" => {
            let id = body["uploadId"].as_str().unwrap_or_default();
            let Some(parts) = world.uploads.remove(id) else {
                return refused(StatusCode::NOT_FOUND, "NoSuchUpload");
            };
            let mut numbers: Vec<u64> = parts.keys().copied().collect();
            numbers.sort_unstable();
            let joined: Vec<u8> = numbers.iter().flat_map(|n| parts[n].clone()).collect();
            let size = joined.len();
            world.objects.insert(key, joined);
            json!({ "size": size })
        }
        "multipart/abort" => {
            let id = body["uploadId"].as_str().unwrap_or_default().to_owned();
            world.uploads.remove(&id);
            json!({ "ok": true })
        }
        _ => return refused(StatusCode::NOT_FOUND, "not found"),
    };
    Json(answer).into_response()
}

async fn object_put(
    State(world): State<Shared>,
    Path(key): Path<String>,
    bytes: Bytes,
) -> Response {
    let etag = format!("\"e{}\"", bytes.len());
    world.lock().unwrap().objects.insert(key, bytes.to_vec());
    ([(header::ETAG, etag)], "").into_response()
}

async fn object_get(State(world): State<Shared>, Path(key): Path<String>) -> Response {
    match world.lock().unwrap().objects.get(&key) {
        Some(bytes) => (
            [(header::ETAG, format!("\"e{}\"", bytes.len()))],
            bytes.clone(),
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn part_put(
    State(world): State<Shared>,
    Path((id, n)): Path<(String, u64)>,
    bytes: Bytes,
) -> Response {
    let mut world = world.lock().unwrap();
    *world.part_puts.entry(n).or_default() += 1;
    if world.fail_part == Some(n) {
        world.fail_part = None;
        return (
            StatusCode::FORBIDDEN,
            "<Error><Code>AccessDenied</Code><Message>Not this time</Message></Error>",
        )
            .into_response();
    }
    let Some(upload) = world.uploads.get_mut(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    upload.insert(n, bytes.to_vec());
    ([(header::ETAG, format!("\"p{n}\""))], "").into_response()
}

async fn convex(
    State(world): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut world = world.lock().unwrap();
    if !signed(&world, &headers) {
        return refused(StatusCode::UNAUTHORIZED, "sign in again");
    }
    let kind = body["kind"].as_str().unwrap_or_default().to_owned();
    let path = body["path"].as_str().unwrap_or_default().to_owned();
    world
        .convex
        .push((kind, path.clone(), body["args"].clone()));
    let value = world.answers.get(&path).cloned().unwrap_or(Value::Null);
    if let Some(error) = value.get("__error").and_then(Value::as_str) {
        return Json(json!({ "status": "error", "errorMessage": error })).into_response();
    }
    Json(json!({ "status": "success", "value": value })).into_response()
}

async fn channels_relay(
    State(world): State<Shared>,
    Path(route): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let mut world = world.lock().unwrap();
    if !signed(&world, &headers) {
        return refused(StatusCode::UNAUTHORIZED, "sign in again");
    }
    world
        .relay_gets
        .push(format!("{route}?{}", query.unwrap_or_default()));
    match route.as_str() {
        "resolve" => Json(json!({ "channel": { "youtubeId": "UC123", "title": "Case Files", "handle": "@casefiles" } }))
            .into_response(),
        "videos" => Json(json!({ "channel": { "youtubeId": "UC123", "title": "Case Files" }, "videos": [{ "id": "v1", "title": "One" }] }))
            .into_response(),
        _ => refused(StatusCode::NOT_FOUND, "not found"),
    }
}

/// The mock, listening on loopback: its base URL and its world.
async fn mock() -> (String, Shared) {
    let world: Shared = Arc::default();
    let router = Router::new()
        .route("/app/token", post(token))
        .route("/app/device", post(device))
        .route("/app/revoke", post(revoke))
        .route(
            "/app/removed",
            post(
                |State(world): State<Shared>, Json(body): Json<Value>| async move {
                    world.lock().unwrap().cleared.push(body);
                    Json(json!({ "ok": true }))
                },
            ),
        )
        .route(
            "/.well-known/jwks.json",
            get(|| async { Json(json!({ "keys": [] })) }),
        )
        .route("/v1/cloud/r2/{*route}", post(r2))
        .route("/v1/cloud/convex", post(convex))
        .route("/v1/channels/{route}", get(channels_relay))
        .route("/r2/{*key}", put(object_put).get(object_get))
        .route("/part/{id}/{n}", put(part_put))
        .with_state(Arc::clone(&world));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    world.lock().unwrap().base = base.clone();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (base, world)
}

/// An Edit on a temporary home that asks the mock, with short waits.
fn open(home: &Home, base: &str) -> Client {
    let client = Client::open(home);
    let app = &client.app;
    app.accounts.configure(|settings| {
        settings.url = base.to_owned();
        settings.relay_token = None;
        settings.open_browser = false;
        settings.desktop_notices = false;
    });
    app.accounts.set_timing(|timing| {
        timing.token_wait = Duration::from_millis(100);
        timing.invalid_grant = Duration::from_millis(10);
        timing.first = Duration::from_millis(50);
        timing.then = Duration::from_millis(50);
    });
    app.relay.set_url(base);
    app.relay.set_unchecked_wait(Duration::from_millis(0));
    app.cloud.set_timing(|timing| {
        timing.retry_unit = Duration::from_millis(1);
        timing.file_part = 1 << 20;
        timing.resumable_from = 1 << 20;
        timing.query_retry = Duration::from_millis(10);
    });
    client
}

/// Signed in with a device code the mock approves, with `perms`.
async fn sign_in_with_code(client: &Client, world: &Shared, perms: &[&str], admin: bool) {
    {
        let mut world = world.lock().unwrap();
        world.perms = perms.iter().map(|perm| (*perm).to_owned()).collect();
        world.admin = admin;
    }
    let started = client.post("/api/account/device", json!({})).await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.text());
    let shown = started.json();
    assert_eq!(shown["device"]["user_code"], "ABCD-EFGH");
    assert_eq!(shown["signing_in"], true);
    world.lock().unwrap().approved = true;
    tokio::time::timeout(PATIENCE, client.app.accounts.device_polled())
        .await
        .unwrap();
    let status = client.get("/api/account").await.json();
    assert_eq!(status["signed_in"], true, "{status}");
    assert_eq!(status["device"], Value::Null);
    let host = client.get("/api/host/status").await.json();
    assert_eq!(host["signed_in"], true);
    assert_eq!(host["person"], status["person"]["email"]);
    assert_eq!(host["admin"], status["admin"]);
}

fn query_of(url: &str, name: &str) -> String {
    reqwest::Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
        .unwrap()
}

// ── Signing in ──

// Dec 22: Edit opened from another device over the tailnet only had a code to sign in with.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_on_the_tailnet_goes_to_google_and_comes_back_to_edit() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let host = "mandalorian.tail863066.ts.net:5173";
    client
        .app
        .allowed_hosts
        .write()
        .push("mandalorian.tail863066.ts.net".to_owned());
    let page = format!("https://{host}");
    let ask = |method: Method, path: String| {
        let mut request = bare(
            method.clone(),
            &path,
            &[
                ("host", host),
                ("x-edit-token", client.token.as_str()),
                ("sec-fetch-site", "cross-site"),
            ],
        );
        if method == Method::POST {
            let headers = request.headers_mut();
            headers.insert("origin", page.parse().unwrap());
            headers.insert("sec-fetch-site", "same-origin".parse().unwrap());
        }
        client.send(request)
    };

    let started = ask(Method::POST, "/api/account/sign-in".to_owned())
        .await
        .json();
    let url = started["url"].as_str().unwrap();
    assert_eq!(query_of(url, "redirect_uri"), format!("{page}/callback"));
    world.lock().unwrap().challenge = Some(query_of(url, "code_challenge"));
    let state = query_of(url, "state");

    let back = ask(
        Method::GET,
        format!("/callback?code=good-code&state={state}"),
    )
    .await;
    assert_eq!(back.status, StatusCode::SEE_OTHER, "{}", back.text());
    assert_eq!(back.header("location"), Some("/"));
    assert_eq!(client.get("/api/account").await.json()["signed_in"], true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pkce_sign_in_keeps_the_refresh_token_and_sign_out_revokes_it() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);

    let before = client.get("/api/account").await.json();
    assert_eq!(before["signed_in"], false);
    assert_eq!(before["accounts"], base.as_str());
    assert_eq!(before["required"], true);

    let started = client.post("/api/account/sign-in", json!({})).await.json();
    let url = started["url"].as_str().unwrap();
    assert!(url.starts_with(&format!("{base}/app/authorize?")), "{url}");
    assert_eq!(query_of(url, "code_challenge_method"), "S256");
    assert_eq!(query_of(url, "client_id"), "edit");
    assert!(query_of(url, "redirect_uri").starts_with("http://127.0.0.1:"));
    world.lock().unwrap().challenge = Some(query_of(url, "code_challenge"));
    let state = query_of(url, "state");

    // A callback with another state is turned away, and the sign-in still waits for its own.
    let wrong = client.get("/callback?code=good-code&state=not-it").await;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST);
    assert!(
        wrong.text().contains("isn't the one Edit started"),
        "{}",
        wrong.text()
    );

    let started = client.post("/api/account/sign-in", json!({})).await.json();
    let url = started["url"].as_str().unwrap();
    world.lock().unwrap().challenge = Some(query_of(url, "code_challenge"));
    let state_now = query_of(url, "state");
    assert_ne!(state, state_now, "each sign-in has its own state");
    let back = client
        .get(&format!("/callback?code=good-code&state={state_now}"))
        .await;
    assert_eq!(back.status, StatusCode::OK, "{}", back.text());
    assert_eq!(back.header("cache-control"), Some("no-store"));
    assert!(
        back.text().contains("Signed in as sam@example.com."),
        "{}",
        back.text()
    );

    let status = client.get("/api/account").await.json();
    assert_eq!(status["signed_in"], true);
    assert_eq!(status["person"]["email"], "sam@example.com");
    let kept = std::fs::read_to_string(home.path().join("sign-in.json")).unwrap();
    assert!(
        kept.contains("refresh-1-abcdefgh"),
        "the refresh token is kept in the home's file"
    );
    let access = client.app.accounts.access_token().unwrap();
    assert!(!kept.contains(&access), "the access token is never written");

    let out = client.post("/api/account/sign-out", json!({})).await.json();
    assert_eq!(out["signed_in"], false);
    assert_eq!(world.lock().unwrap().revoked, ["refresh-1-abcdefgh"]);
    let kept = std::fs::read_to_string(home.path().join("sign-in.json")).unwrap_or_default();
    assert!(!kept.contains("refresh-1-abcdefgh"), "forgotten here too");
}

/// Edit opens on the last person's work, theirs alone, before the accounts site has renewed their sign-in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_next_start_shows_the_last_person_before_the_accounts_site_answers() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    sign_in_with_code(&client, &world, &["edit.bodycam"], false).await;
    drop(client);

    let client = open(&home, "http://127.0.0.1:1");
    let status = client.get("/api/account").await.json();
    assert_eq!(status["restoring"], true, "{status}");
    assert_eq!(status["signed_in"], true);
    assert_eq!(status["person"]["email"], "sam@example.com");
    assert_eq!(status["perms"], json!(["edit.bodycam"]));
    assert!(client.app.accounts.access_token().is_none());
    let granted = client.app.store.signed.snapshot().granted.unwrap();
    assert!(granted.contains("edit.bodycam") && granted.len() == 1);
    client.post("/api/account/sign-out", json!({})).await;
    drop(client);

    let client = open(&home, &base);
    let status = client.get("/api/account").await.json();
    assert_eq!(status["person"], Value::Null, "gone with the sign-in");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_code_signs_in_and_a_refused_token_is_renewed_once() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    // An older Edit here used Chrome's sign-in for someone of the same name (a Mac's alone carries that over).
    std::fs::create_dir_all(home.path().join("logs")).unwrap();
    std::fs::write(
        home.path().join("logs/edit.log.1"),
        "10:00 INFO [edit] started nightly-155 (macos aarch64)\n10:00 INFO [accounts] signed in as sam\n10:00 INFO [youtube] abc: it came in with Chrome's sign-in\n",
    )
    .unwrap();
    let client = open(&home, &base);
    sign_in_with_code(&client, &world, &["edit.bodycam"], false).await;
    let grants = world.lock().unwrap().grants.clone();
    assert!(
        grants.iter().all(|grant| grant.ends_with("device_code")),
        "{grants:?}"
    );

    // The relay turns the token away: renewed (the refresh token rotated), and the call goes again with the new one.
    let first = client.app.accounts.access_token().unwrap();
    world.lock().unwrap().refuse.insert(first.clone());
    assert!(!client.app.cloud.has("edit/test/nothing.bin").await.unwrap());
    let second = client.app.accounts.access_token().unwrap();
    assert_ne!(first, second);
    {
        let world = world.lock().unwrap();
        assert_eq!(
            world
                .grants
                .iter()
                .filter(|grant| *grant == "refresh_token")
                .count(),
            1
        );
        assert!(
            !world.refresh.contains("refresh-1-abcdefgh"),
            "the used refresh token is spent"
        );
    }
    let kept = std::fs::read_to_string(home.path().join("sign-in.json")).unwrap();
    assert!(kept.contains("refresh-2-abcdefgh"), "{kept}");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !edit_server::youtube_auth::is_on(home.path()),
        "a new sign-in, and its renewals, never take up what the log says"
    );
}

/// Signing out leaves nothing going, and what was left to do waits for the person who left it (accounts/who.rs).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn work_someone_signed_out_of_waits_for_them_and_nobody_else() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    sign_in_with_code(&client, &world, &["use"], false).await;
    // Their choice to use Chrome's YouTube sign-in is theirs too (youtube_auth/choice.rs).
    std::fs::write(
        home.path().join("youtube-sign-in.json"),
        json!({ "on": true, "by": "person-1", "profile": { "dir": "Default", "name": "Sam's", "signedIn": true } })
            .to_string(),
    )
    .unwrap();
    assert!(edit_server::youtube_auth::is_on(home.path()));
    let ended = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let count = Arc::clone(&ended);
    client.app.accounts.when_ended(Arc::new(move || {
        count.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }));
    let left = client
        .app
        .jobs
        .begin("archive", "movie", serde_json::Map::new(), "", None);
    client.post("/api/account/sign-out", json!({})).await;
    assert_eq!(
        ended.load(std::sync::atomic::Ordering::Acquire),
        1,
        "Edit starts over"
    );

    // Signed out, the team's work can't be read here, by anyone at the computer.
    for path in ["/api/projects", "/api/script/scripts", "/api/ideas"] {
        let refused = client.get(path).await;
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "{path}");
    }
    assert_eq!(client.get("/api/account").await.status, StatusCode::OK);
    drop(client);

    // The start after it: theirs, for nobody.
    let client = open(&home, &base);
    edit_server::offboard::mark_left(&client.app);
    assert!(client.app.jobs.take_over(None).is_empty(), "nobody's here");
    assert_eq!(
        client.app.jobs.get(&left).unwrap().rest["leftBy"],
        "person-1"
    );
    // Someone else signs in: still not theirs.
    world.lock().unwrap().sub = "person-2".to_owned();
    sign_in_with_code(&client, &world, &["use"], false).await;
    assert!(client.app.jobs.take_over(None).is_empty(), "not person-2's");
    assert_eq!(
        client.get("/api/youtube/sign-in").await.json(),
        json!({ "on": false, "chrome": true, "profile": null, "allowed": null, "problem": null })
    );
    assert!(edit_server::youtube_auth::cookies(home.path()).is_none());
    client.post("/api/account/sign-out", json!({})).await;
    drop(client);

    // The one who left it: it goes on.
    world.lock().unwrap().sub = String::new();
    let client = open(&home, &base);
    edit_server::offboard::mark_left(&client.app);
    sign_in_with_code(&client, &world, &["use"], false).await;
    let taken = client.app.jobs.take_over(None);
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].key, left);
    assert!(!taken[0].rest.contains_key("leftBy"));
    assert!(
        edit_server::youtube_auth::is_on(home.path()),
        "theirs again"
    );
}

/// Someone removed from the team: the order comes only with their own sign-in's refusal, is kept, carried out before
/// the next start opens anything, and told to the accounts site. An ordinary end of a sign-in clears nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_persons_edit_is_told_once_clears_before_it_opens_and_says_so() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let cached = home.path().join("cache/cloud/pieces/one.bin");
    let own = home.path().join("notes-of-mine.txt");
    let fill = || {
        std::fs::create_dir_all(cached.parent().unwrap()).unwrap();
        std::fs::write(&cached, "a copy").unwrap();
        std::fs::write(&own, "not Edit's").unwrap();
    };

    // Ended for any other reason (signed out everywhere, say): nothing is ordered.
    let client = open(&home, &base);
    sign_in_with_code(&client, &world, &["use"], false).await;
    fill();
    world.lock().unwrap().refresh.clear();
    let used = client.app.accounts.access_token().unwrap();
    client.app.accounts.renew_refused(&used).await;
    let status = client.get("/api/account").await.json();
    assert_eq!(status["signed_in"], false, "{status}");
    drop(client);
    assert!(!home.path().join("leaving.json").exists());
    edit_server::offboard::clear_if_told(home.path());
    assert!(cached.exists(), "a sign-in that ended isn't a removal");

    // Removed.
    let client = open(&home, &base);
    sign_in_with_code(&client, &world, &["use"], false).await;
    world.lock().unwrap().removed = json!({ "id": "r1", "ticket": "t1", "person": "person-1" });
    let used = client.app.accounts.access_token().unwrap();
    client.app.accounts.renew_refused(&used).await;
    assert_eq!(client.get("/api/account").await.json()["signed_in"], false);
    assert!(cached.exists(), "nothing goes while Edit has it open");
    drop(client);
    edit_server::offboard::clear_if_told(home.path());
    assert!(!cached.exists(), "Edit's copy went");
    assert!(own.exists(), "what isn't Edit's stays");

    let client = open(&home, &base);
    edit_server::offboard::attach(&client.app);
    tokio::time::timeout(PATIENCE, async {
        while home.path().join("leaving.json").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        world.lock().unwrap().cleared,
        [json!({ "id": "r1", "ticket": "t1", "state": "cleared", "kept": "0" })]
    );
}

// ── R2 and Convex ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agent_problem_report_uploads_diagnostics_without_a_local_copy() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    sign_in_with_code(&client, &world, &["edit.bodycam"], false).await;
    let id = client.new_project("Reported edit").await;
    let answer = client
        .post(
            &format!("/mcp?project={id}&by=edit"),
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "report_problem",
                    "arguments": {"tool": "place_label", "error": "test failure"}
                }
            }),
        )
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let result = answer.json();
    let said = result["result"]["content"][0]["text"].as_str().unwrap();
    assert!(said.starts_with("reported to the team"), "{said}");
    assert!(!home.path().join("reports-sent").exists());
    let world = world.lock().unwrap();
    let (key, report) = world
        .objects
        .iter()
        .find(|(key, _)| key.starts_with("edit/reports/"))
        .unwrap();
    assert!(said.contains(key), "{said}");
    let report = std::str::from_utf8(report).unwrap();
    assert!(report.contains("Error: test failure"), "{report}");
    assert!(report.contains("Work under way:"), "{report}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r2_presigns_heads_lists_downloads_and_removes() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    let cloud = Arc::clone(&client.app.cloud);
    assert!(!cloud.enabled());
    sign_in_with_code(&client, &world, &[], true).await;
    assert!(cloud.enabled());

    cloud
        .upload_bytes(b"hello cloud".to_vec(), "edit/test/a.txt")
        .await
        .unwrap();
    cloud
        .upload_bytes(vec![7; 3000], "edit/test/b.bin")
        .await
        .unwrap();
    assert_eq!(
        world.lock().unwrap().objects["edit/test/a.txt"],
        b"hello cloud"
    );

    let head = cloud.head("edit/test/a.txt").await.unwrap().unwrap();
    assert_eq!(head.size, 11);
    let listed = cloud.list("edit/test/").await.unwrap();
    let keys: Vec<&str> = listed.iter().map(|one| one.key.as_str()).collect();
    assert_eq!(keys, ["edit/test/a.txt", "edit/test/b.bin"]);
    assert!(cloud.list("other/").await.is_err(), "only Edit's keys");
    assert!(cloud.upload_bytes(vec![1], "../escape").await.is_err());

    let dest = home.path().join("down").join("a.txt");
    cloud
        .download("edit/test/a.txt", &dest, None)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"hello cloud");
    assert!(!edit_server::cloud::partial_path(&dest).exists());

    cloud.remove(&["edit/test/a.txt".to_owned()]).await.unwrap();
    assert!(!cloud.has("edit/test/a.txt").await.unwrap());
    assert!(cloud.has("edit/test/b.bin").await.unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_big_upload_resumes_from_its_journal() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    sign_in_with_code(&client, &world, &[], true).await;
    let cloud = Arc::clone(&client.app.cloud);

    let source = home.path().join("big.mp4");
    let bytes: Vec<u8> = (0..(3 * (1 << 20) + 12_345))
        .map(|i: u32| (i % 251) as u8)
        .collect();
    std::fs::write(&source, &bytes).unwrap();
    world.lock().unwrap().fail_part = Some(2);

    let failed = cloud
        .upload_file(&source, "edit/media/big.mp4", None, None)
        .await;
    assert!(failed.is_err(), "R2 refused part 2");
    let journals: Vec<_> = std::fs::read_dir(home.path().join("uploads"))
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert_eq!(journals.len(), 1, "the journal is kept for the next try");
    let journal: Value =
        serde_json::from_slice(&std::fs::read(journals[0].path()).unwrap()).unwrap();
    assert_eq!(journal["key"], "edit/media/big.mp4");
    assert_eq!(journal["uploadId"], "upload-1");
    assert!(journal["mtimeMs"].is_number());
    assert!(journal["parts"].get("2").is_none());
    assert_eq!(cloud.upload_journals().len(), 1);

    cloud
        .upload_file(&source, "edit/media/big.mp4", None, None)
        .await
        .unwrap();
    let world = world.lock().unwrap();
    assert_eq!(
        world.creates, 1,
        "the upload was picked up, not begun again"
    );
    assert_eq!(
        world.part_puts[&1], 1,
        "a part that was up isn't sent again"
    );
    assert_eq!(world.part_puts[&2], 2);
    assert_eq!(world.objects["edit/media/big.mp4"], bytes);
    assert!(std::fs::read_dir(home.path().join("uploads"))
        .unwrap()
        .next()
        .is_none());
}

// ── Channels, groups and the kinds rule ──

fn channel(key: &str, title: &str) -> Value {
    json!({
        "key": key,
        "title": title,
        "youtubeId": "UC123",
        "archived": false,
        "narration": { "kind": "voice", "voice": "v1" },
        "group": null,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn channels_list_and_change_and_projects_are_made_on_them() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);

    // Signed out: no channels, and nothing asked.
    let none = client.get("/api/channels").await.json();
    assert_eq!(
        none,
        json!({ "channels": [], "groups": [], "teacher": false })
    );

    {
        let mut world = world.lock().unwrap();
        world.answers.insert(
            "channels:listChannels".to_owned(),
            json!([channel("case-files", "Case Files"), { "key": "old", "title": "Old", "archived": true }]),
        );
        world
            .answers
            .insert("groups:listGroups".to_owned(), json!([]));
        world.answers.insert(
            "channels:getChannel".to_owned(),
            channel("case-files", "Case Files"),
        );
        world
            .answers
            .insert("edit:listLibrary".to_owned(), json!([]));
        world.answers.insert(
            "channels:setChannel".to_owned(),
            channel("case-files", "Case Files"),
        );
    }
    sign_in_with_code(
        &client,
        &world,
        &["channel.case-files", "agent.teach"],
        false,
    )
    .await;

    let listed = client.get("/api/channels").await.json();
    assert_eq!(listed["teacher"], true);
    let keys: Vec<&str> = listed["channels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|one| one["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["case-files"], "what's put away isn't listed");

    let page = client.get("/api/channels/case-files").await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.text());
    assert_eq!(page.json()["addons"], json!({"edit": [], "script": []}));

    let videos = client
        .get("/api/channels/case-files/videos?order=recent")
        .await;
    assert_eq!(videos.status, StatusCode::OK, "{}", videos.text());
    assert_eq!(videos.json()["videos"][0]["id"], "v1");
    assert!(world
        .lock()
        .unwrap()
        .relay_gets
        .iter()
        .any(|asked| asked.contains("order=recent")));

    // A change is checked before it's sent.
    let bad_style = client
        .put("/api/channels/case-files", json!({ "style": "opera" }))
        .await;
    assert_eq!(bad_style.status, StatusCode::BAD_REQUEST);
    assert!(
        bad_style.text().contains("style is one of"),
        "{}",
        bad_style.text()
    );
    let bad_lane = client
        .put(
            "/api/channels/case-files",
            json!({ "lanes": { "edit": 3 } }),
        )
        .await;
    assert_eq!(bad_lane.status, StatusCode::BAD_REQUEST);
    let changed = client
        .put(
            "/api/channels/case-files",
            json!({ "lanes": { "edit": "Cut tight." }, "compilation": true }),
        )
        .await;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.text());
    let sent = world
        .lock()
        .unwrap()
        .convex
        .iter()
        .find(|(_, path, _)| path == "channels:setChannel")
        .map(|(kind, _, args)| (kind.clone(), args.clone()))
        .unwrap();
    assert_eq!(sent.0, "mutation");
    assert_eq!(
        sent.1,
        json!({ "key": "case-files", "lanes": { "edit": "Cut tight." }, "compilation": true })
    );

    // A project on a channel given: made with the channel's style, on it.
    let made = client
        .post(
            "/api/projects",
            json!({ "name": "Case one", "channel": "case-files" }),
        )
        .await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.text());
    let project = made.json()["project"].clone();
    assert_eq!(project["channel"], "case-files");
    assert_eq!(project["style"], "bodycam");

    // A Short isn't made on a channel that makes long form.
    let short = client
        .post(
            "/api/projects",
            json!({ "name": "Short", "channel": "case-files", "form": "short" }),
        )
        .await;
    assert_eq!(short.status, StatusCode::BAD_REQUEST);

    // No edit.* given: a project with no channel can't be made, and nothing is left behind.
    let before = client.get("/api/projects").await.json();
    let refused = client
        .post("/api/projects", json!({ "name": "Loose" }))
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.text());
    assert!(refused.text().contains("accounts.spheceo.com"));
    assert_eq!(client.get("/api/projects").await.json(), before);

    // A channel not given: refused once a fresh token still doesn't carry it.
    world
        .lock()
        .unwrap()
        .answers
        .insert("channels:getChannel".to_owned(), channel("other", "Other"));
    let not_given = client
        .post(
            "/api/projects",
            json!({ "name": "Theirs", "channel": "other" }),
        )
        .await;
    assert_eq!(
        not_given.status,
        StatusCode::FORBIDDEN,
        "{}",
        not_given.text()
    );
    // Never named: a channel not given is outside what they may see.
    assert!(
        not_given
            .text()
            .contains("That channel isn't given to your account yet"),
        "{}",
        not_given.text()
    );
    assert!(!not_given.text().contains("Other"), "{}", not_given.text());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn teachers_only_change_channels_and_groups() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);
    {
        let mut world = world.lock().unwrap();
        world.answers.insert(
            "channels:listChannels".to_owned(),
            json!([channel("case-files", "Case Files")]),
        );
        world.answers.insert(
            "groups:listGroups".to_owned(),
            json!([{ "key": "g1", "channels": ["case-files"], "lanes": {} }]),
        );
        world.answers.insert(
            "channels:saveChannel".to_owned(),
            channel("new-one", "New One"),
        );
        world.answers.insert(
            "channels:getChannel".to_owned(),
            channel("case-files", "Case Files"),
        );
        world
            .answers
            .insert("edit:listLibrary".to_owned(), json!([]));
    }
    sign_in_with_code(&client, &world, &["channel.case-files"], false).await;
    // New edit on the channel with a script: the channel is all it takes, no kind of edit given (Dec 17).
    let made = client
        .post(
            "/api/projects",
            json!({ "name": "Forest", "channel": "case-files", "person": true }),
        )
        .await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.text());
    let id = made.json()["project"]["id"].as_str().unwrap().to_owned();
    let script = client
        .post(
            &format!("/api/projects/{id}/script"),
            json!({ "url": "https://docs.google.com/document/d/1abc/edit" }),
        )
        .await;
    assert_ne!(script.status, StatusCode::FORBIDDEN, "{}", script.text());
    assert!(!script.text().contains("can't make"), "{}", script.text());
    let listed = client.get("/api/channels").await.json();
    assert_eq!(listed["teacher"], false);
    assert_eq!(listed["groups"][0]["key"], "g1");

    let add = client
        .post("/api/channels", json!({ "url": "https://youtube.com/@x" }))
        .await;
    assert_eq!(add.status, StatusCode::FORBIDDEN);
    // Access is checked before deserializing even a malformed request.
    assert_eq!(
        client.post("/api/channels", json!([])).await.status,
        StatusCode::FORBIDDEN
    );
    let group = client.put("/api/groups/g1", json!({ "lanes": {} })).await;
    assert_eq!(group.status, StatusCode::FORBIDDEN);
    let read = client.get("/api/groups/g1").await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.text());
    assert_eq!(read.json()["group"]["channels"], json!(["case-files"]));
    assert_eq!(
        client.get("/api/groups/nope").await.status,
        StatusCode::NOT_FOUND
    );

    // A teacher adds one from its link: resolved by the relay, saved in the cloud.
    let home2 = Home::new();
    let teacher = open(&home2, &base);
    sign_in_with_code(&teacher, &world, &["agent.teach"], false).await;
    assert_eq!(
        teacher.post("/api/channels", json!([])).await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let empty = teacher.post("/api/channels", json!({ "url": "  " })).await;
    assert_eq!(empty.status, StatusCode::BAD_REQUEST);
    assert!(empty.text().contains("url: a link to the channel."));
    let added = teacher
        .post(
            "/api/channels",
            json!({ "url": "https://youtube.com/@casefiles" }),
        )
        .await;
    assert_eq!(added.status, StatusCode::OK, "{}", added.text());
    assert_eq!(added.json()["channel"]["key"], "new-one");
    let saved = world
        .lock()
        .unwrap()
        .convex
        .iter()
        .find(|(_, path, _)| path == "channels:saveChannel")
        .map(|(_, _, args)| args.clone())
        .unwrap();
    assert_eq!(saved["youtube"]["youtubeId"], "UC123");
}

// ── Seen, Done, avatars, YouTube ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn seen_and_done_go_through_the_cloud() {
    let _turn = SERIAL.lock().await;
    let (base, world) = mock().await;
    let home = Home::new();
    let client = open(&home, &base);

    assert_eq!(
        client.get("/api/seen").await.json(),
        json!({ "on": false, "seen": {} })
    );
    let signed_out = client
        .post("/api/later", json!({ "key": "edit:p1", "done": true }))
        .await;
    assert_eq!(signed_out.status, StatusCode::CONFLICT);

    {
        let mut world = world.lock().unwrap();
        world.answers.insert(
            "edit:listSeen".to_owned(),
            json!([{ "key": "edit:p1", "at": 5 }, { "key": "bogus", "at": 1 }]),
        );
        world.answers.insert(
            "edit:listLater".to_owned(),
            json!([{ "key": "card:c1", "done": true, "at": 9, "by": { "sub": "s", "name": "Sam" } }, { "key": "edit:x", "done": false, "at": 1 }]),
        );
    }
    sign_in_with_code(&client, &world, &[], true).await;
    assert_eq!(
        client.get("/api/seen").await.json(),
        json!({ "on": true, "seen": { "edit:p1": 5 } })
    );
    let bad = client.post("/api/seen", json!({ "key": "card:c1" })).await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        client
            .post("/api/seen", json!({ "key": "idea:i-1", "at": 7 }))
            .await
            .json(),
        json!({ "ok": true })
    );

    let local = client.app.store.home().join("opened.json");
    assert!(!local.exists(), "read receipts are separate from activity");
    for (key, event, at) in [
        ("edit:p1", "open", 99),
        ("edit:p1", "work", 103),
        ("edit:p1", "open", 97),
        ("script:abc", "open", 201),
    ] {
        let result = client
            .post(
                "/api/activity",
                json!({ "key": key, "event": event, "at": at }),
            )
            .await;
        assert_eq!(result.json(), json!({ "ok": true }));
    }
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&std::fs::read(&local).unwrap()).unwrap(),
        json!({ "p1": 103 })
    );
    for args in [
        json!({ "key": "edit:p1", "event": "heartbeat", "at": 105 }),
        json!({ "key": "idea:i1", "event": "open", "at": 104 }),
        json!({ "key": "edit:p1", "event": "work", "at": 0 }),
    ] {
        assert_eq!(
            client.post("/api/activity", args).await.status,
            StatusCode::BAD_REQUEST
        );
    }

    // A visit before the project's first cloud save isn't settled: the browser keeps it and tries again.
    for (answer, ok) in [
        (json!({ "recorded": false, "missing": true }), false),
        (json!({ "recorded": false }), true),
    ] {
        world
            .lock()
            .unwrap()
            .answers
            .insert("edit:markActivity".to_owned(), answer);
        let visit = json!({ "key": "edit:p1", "event": "open", "at": 99 });
        let result = client.post("/api/activity", visit).await;
        assert_eq!(result.json(), json!({ "ok": ok }));
    }

    let later = client.get("/api/later").await.json();
    assert_eq!(
        later,
        json!({ "entries": [{ "key": "card:c1", "until": null, "done": true, "at": 9, "by": { "sub": "s", "name": "Sam", "picture": null } }] })
    );
    let neither = client.post("/api/later", json!({ "key": "edit:p1" })).await;
    assert_eq!(neither.status, StatusCode::BAD_REQUEST);
    assert!(neither.text().contains("say done: true, or back: true."));
    assert_eq!(
        client
            .post("/api/later", json!({ "key": "edit:p1", "done": true }))
            .await
            .json(),
        json!({ "key": "edit:p1", "done": true })
    );
    assert_eq!(
        client
            .post("/api/later", json!({ "key": "edit:p1", "back": true }))
            .await
            .json(),
        json!({ "key": "edit:p1", "back": true })
    );
    let paths: Vec<String> = world
        .lock()
        .unwrap()
        .convex
        .iter()
        .map(|(_, path, _)| path.clone())
        .collect();
    assert!(paths.contains(&"edit:markSeen".to_owned()));
    assert_eq!(
        paths
            .iter()
            .filter(|path| *path == "edit:markActivity")
            .count(),
        6
    );
    assert!(paths.contains(&"edit:setLater".to_owned()));
    assert!(paths.contains(&"edit:clearLater".to_owned()));

    world.lock().unwrap().answers.insert(
        "edit:setLater".to_owned(),
        json!({ "__error": "Server Error" }),
    );
    let failed = client
        .post("/api/later", json!({ "key": "edit:p2", "done": true }))
        .await;
    assert_eq!(failed.status, StatusCode::BAD_GATEWAY);
    assert!(failed.text().contains("Done didn't take it"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn avatars_only_come_from_google() {
    let _turn = SERIAL.lock().await;
    let home = Home::new();
    let client = Client::open(&home);
    let answer = client
        .get("/api/avatar?url=https%3A%2F%2Fevil.example%2Fa.png")
        .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    assert!(answer.bytes.is_empty());
    assert_eq!(
        client.get("/api/avatar").await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_youtube_sign_in_is_off_until_turned_on_and_gives_only_youtubes_cookies() {
    let _turn = SERIAL.lock().await;
    let home = Home::new();
    let client = Client::open(&home);
    let home = client.app.store.home().to_path_buf();
    let chrome = tempfile::tempdir().unwrap();
    std::fs::write(
        chrome.path().join("Local State"),
        json!({ "profile": { "info_cache": { "Default": { "name": "Me" }, "Profile 2": { "name": "Work" } }, "last_used": "Profile 2" } })
            .to_string(),
    )
    .unwrap();
    let cookies = |dir: &str, rows: &[(&str, &str)]| {
        let folder = chrome.path().join(dir).join("Network");
        std::fs::create_dir_all(&folder).unwrap();
        let db = rusqlite::Connection::open(folder.join("Cookies")).unwrap();
        db.execute(
            "CREATE TABLE IF NOT EXISTS cookies (host_key TEXT, name TEXT, value TEXT)",
            [],
        )
        .unwrap();
        for (host, name) in rows {
            db.execute(
                "INSERT INTO cookies (host_key, name, value) VALUES (?1, ?2, 'secret')",
                [host, name],
            )
            .unwrap();
        }
    };
    // yt-dlp's stand-in: keeps the cookies it was given and says the sign-in was read, unless told not to.
    let given = home.join("given.sqlite");
    let binary = home.join("bin/yt-dlp");
    std::fs::create_dir_all(home.join("bin")).unwrap();
    common::program::test_program(
        &binary,
        &format!(
            r#"#!/bin/sh
while [ $# -gt 0 ]; do
  case "$1" in
    --cookies-from-browser) folder="${{2#*:}}"; shift ;;
    --cookies) jar="$2"; shift ;;
  esac
  shift
done
cp "$folder/Cookies" "{given}"
[ -e "{home}/refuse" ] && {{ echo "ERROR: cannot decrypt v10 cookies" >&2; exit 1; }}
printf '.youtube.com\tTRUE\t/\tTRUE\t0\tLOGIN_INFO\tabc\n' > "$jar"
"#,
            given = given.display(),
            home = home.display()
        ),
    );
    edit_server::youtube_auth::use_chrome_root(Some(chrome.path().to_path_buf()));

    // Off: nothing of Chrome's is told, and nothing is given to yt-dlp.
    cookies("Default", &[(".youtube.com", "LOGIN_INFO")]);
    cookies("Profile 2", &[(".youtube.com", "PREF")]);
    let off = client.get("/api/youtube/sign-in").await.json();
    assert_eq!(
        off,
        json!({ "on": false, "chrome": true, "profile": null, "allowed": null, "problem": null })
    );
    assert!(edit_server::youtube_auth::cookies(&home).is_none());

    // A first try that can't read it leaves it off, saying why.
    std::fs::write(home.join("refuse"), "").unwrap();
    let turn_on = || client.post("/api/youtube/sign-in/check", json!({}));
    let refused = turn_on().await.json();
    assert_eq!(refused["on"], false);
    assert_eq!(refused["profile"], Value::Null);
    assert!(refused["problem"].as_str().unwrap().contains("didn't let"));
    assert!(edit_server::youtube_auth::cookies(&home).is_none());
    std::fs::remove_file(home.join("refuse")).unwrap();

    // Turned on: the signed-in profile, and only YouTube's cookies of it.
    cookies(
        "Default",
        &[
            ("www.youtube.com", "SAPISID"),
            (".google.com", "SAPISID"),
            ("bank.example", "session"),
            (".notyoutube.com", "id"),
        ],
    );
    let on = turn_on().await.json();
    assert_eq!(on["on"], true);
    assert_eq!(on["allowed"], true);
    assert_eq!(
        on["profile"],
        json!({ "dir": "Default", "name": "Me", "signedIn": true })
    );
    assert!(
        !on.to_string().contains("secret"),
        "cookie values are never read"
    );
    let hosts: Vec<String> = rusqlite::Connection::open(&given)
        .unwrap()
        .prepare("SELECT host_key FROM cookies ORDER BY host_key")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(hosts, [".youtube.com", "www.youtube.com"]);
    let bytes = std::fs::read(&given).unwrap();
    assert!(!bytes.windows(12).any(|part| part == b"bank.example"));

    // The chosen profile stays the one read, and its copy goes when yt-dlp is done with it.
    cookies("Profile 2", &[(".youtube.com", "LOGIN_INFO")]);
    let shown = client.get("/api/youtube/sign-in").await.json();
    assert_eq!(shown["profile"]["dir"], "Default");
    let used = edit_server::youtube_auth::cookies(&home).unwrap();
    let folder = std::path::PathBuf::from(used.args[1].split_once(':').unwrap().1);
    assert!(folder.join("Cookies").is_file());
    drop(used);
    assert!(!folder.exists());

    let off = client.post("/api/youtube/sign-in/off", json!({})).await;
    assert_eq!(off.json()["on"], false);
    assert!(edit_server::youtube_auth::cookies(&home).is_none());
    edit_server::youtube_auth::use_chrome_root(None);
    for line in edit_server::diag::lines(500) {
        for private in [chrome.path().to_str().unwrap(), "Profile 2", "“Me”"] {
            assert!(!line.message.contains(private), "{}", line.message);
        }
    }
    assert_eq!(
        client.get("/api/youtube/waiting").await.json(),
        json!({ "waiting": null })
    );
}
