//! Personal computers, from the relay's /v1/devices (never the team directory). GET /api/devices includes this
//! computer even while its tunnel starts. /api/devices/{machine}/api/… runs an ordinary Edit request on that
//! computer, including the live socket and streamed files. Only the loopback router mounts these routes. The
//! browser and CLI supply an id, never a hostname or a credential. There is no fallback to another computer.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use tokio_tungstenite::tungstenite::Message as Remote;

use crate::http::error::{bad, not_found, ApiError, ApiResult};
use crate::App;

pub(crate) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/devices", get(list))
        .route("/api/devices/{machine}/api/ws", get(socket))
        .route("/api/devices/{machine}/{*rest}", any(proxy))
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
    #[serde(skip_serializing)]
    hostname: String,
    #[serde(skip_serializing)]
    sub: Option<String>,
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
    device.hostname == format!("{prefix}-{:.16}.spheceo.com", label)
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
            build: Some(crate::config::BUILD.to_owned()),
            hostname: String::new(),
            sub: None,
        },
    );
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"local":local, "devices":devices})),
    )
        .into_response())
}

async fn destination(app: &App, machine: &str) -> ApiResult<(String, String)> {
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
    Ok((format!("https://{}", device.hostname), token))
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
            "api/window",
            "api/update",
            "api/host/mode",
            "api/host/stop",
            "api/host/open",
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
    let (base, token) = destination(&app, &machine).await?;
    forward(
        app.devices.client()?,
        &base,
        &token,
        &machine,
        &path,
        request,
    )
    .await
}

async fn forward(
    http: &reqwest::Client,
    base: &str,
    token: &str,
    machine: &str,
    path: &str,
    request: Request,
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
    let (base, token) = destination(&app, &machine).await?;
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
    use axum::response::Redirect;

    #[test]
    fn an_escaped_name_stays_a_name_and_never_changes_the_destination() {
        let machine = "mini-12345";
        let path = |tail: &str| routed_path(&format!("/api/devices/{machine}/{tail}"), machine);
        assert_eq!(
            path("api/projects/p/files/%20a%2Fb").unwrap(),
            "/api/projects/p/files/%20a%2Fb"
        );
        for invalid in [
            "api/../remote/hello",
            "api/%2E./remote/admin",
            "api/account",
            "api/account/sign-out",
            "api/devices/another/api/projects",
            "api/window",
            "api/update",
            "api/host/mode",
            "remote/admin",
        ] {
            assert!(path(invalid).is_err(), "{invalid}");
        }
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
        let send = |path, request| forward(http, &base, "test-access", "mini-12345", path, request);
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
    }
}
