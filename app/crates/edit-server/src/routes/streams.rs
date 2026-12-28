//! The two live streams.
//!
//! - `GET /api/ws` (http/server.ts `websocket`): the page's. Every event as
//!   JSON text; with `?patches=1`, a project save as what changed since the
//!   revision before it. `{type: "ping"}` every 20 s, so a page whose socket
//!   went quiet without closing notices; a socket that falls behind is told
//!   `{type: "resync"}` and reloads. What the page says back (where it is,
//!   for notices) is heard from Slice 2 on.
//! - `GET /api/events?project=&since=&follow=1` (waits.ts `events_`): the
//!   `edit` command's NDJSON: `{hello: {pid, build}}`, then `{event}` lines
//!   (the last 10 minutes by default), then, following, each new one, with
//!   `{beat: ms}` after 15 s of quiet.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Router};
use futures_util::StreamExt;
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;

use crate::config::current_build;
use crate::events::{matches, Event};
use crate::files::now_ms;
use crate::App;
use axum::extract::ws::Utf8Bytes;

/// The page's beat.
const PING_EVERY: Duration = Duration::from_secs(20);
/// The command's beat, after this long with nothing said.
const BEAT_AFTER: Duration = Duration::from_secs(15);
/// How far back `/api/events` starts without `since`.
const SINCE_DEFAULT_MS: u64 = 10 * 60_000;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/ws", get(websocket))
        .route("/api/events", get(events))
}

/// A personal stream stays with the same signed-in account, through routine renewals, until
/// sign-out or the end of the caller's grant. Reconnection goes through the door again.
async fn session_ended(app: Arc<App>, caller: Option<Extension<crate::tunnel::Caller>>) {
    let Some(Extension(caller)) = caller else {
        return std::future::pending().await;
    };
    let mut changes = app.accounts.subscribe();
    if app
        .accounts
        .person()
        .is_none_or(|person| person.sub != caller.sub)
    {
        return;
    }
    let renewed = async {
        while matches!(
            changes.recv().await,
            Ok(crate::accounts::SessionChange::Renewed)
        ) {}
    };
    tokio::select! {
        () = renewed => {},
        () = tokio::time::sleep(Duration::from_millis(caller.expires.saturating_sub(now_ms()))) => {},
    }
}

pub(super) fn desktop(query: &HashMap<String, String>, headers: &axum::http::HeaderMap) -> bool {
    cfg!(target_os = "linux")
        && query.get("desktop").is_some_and(|value| value == "1")
        && headers
            .get(header::ORIGIN)
            .and_then(|h| h.to_str().ok())
            .and_then(|origin| origin.parse::<axum::http::Uri>().ok())
            .is_some_and(|uri| uri.host() == Some("edit.localhost"))
}

pub(super) async fn desktop_open(
    requests: &mut Option<tokio::sync::watch::Receiver<String>>,
) -> String {
    if let Some(receiver) = requests {
        if receiver.changed().await.is_ok() {
            return json!({ "type": "desktop-open", "path": receiver.borrow_and_update().clone() })
                .to_string();
        }
    }
    // A regular tab or superseded window only listens for normal events.
    std::future::pending().await
}

async fn websocket(
    State(app): State<Arc<App>>,
    Query(query): Query<HashMap<String, String>>,
    headers: axum::http::HeaderMap,
    caller: Option<Extension<crate::tunnel::Caller>>,
    guest: Option<Extension<crate::support::Guest>>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let patches = query.get("patches").map(String::as_str) == Some("1");
    let desktop = desktop(&query, &headers);
    let end = {
        let app = Arc::clone(&app);
        async move {
            match guest {
                Some(Extension(guest)) => crate::support::ended(app, guest).await,
                None => session_ended(app, caller).await,
            }
        }
    };
    upgrade.on_upgrade(move |socket| async move {
        tokio::select! {
            biased;
            () = end => {},
            () = page(app, socket, patches, desktop) => {},
        }
    })
}

/// The text a connection is sent for `event`: a save as its patch when it takes patches (made off the async workers, once).
async fn text_for(event: Arc<Event>, patches: bool) -> Utf8Bytes {
    if !patches || event.change().is_none() {
        return event.text().clone();
    }
    let made = Arc::clone(&event);
    match crate::spawn_blocking(move || made.patch_text().clone()).await {
        Ok(text) => text,
        Err(_) => event.text().clone(),
    }
}

async fn page(app: Arc<App>, mut socket: WebSocket, patches: bool, desktop: bool) {
    let mut viewer = app.platform.window.viewer();
    let mut requests = desktop.then(|| app.platform.window.desktop());
    let mut heard = app.store.events.subscribe();
    // A page that opens while a VPN is dead hears it too (network.rs); the rest is said as it changes.
    if app.network.vpn_dead() {
        let text = app.network.event().to_string();
        if socket.send(Message::Text(text.into())).await.is_err() {
            return;
        }
    }
    let mut beat = tokio::time::interval_at(tokio::time::Instant::now() + PING_EVERY, PING_EVERY);
    loop {
        let text = tokio::select! {
            text = desktop_open(&mut requests), if requests.is_some() => text.into(),
            Some(notice) = viewer.inbox.recv() => notice.into(),
            event = heard.recv() => match event {
                Ok(event) => text_for(event, patches).await,
                // Fell behind: the page reloads what it has.
                Err(RecvError::Lagged(_)) => json!({ "type": "resync" }).to_string().into(),
                Err(RecvError::Closed) => break,
            },
            // `team: true` while the team's live feed is up (team_feed.rs): the page then trusts its notices.
            _ = beat.tick() => if crate::team_feed::live(&app) {
                json!({ "type": "ping", "team": true }).to_string().into()
            } else {
                json!({ "type": "ping" }).to_string().into()
            },
            said = socket.recv() => match said {
                Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                Some(Ok(Message::Text(text))) => {viewer.heard(&text);continue},
                Some(Ok(_)) => continue,
            },
            // The server is stopping: the page reconnects to the next one.
            () = app.platform.closing() => break,
        };
        if socket.send(Message::Text(text)).await.is_err() {
            break;
        }
    }
}

async fn events(
    State(app): State<Arc<App>>,
    Query(query): Query<HashMap<String, String>>,
    caller: Option<Extension<crate::tunnel::Caller>>,
) -> Response {
    let end = session_ended(Arc::clone(&app), caller);
    let project = query
        .get("project")
        .filter(|project| !project.is_empty())
        .cloned();
    let since = query
        .get("since")
        .and_then(|since| since.trim().parse::<f64>().ok())
        .filter(|since| *since != 0.0 && since.is_finite())
        .map_or_else(
            || now_ms().saturating_sub(SINCE_DEFAULT_MS),
            |since| since.max(0.0) as u64,
        );
    let follow = query.get("follow").map(String::as_str) == Some("1");
    let (send, lines) = tokio::sync::mpsc::channel::<String>(256);
    // Subscribed before the kept events are read: none falls between.
    let mut heard = app.feed.subscribe();
    tokio::spawn(async move {
        let line = |value: serde_json::Value| format!("{value}\n");
        if send
            .send(line(
                json!({ "hello": { "pid": std::process::id(), "build": current_build() } }),
            ))
            .await
            .is_err()
        {
            return;
        }
        let mut last = 0;
        for event in app.feed.recent(since, project.as_deref()) {
            last = event.seq;
            if send.send(line(json!({ "event": event }))).await.is_err() {
                return;
            }
        }
        if !follow {
            return;
        }
        loop {
            let said = tokio::select! {
                event = heard.recv() => match event {
                    Ok(event) if event.seq > last && matches(&event, project.as_deref()) => line(json!({ "event": event })),
                    Ok(_) | Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => return,
                },
                () = tokio::time::sleep(BEAT_AFTER) => line(json!({ "beat": now_ms() })),
                () = send.closed() => return,
                () = app.platform.closing() => return,
            };
            if send.send(said).await.is_err() {
                return;
            }
        }
    });
    let stream = futures_util::stream::unfold(lines, |mut lines| async move {
        let line = lines.recv().await?;
        Some((Ok::<_, Infallible>(Bytes::from(line)), lines))
    });
    (
        [
            (header::CONTENT_TYPE, "application/x-ndjson; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        // The body may be polled again after EOF, when an unfused unfold would panic.
        Body::from_stream(stream.take_until(end).fuse()),
    )
        .into_response()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(super) mod tests {
    use super::*;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt as _;
    use serde_json::Value;
    use std::io::Read as _;
    use tower::ServiceExt as _;
    use tower_http::compression::{predicate::SizeAbove, CompressionLayer};

    pub(in crate::routes) async fn ndjson_through_compression(
        routes: Router<Arc<App>>,
        path: &str,
    ) -> Vec<Vec<Value>> {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let router = routes.with_state::<()>(app);
        let mut answers = Vec::new();
        // Live NDJSON normally bypasses compression. Also exercise the gzip encoder's EOF handling.
        for (router, encoding) in [
            (router.clone().layer(crate::http::compression()), None),
            (
                router.layer(CompressionLayer::new().compress_when(SizeAbove::new(0))),
                Some("gzip"),
            ),
        ] {
            let request = Request::get(path)
                .header(header::ACCEPT_ENCODING, "gzip")
                .body(Body::empty())
                .unwrap();
            let response = router.oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response
                    .headers()
                    .get(header::CONTENT_ENCODING)
                    .map(|v| v.to_str().unwrap()),
                encoding
            );
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let body = if encoding.is_some() {
                let mut body = String::new();
                flate2::read::GzDecoder::new(bytes.as_ref())
                    .read_to_string(&mut body)
                    .unwrap();
                body
            } else {
                String::from_utf8(bytes.to_vec()).unwrap()
            };
            assert!(body.ends_with('\n'));
            answers.push(
                body.lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect(),
            );
        }
        answers
    }

    #[tokio::test]
    async fn events_end_cleanly_through_compression() {
        for lines in ndjson_through_compression(routes(), "/api/events").await {
            let build = lines.first().and_then(|line| line.pointer("/hello/build"));
            assert_eq!(build.and_then(Value::as_str), Some(current_build()));
        }
    }
}
