//! Personal computers, from the relay's /v1/devices (never the team directory). GET /api/devices includes this
//! computer even while its tunnel starts. DELETE /api/devices/{machine} takes one off the list.
//! /api/devices/{machine}/api/… runs an ordinary Edit request on that computer, including the live socket and
//! streamed files. Only the loopback router mounts these routes. The browser and CLI supply an id, never a hostname
//! or a credential. There is no fallback to another computer.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{any, delete, get};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, Mutex};
use tokio_tungstenite::tungstenite::Message as Remote;

use crate::accounts::SessionChange;
use crate::effects::{self, serve};
use crate::http::error::{bad, not_found, ApiError, ApiResult};
use crate::App;

pub(crate) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/devices", get(list))
        .route("/api/devices/{machine}", delete(forget))
        .route("/api/devices/{machine}/api/ws", get(socket))
        .route("/api/devices/{machine}/{*rest}", any(proxy))
        .route("/api/device-effects/{ticket}/{*rest}", get(preview))
}

#[derive(Clone, Deserialize, Serialize)]
struct Device {
    machine: String,
    name: String,
    online: Option<bool>,
    persistent: bool,
    kind: Option<String>,
    model: Option<String>,
    build: Option<String>,
    #[serde(
        rename = "hostname",
        deserialize_with = "tunnel_origin",
        skip_serializing
    )]
    origin: String,
    #[serde(skip_serializing)]
    sub: Option<String>,
}

// The relay returns a bare hostname. Only an exact match for the user's HTTPS
// tunnel can enter the directory, including when an admin is signed in.
fn tunnel_origin<'de, D: serde::Deserializer<'de>>(source: D) -> Result<String, D::Error> {
    String::deserialize(source).map(|host| format!("https://{host}"))
}

struct Listing {
    sub: String,
    relay: String,
    at: Instant,
    devices: Vec<Device>,
}

#[derive(Default)]
pub(crate) struct Directory {
    listing: Mutex<Option<Listing>>,
    http: OnceLock<Result<reqwest::Client, reqwest::Error>>,
    previews: parking_lot::Mutex<Previews>,
}

// A sandboxed scene has a null origin. Its scripts, fonts and map tiles arrive without the
// local API cookie. Only the authenticated frame navigation may grant one folder for this login.
pub(crate) const PREVIEWS: &str = "/api/device-effects/";

#[derive(Clone, PartialEq)]
struct Folder {
    owner: String,
    machine: String,
    root: String,
}

#[derive(Default)]
struct Previews {
    changes: Option<broadcast::Receiver<SessionChange>>,
    folders: HashMap<String, Folder>,
}

impl Previews {
    fn current(&mut self, app: &App) -> &mut HashMap<String, Folder> {
        let changes = self.changes.get_or_insert_with(|| app.accounts.subscribe());
        loop {
            match changes.try_recv() {
                Ok(SessionChange::Renewed) => {}
                Ok(_) | Err(broadcast::error::TryRecvError::Lagged(_)) => self.folders.clear(),
                Err(_) => return &mut self.folders,
            }
        }
    }
}

fn effect_root(path: &str) -> Option<&str> {
    let root = path.strip_suffix(effects::ENTRY)?;
    let mut parts = root
        .strip_prefix("/api/effects/")?
        .strip_suffix('/')?
        .split('/');
    let key = parts.next()?;
    (key.len() == 32
        && key.bytes().all(|b| b.is_ascii_hexdigit())
        && crate::store::valid_id(parts.next()?)
        && effects::valid_name(parts.next()?)
        && parts.next().is_none())
    .then_some(root)
}

fn scene(app: &App, folder: Folder, query: Option<&str>) -> ApiResult<Response> {
    let mut previews = app.devices.previews.lock();
    let folders = previews.current(app);
    let ticket = if let Some((ticket, _)) = folders.iter().find(|(_, f)| **f == folder) {
        ticket.clone()
    } else {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|_| unavailable("Couldn’t open this effect."))?;
        let ticket = crate::tunnel::hex(&bytes);
        folders.insert(ticket.clone(), folder);
        ticket
    };
    let query = query.map(|q| format!("?{q}")).unwrap_or_default();
    let location = format!("{PREVIEWS}{ticket}/{}{query}", effects::ENTRY);
    Ok((
        [
            (header::CACHE_CONTROL, "private, no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        Redirect::temporary(&location),
    )
        .into_response())
}

fn preview_path(path: &str) -> Option<(&str, &str)> {
    let (ticket, rest) = path.strip_prefix(PREVIEWS)?.split_once('/')?;
    if ticket.len() != 32
        || !ticket.bytes().all(|b| b.is_ascii_hexdigit())
        || rest.split('/').count() > 8
        || rest.split('/').any(|part| {
            let part = part.to_ascii_lowercase().replace("%2e", ".");
            matches!(part.as_str(), "" | "." | "..")
                || part.contains('\\')
                || part.contains("%2f")
                || part.contains("%5c")
                || part.contains("%00")
        })
    {
        return None;
    }
    Some((ticket, rest))
}

async fn preview(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let missing = || not_found("No such effect file.");
    if request.method() != Method::GET || request.headers().contains_key(header::UPGRADE) {
        return Err(missing());
    }
    let (ticket, rest) = preview_path(request.uri().path()).ok_or_else(missing)?;
    let lookup = || {
        app.devices
            .previews
            .lock()
            .current(&app)
            .get(ticket)
            .cloned()
    };
    let folder = lookup().ok_or_else(missing)?;
    let (base, token, owner) = destination(&app, &folder.machine).await?;
    if owner != folder.owner || lookup().as_ref() != Some(&folder) {
        return Err(missing());
    }
    let path = format!("{}{rest}", folder.root);
    let public = format!("{PREVIEWS}{ticket}/");
    forward(
        app.devices.client()?,
        &base,
        &token,
        &folder.machine,
        &path,
        request,
        Some(&public),
    )
    .await
}

fn unavailable(why: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_GATEWAY, why)
}

fn sign_in() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "Sign in to Edit to see your computers.",
    )
}

fn valid_id(id: &str) -> bool {
    (8..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

// Match the relay's devices.ts labelOf. Even an admin can select only a tunnel in their own account and environment.
fn belongs_to(device: &Device, sub: &str, relay: &str) -> bool {
    if !valid_id(&device.machine) || device.sub.as_deref().is_some_and(|owner| owner != sub) {
        return false;
    }
    let prefix = if relay == crate::relay::DEFAULT_RELAY {
        "edit"
    } else {
        "edit-dev"
    };
    let hash = Sha256::digest(format!("{prefix}:{sub}:{}", device.machine));
    let label = crate::tunnel::hex(&hash);
    device.origin == format!("https://{prefix}-{:.16}.spheceo.com", label)
}

impl Directory {
    /// One look per burst of media reads. The relay refreshes tunnel status every ten seconds.
    async fn devices(&self, app: &App, sub: &str) -> ApiResult<Vec<Device>> {
        let relay = app.relay.url();
        let mut kept = self.listing.lock().await;
        if let Some(last) = kept.as_ref() {
            if last.sub == sub && last.relay == relay && last.at.elapsed() < Duration::from_secs(10)
            {
                return Ok(last.devices.clone());
            }
        }
        #[derive(Deserialize)]
        struct PersonalDevices {
            devices: Vec<Device>,
        }
        let answer = app
            .relay
            .json(
                Method::GET,
                "/v1/devices",
                None,
                "listing your computers",
                Duration::from_secs(15),
            )
            .await
            .map_err(|why| unavailable(why.message()))?;
        let PersonalDevices { mut devices } = serde_json::from_value(answer)
            .map_err(|_| unavailable("Edit's relay didn't return a list of computers."))?;
        devices.retain(|device| belongs_to(device, sub, &relay));
        *kept = Some(Listing {
            sub: sub.to_owned(),
            relay,
            at: Instant::now(),
            devices: devices.clone(),
        });
        Ok(devices)
    }

    fn client(&self) -> ApiResult<&reqwest::Client> {
        self.http
            .get_or_init(|| {
                reqwest::Client::builder()
                    .connect_timeout(Duration::from_secs(12))
                    .read_timeout(Duration::from_secs(125))
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
            })
            .as_ref()
            .map_err(|_| unavailable("Couldn’t connect to your computer."))
    }
}

async fn list(State(app): State<Arc<App>>) -> ApiResult<Response> {
    if app.accounts.person().is_none() && app.accounts.has_session() {
        app.accounts.token_when_ready().await.ok_or_else(sign_in)?;
    }
    let person = app.accounts.person().ok_or_else(sign_in)?;
    let mut devices = app.devices.devices(&app, &person.sub).await?;
    if app.accounts.person().as_ref() != Some(&person) {
        return Err(sign_in());
    }
    let home = app.store.home().to_owned();
    let (local, persistent) = super::blocking(move || {
        (
            crate::accounts::machine_id(),
            crate::platform::host_on(&home),
        )
    })
    .await?;
    let (kind, model) = crate::tunnel::hardware().await;
    devices.retain(|d| d.machine != local);
    devices.insert(
        0,
        Device {
            machine: local.clone(),
            name: app.machine.clone(),
            online: Some(true),
            persistent,
            kind: kind.map(str::to_owned),
            model,
            build: Some(crate::config::current_build().to_owned()),
            origin: String::new(),
            sub: None,
        },
    );
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"local":local, "devices":devices})),
    )
        .into_response())
}

/// Takes a computer off this person's list. The relay deletes its tunnel and nothing on the computer itself; Edit
/// opened there while signed in asks for a new one, so it comes back by being used.
async fn forget(
    State(app): State<Arc<App>>,
    Path(machine): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    if !valid_id(&machine) {
        return Err(bad("Invalid computer id."));
    }
    let person = app.accounts.person().ok_or_else(sign_in)?;
    let devices = app.devices.devices(&app, &person.sub).await?;
    if !devices.iter().any(|device| device.machine == machine) {
        return Err(not_found("This computer isn't signed in to your account."));
    }
    if super::blocking(crate::accounts::machine_id).await? == machine {
        return Err(bad("This is the computer you're using."));
    }
    let answer = app
        .relay
        .json(
            Method::DELETE,
            &format!("/v1/devices/{machine}"),
            None,
            "removing a computer",
            Duration::from_secs(20),
        )
        .await;
    *app.devices.listing.lock().await = None;
    answer.map_err(|why| unavailable(why.message()))?;
    Ok(Json(json!({"ok": true})))
}

async fn destination(app: &App, machine: &str) -> ApiResult<(String, String, String)> {
    if !valid_id(machine) {
        return Err(bad("Invalid computer id."));
    }
    if app.accounts.person().is_none() && app.accounts.has_session() {
        app.accounts.token_when_ready().await.ok_or_else(sign_in)?;
    }
    let person = app.accounts.person().ok_or_else(sign_in)?;
    let devices = app.devices.devices(app, &person.sub).await?;
    let device = devices
        .into_iter()
        .find(|d| d.machine == machine)
        .ok_or_else(|| not_found("This computer isn't signed in to your account."))?;
    if device.online == Some(false) {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("{} is offline. Open Edit on it and try again.", device.name),
        ));
    }
    let token = app.accounts.token_when_ready().await.ok_or_else(sign_in)?;
    if app.accounts.person().as_ref() != Some(&person) {
        return Err(sign_in());
    }
    Ok((device.origin, token, person.sub))
}

/// The raw path preserves escapes in media names. Never follow a redirect with a user's request.
fn routed_path(path: &str, machine: &str) -> ApiResult<String> {
    let rest = path
        .strip_prefix(&format!("/api/devices/{machine}/"))
        .unwrap_or_default();
    if !(rest.starts_with("api/") || rest.starts_with("fonts/") || rest.starts_with("v1/3dtiles/"))
        || rest.contains('\\')
        || rest.split('/').any(|part| {
            let part = part.to_ascii_lowercase().replace("%2e", ".");
            part == "." || part == ".."
        })
        || [
            "api/account",
            "api/devices",
            "api/device-effects",
            "api/window",
            "api/host/mode",
            "api/host/stop",
            "api/host/open",
            "api/show-in",
        ]
        .iter()
        .any(|prefix| {
            rest == *prefix
                || rest
                    .strip_prefix(prefix)
                    .is_some_and(|tail| tail.starts_with('/'))
        })
    {
        return Err(not_found("No such computer request."));
    }
    Ok(format!("/{rest}"))
}

async fn proxy(
    State(app): State<Arc<App>>,
    Path((machine, _)): Path<(String, String)>,
    request: Request,
) -> ApiResult<Response> {
    let path = routed_path(request.uri().path(), &machine)?;
    let (base, token, owner) = destination(&app, &machine).await?;
    if request.method() == Method::GET {
        if let Some(root) = effect_root(&path) {
            return scene(
                &app,
                Folder {
                    owner,
                    machine,
                    root: root.to_owned(),
                },
                request.uri().query(),
            );
        }
    }
    forward(
        app.devices.client()?,
        &base,
        &token,
        &machine,
        &path,
        request,
        None,
    )
    .await
}

/// Where a computer's own answers send the browser instead of streaming the bytes themselves: a signed R2 link for an
/// export only the cloud has (exports.rs) and YouTube's thumbnails (ideas.rs). apps/web/worker/index.ts has the same list.
fn elsewhere(answer: &reqwest::Response) -> Option<HeaderValue> {
    if answer.status() != StatusCode::FOUND {
        return None;
    }
    let location = answer.headers().get(header::LOCATION)?;
    let url = reqwest::Url::parse(location.to_str().ok()?).ok()?;
    let host = url.host_str()?;
    let known = host == "i.ytimg.com" || host.ends_with(".r2.cloudflarestorage.com");
    (url.scheme() == "https" && url.port().is_none() && url.username().is_empty() && known)
        .then(|| location.clone())
}

async fn forward(
    http: &reqwest::Client,
    base: &str,
    token: &str,
    machine: &str,
    path: &str,
    request: Request,
    preview: Option<&str>,
) -> ApiResult<Response> {
    let (parts, body) = request.into_parts();
    let query = parts
        .uri
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let mut ask = http
        .request(parts.method.clone(), format!("{base}{path}{query}"))
        .bearer_auth(token)
        .header("x-edit-device", machine)
        .header("x-edit-from-afar", "1");
    for name in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::RANGE,
        header::IF_RANGE,
        header::IF_NONE_MATCH,
        header::IF_MODIFIED_SINCE,
        header::ACCEPT,
    ] {
        if let Some(value) = parts.headers.get(&name) {
            ask = ask.header(name, value);
        }
    }
    if !matches!(parts.method, Method::GET | Method::HEAD) {
        ask = ask.body(reqwest::Body::wrap_stream(body.into_data_stream()));
    }
    let answer = ask
        .send()
        .await
        .map_err(|_| unavailable("Can't reach this computer. Check that Edit is running there."))?;
    let status = answer.status();
    if preview.is_none() && matches!(parts.method, Method::GET | Method::HEAD) {
        if let Some(location) = elsewhere(&answer) {
            // Followed by whoever asked, so neither their credentials nor the computer's token goes there.
            return Ok((
                StatusCode::FOUND,
                [
                    (header::LOCATION, location),
                    (
                        header::CACHE_CONTROL,
                        HeaderValue::from_static("private, no-store"),
                    ),
                    (
                        header::REFERRER_POLICY,
                        HeaderValue::from_static("no-referrer"),
                    ),
                ],
            )
                .into_response());
        }
    }
    if status.is_redirection() && status != StatusCode::NOT_MODIFIED {
        return Err(unavailable("The computer sent an unexpected redirect."));
    }
    if status.as_u16() >= 520
        || (status.is_server_error()
            && answer
                .headers()
                .get(header::CONTENT_TYPE)
                .is_some_and(|v| v.as_bytes().starts_with(b"text/html")))
    {
        return Err(unavailable(
            "The tunnel isn't answering. Check that Edit is running on this computer.",
        ));
    }
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    for name in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::CONTENT_DISPOSITION,
        header::CONTENT_ENCODING,
        header::ACCEPT_RANGES,
        header::CONTENT_RANGE,
        header::ETAG,
        header::LAST_MODIFIED,
        header::CONTENT_SECURITY_POLICY,
        header::RETRY_AFTER,
    ] {
        if let Some(value) = answer.headers().get(&name) {
            response.headers_mut().insert(name, value.clone());
        }
    }
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    if let Some(public) = preview {
        let headers = response.headers_mut();
        if !headers
            .get(header::CONTENT_SECURITY_POLICY)
            .is_some_and(|value| value.as_bytes().starts_with(b"sandbox allow-scripts;"))
        {
            return Err(not_found("No such effect file."));
        }
        let host = parts
            .headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .ok_or_else(|| bad("Missing host."))?;
        let policy = serve::policy(&serve::own_source(host, public));
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_str(&policy).map_err(|_| bad("Invalid effect address."))?,
        );
        headers.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        );
        // The effect server allows null-origin fetches of assets, never of the HTML itself.
        if answer
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_some_and(|v| v == "null")
        {
            headers.insert(
                header::ACCESS_CONTROL_ALLOW_ORIGIN,
                HeaderValue::from_static("null"),
            );
        }
    }
    *response.body_mut() = Body::from_stream(answer.bytes_stream());
    Ok(response)
}

/// Only the page's JSON text goes both ways. A lost connection ends this socket and the page reconnects to the same id.
async fn socket(
    State(app): State<Arc<App>>,
    Path(machine): Path<String>,
    Query(query): Query<std::collections::HashMap<String, String>>,
    headers: axum::http::HeaderMap,
    upgrade: WebSocketUpgrade,
) -> ApiResult<Response> {
    let mut changes = app.accounts.subscribe();
    let (base, token, _) = destination(&app, &machine).await?;
    let mut remote = tokio::time::timeout(
        Duration::from_secs(20),
        crate::machines_line::open_socket(
            format!("{base}/api/ws?patches=1"),
            token,
            Some(&machine),
        ),
    )
    .await
    .map_err(|_| unavailable("Timed out opening the computer's live connection."))?
    .map_err(|_| unavailable("Can't open the computer's live connection."))?;
    // Linux's app window remains attached to the client, even while the project is elsewhere.
    let mut requests =
        super::streams::desktop(&query, &headers).then(|| app.platform.window.desktop());
    Ok(upgrade.on_upgrade(move |mut here| async move {
        loop {
            tokio::select! {
                text = super::streams::desktop_open(&mut requests), if requests.is_some() => {
                    if here.send(Message::Text(text.into())).await.is_err() { break; }
                },
                change = changes.recv() => if !matches!(change, Ok(crate::accounts::SessionChange::Renewed)) { break; },
                said = here.recv() => match said {
                    Some(Ok(Message::Text(text))) => if remote.send(Remote::Text(text.to_string().into())).await.is_err() { break; },
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {},
                    _ => break,
                },
                said = remote.next() => match said {
                    Some(Ok(Remote::Text(text))) => if here.send(Message::Text(text.to_string().into())).await.is_err() { break; },
                    Some(Ok(Remote::Ping(_) | Remote::Pong(_))) => {},
                    _ => break,
                },
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]

    use super::*;
    use axum::body::to_bytes;

    #[test]
    fn an_escaped_name_stays_a_name_and_never_changes_the_destination() {
        let machine = "mini-12345";
        let path = |tail: &str| routed_path(&format!("/api/devices/{machine}/{tail}"), machine);
        assert_eq!(
            path("api/projects/p/files/%20a%2Fb").unwrap(),
            "/api/projects/p/files/%20a%2Fb"
        );
        assert_eq!(path("api/update").unwrap(), "/api/update");
        for invalid in [
            "api/../remote/hello",
            "api/%2E./remote/admin",
            "api/account",
            "api/account/sign-out",
            "api/devices/another/api/projects",
            "api/device-effects/a/scene.html",
            "api/window",
            "api/host/mode",
            "remote/admin",
            "mcp",
        ] {
            assert!(path(invalid).is_err(), "{invalid}");
        }
    }

    #[tokio::test]
    async fn a_sandbox_gets_one_remote_effect_folder_until_sign_out() {
        use tower::ServiceExt;

        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        app.accounts.signed_in_for_tests(&["use"], false);
        app.accounts.hold_token_for_tests("test-access");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        *app.devices.listing.lock().await = Some(Listing {
            sub: "person-test".into(),
            relay: app.relay.url(),
            at: Instant::now(),
            devices: vec![Device {
                machine: "mini-12345".into(),
                name: "Mini".into(),
                online: Some(true),
                persistent: true,
                kind: None,
                model: None,
                build: None,
                sub: None,
                origin: format!("http://{}", listener.local_addr().unwrap()),
            }],
        });
        let router = crate::http::router(Arc::clone(&app));
        let get = |path: &str, signed| {
            let request = Request::get(path).header("host", "localhost:7700");
            let request = if signed {
                request.header("x-edit-token", app.api_token.as_ref().unwrap())
            } else {
                request
                    .header("origin", "null")
                    .header("sec-fetch-site", "cross-site")
            };
            router.clone().oneshot(request.body(Body::empty()).unwrap())
        };
        let root = "/api/effects/0123456789abcdef0123456789abcdef/project/lower-third/";
        let scene = format!("/api/devices/mini-12345{root}scene.html?v=5");
        assert_eq!(
            get(&scene, false).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        let answer = get(&scene, true).await.unwrap();
        assert_eq!(answer.status(), StatusCode::TEMPORARY_REDIRECT);
        let location = answer.headers()["location"].to_str().unwrap();
        let public = location.strip_suffix("scene.html?v=5").unwrap();
        assert!(public.starts_with(PREVIEWS));
        assert!(!public.contains("0123456789abcdef"));
        assert_eq!(
            get(&scene, true).await.unwrap().headers()["location"],
            location
        );
        assert_eq!(
            get("/api/devices", false).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        for escape in ["../other", "a/%2E./file", "a%2Fb", "a%5Cb", "a//b", "%00"] {
            assert!(
                preview_path(&format!("{public}{escape}")).is_none(),
                "{escape}"
            );
        }
        // Only files for which the effect server permits null-origin reads should get CORS.
        let receiver = Router::new().fallback(move |req: Request| async move {
            assert!(req.uri().path().starts_with(root));
            assert_eq!(req.uri().query(), Some("v=5"));
            assert_eq!(req.headers()["x-edit-device"], "mini-12345");
            assert_eq!(req.headers()["authorization"], "Bearer test-access");
            assert!(!req.headers().contains_key("origin"));
            let mut answer = "file".into_response();
            answer.headers_mut().insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_str(&serve::policy("https://mini.example/")).unwrap(),
            );
            if !req.uri().path().ends_with(".html") {
                answer.headers_mut().insert(
                    header::ACCESS_CONTROL_ALLOW_ORIGIN,
                    HeaderValue::from_static("null"),
                );
            }
            answer
        });
        tokio::spawn(async move { axum::serve(listener, receiver).await.unwrap() });
        for file in [
            "scene.html",
            "title%20card.js",
            "edit-map/v1/3dtiles/tile.json",
        ] {
            let answer = get(&format!("{public}{file}?v=5"), false).await.unwrap();
            assert_eq!(answer.status(), StatusCode::OK);
            assert!(!answer.headers().contains_key(header::X_FRAME_OPTIONS));
            let policy = answer.headers()["content-security-policy"]
                .to_str()
                .unwrap();
            assert_eq!(
                policy,
                serve::policy(&serve::own_source("localhost:7700", public))
            );
            let cors = answer.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN);
            assert_eq!(
                cors.map(HeaderValue::as_bytes),
                (!file.ends_with(".html")).then_some("null".as_bytes())
            );
        }
        app.accounts.sign_out().await;
        assert_eq!(
            get(location, false).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        assert!(app.devices.previews.lock().current(&app).is_empty());
    }

    #[tokio::test]
    async fn a_personal_live_socket_stops_at_sign_out_on_the_receiver() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        app.accounts.signed_in_for_tests(&["use"], false);
        app.tunnel
            .trust_for_tests("test-token", "person-test", false);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api/ws?patches=1", listener.local_addr().unwrap());
        let door = crate::tunnel::door_router(Arc::clone(&app));
        tokio::spawn(async move { axum::serve(listener, door).await.unwrap() });
        assert!(crate::machines_line::open_socket(
            url.clone(),
            "test-token".into(),
            Some("wrong-123")
        )
        .await
        .is_err());
        let mut socket = crate::machines_line::open_socket(
            url,
            "test-token".into(),
            Some(&crate::accounts::machine_id()),
        )
        .await
        .unwrap();
        socket
            .send(Remote::Ping(b"test".to_vec().into()))
            .await
            .unwrap();
        let pong = tokio::time::timeout(Duration::from_secs(15), async {
            while let Some(message) = socket.next().await {
                if matches!(message.unwrap(), Remote::Pong(_)) {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap();
        assert!(pong, "closed before the pong");
        app.accounts.sign_out().await;
        tokio::time::timeout(Duration::from_secs(15), async {
            while let Some(Ok(message)) = socket.next().await {
                if message.is_close() {
                    break;
                }
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn the_proxy_carries_bytes_and_ranges_without_either_clients_private_headers() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let receiver = Router::new()
            .route(
                "/api/projects/p/upload",
                any(|req: Request| async move {
                    assert_eq!(req.method(), Method::POST);
                    assert_eq!(req.uri().query(), Some("name=the%20file"));
                    let headers = req.headers();
                    assert_eq!(headers["authorization"], "Bearer test-access");
                    assert_eq!(headers["x-edit-device"], "mini-12345");
                    assert_eq!(headers["x-edit-from-afar"], "1");
                    assert_eq!(headers["content-type"], "application/octet-stream");
                    assert!(!headers.contains_key("cookie"));
                    assert!(!headers.contains_key("x-edit-token"));
                    assert!(!headers.contains_key("origin"));
                    req.into_body()
                }),
            )
            .route(
                "/api/projects/p/media",
                get(|req: Request| async move {
                    assert_eq!(req.headers()["range"], "bytes=2-4");
                    (
                        StatusCode::PARTIAL_CONTENT,
                        [
                            (header::CONTENT_RANGE, "bytes 2-4/6"),
                            (header::SET_COOKIE, "secret=private"),
                            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
                        ],
                        "cde",
                    )
                }),
            )
            .route(
                "/api/redirect",
                get(|| async { Redirect::temporary("/api/projects/p/media") }),
            )
            .route(
                "/api/found",
                any(|req: Request| async move {
                    let to = req.uri().query().unwrap().to_owned();
                    (StatusCode::FOUND, [(header::LOCATION, to)])
                }),
            );
        tokio::spawn(async move {
            axum::serve(listener, receiver).await.unwrap();
        });
        let directory = Directory::default();
        let http = directory.client().unwrap();
        let request = Request::builder()
            .uri("/api/devices/mini-12345/api/projects/p/upload?name=the%20file")
            .method(Method::POST)
            .header("content-type", "application/octet-stream")
            .header("authorization", "Bearer untrusted")
            .header("x-edit-token", "local")
            .header("origin", "http://localhost")
            .header("cookie", "secret=private")
            .body(Body::from(vec![1, 2, 3, 0, 255]))
            .unwrap();
        let send = |path, request| {
            forward(
                http,
                &base,
                "test-access",
                "mini-12345",
                path,
                request,
                None,
            )
        };
        let answer = send("/api/projects/p/upload", request).await.unwrap();
        assert_eq!(
            &to_bytes(answer.into_body(), 10).await.unwrap()[..],
            &[1, 2, 3, 0, 255]
        );
        let get = Request::builder()
            .header("range", "bytes=2-4")
            .body(Body::empty())
            .unwrap();
        let range = send("/api/projects/p/media", get).await.unwrap();
        assert_eq!(range.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(range.headers()["content-range"], "bytes 2-4/6");
        assert_eq!(range.headers()["cache-control"], "private, no-store");
        assert!(!range.headers().contains_key("set-cookie"));
        assert!(!range.headers().contains_key("access-control-allow-origin"));
        assert_eq!(to_bytes(range.into_body(), 10).await.unwrap(), "cde");
        let error = send("/api/redirect", Request::new(Body::empty()))
            .await
            .unwrap_err();
        assert_eq!(error.status, StatusCode::BAD_GATEWAY);

        // A cloud-only export's signed link and a YouTube picture are handed on; anything else stays refused.
        let found = |to: &str, method| {
            let request = Request::builder()
                .uri(format!("/api/found?{to}"))
                .method(method)
                .body(Body::empty())
                .unwrap();
            send("/api/found", request)
        };
        for to in [
            "https://account.r2.cloudflarestorage.com/bucket/a.mp4?X-Amz-Signature=1",
            "https://i.ytimg.com/vi/a/hq720.jpg",
        ] {
            let answer = found(to, Method::GET).await.unwrap();
            assert_eq!(answer.status(), StatusCode::FOUND);
            assert_eq!(answer.headers()["location"], to);
            assert_eq!(answer.headers()["cache-control"], "private, no-store");
            assert_eq!(answer.headers()["referrer-policy"], "no-referrer");
            let error = found(to, Method::POST).await.unwrap_err();
            assert_eq!(error.status, StatusCode::BAD_GATEWAY);
        }
        for to in [
            "http://i.ytimg.com/vi/a.jpg",
            "https://i.ytimg.com.elsewhere.example/a",
            "https://i.ytimg.com:8443/a",
            "https://person@i.ytimg.com/a",
            "//elsewhere.example/a",
        ] {
            let error = found(to, Method::GET).await.unwrap_err();
            assert_eq!(error.status, StatusCode::BAD_GATEWAY, "{to}");
        }
    }
}
