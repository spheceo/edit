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
use axum::Router;
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;

use crate::config::BUILD;
use crate::events::{matches, Event};
use crate::files::now_ms;
use crate::App;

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

async fn websocket(
    State(app): State<Arc<App>>,
    Query(query): Query<HashMap<String, String>>,
    headers: axum::http::HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let patches = query.get("patches").map(String::as_str) == Some("1");
    let desktop = cfg!(target_os = "linux")
        && query.get("desktop").is_some_and(|value| value == "1")
        && headers
            .get(header::ORIGIN)
            .and_then(|h| h.to_str().ok())
            .and_then(|origin| origin.parse::<axum::http::Uri>().ok())
            .is_some_and(|uri| uri.host() == Some("edit.localhost"));
    upgrade.on_upgrade(move |socket| page(app, socket, patches, desktop))
}

/// The text a connection is sent for `event`: a save as its patch when it takes patches (made off the async workers, once).
async fn text_for(event: Arc<Event>, patches: bool) -> String {
    if !patches || event.change.is_none() {
        return event.text.clone();
    }
    let made = Arc::clone(&event);
    match tokio::task::spawn_blocking(move || made.patch_text().to_owned()).await {
        Ok(text) => text,
        Err(_) => event.text.clone(),
    }
}

async fn page(app: Arc<App>, mut socket: WebSocket, patches: bool, desktop: bool) {
    let mut viewer = app.platform.window.viewer();
    let mut requests = desktop.then(|| app.platform.window.desktop());
    let mut heard = app.store.events.subscribe();
    let mut beat = tokio::time::interval_at(tokio::time::Instant::now() + PING_EVERY, PING_EVERY);
    loop {
        let text = tokio::select! {
            path = async {
                if let Some(receiver) = &mut requests {
                    if receiver.changed().await.is_ok() {
                        return receiver.borrow_and_update().clone();
                    }
                }
                // A regular tab or superseded window only listens for normal events.
                std::future::pending().await
            }, if requests.is_some() => json!({ "type": "desktop-open", "path": path }).to_string(),
            Some(notice) = viewer.inbox.recv() => notice,
            event = heard.recv() => match event {
                Ok(event) => text_for(event, patches).await,
                // Fell behind: the page reloads what it has.
                Err(RecvError::Lagged(_)) => json!({ "type": "resync" }).to_string(),
                Err(RecvError::Closed) => break,
            },
            // `team: true` while the team's live feed is up (team_feed.rs): the page then trusts its notices.
            _ = beat.tick() => if crate::team_feed::live(&app) {
                json!({ "type": "ping", "team": true }).to_string()
            } else {
                json!({ "type": "ping" }).to_string()
            },
            said = socket.recv() => match said {
                Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                Some(Ok(Message::Text(text))) => {viewer.heard(&text);continue},
                Some(Ok(_)) => continue,
            },
            // The server is stopping: the page reconnects to the next one.
            () = app.platform.closing() => break,
        };
        if socket.send(Message::Text(text.into())).await.is_err() {
            break;
        }
    }
}

async fn events(
    State(app): State<Arc<App>>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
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
                json!({ "hello": { "pid": std::process::id(), "build": BUILD } }),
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
        Body::from_stream(stream),
    )
        .into_response()
}
