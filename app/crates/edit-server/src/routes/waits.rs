//! `edit wait` and its watches (waits.ts `routes`; what each answers is in waits.rs):
//!
//!   GET    /api/wait?what=&project=&…   NDJSON: `{hello}`, `{status}` as it changes, `{event}` (what goes wrong
//!                                       around it), one `{end}`, `{beat}` after 15 s of quiet
//!   GET    /api/watches                 {watches: [watch + title]}
//!   POST   /api/watches                 {what, …, notify, until} → the watch + title (this machine's command only)
//!   DELETE /api/watches/{id}            {removed} (this machine's command only)

use crate::fields::Fields as _;
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Path, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use futures_util::StreamExt;
use serde_json::{json, Map, Value};
use tokio::sync::broadcast::error::RecvError;

use crate::config::current_build;
use crate::events::Severity;
use crate::files::now_ms;
use crate::http::body::Body as JsonBody;
use crate::http::error::{bad, ApiError, ApiResult};
use crate::routes::blocking;
use crate::waits::{self, OutcomeState, Spec, THE_MACHINE};
use crate::App;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/wait", get(wait))
        .route("/api/watches", get(list).post(add))
        .route("/api/watches/{id}", delete(remove))
}

/// Held here and told on this desktop: asked from this machine's command only, never through a proxy or a page.
fn local_cli(peer: Option<SocketAddr>, headers: &HeaderMap) -> ApiResult<()> {
    let loopback = peer.is_some_and(|peer| match peer.ip() {
        std::net::IpAddr::V4(ip) => ip.is_loopback(),
        std::net::IpAddr::V6(ip) => {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|ip| ip.is_loopback())
        }
    });
    let proxied = headers.keys().any(|name| {
        let name = name.as_str();
        name == "forwarded" || name.starts_with("x-forwarded-") || name.starts_with("tailscale-")
    });
    if !loopback
        || proxied
        || headers.contains_key(header::ORIGIN)
        || headers.contains_key("sec-fetch-site")
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!("Use the local CLI on {THE_MACHINE} running this Edit."),
        ));
    }
    Ok(())
}

fn peer_of(request: &Request) -> Option<SocketAddr> {
    request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0)
}

fn spec_from(given: &Map<String, Value>) -> ApiResult<Spec> {
    waits::spec_of(given).map_err(bad)
}

async fn wait(
    State(app): State<Arc<App>>,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult<Response> {
    let given: Map<String, Value> = query
        .into_iter()
        .map(|(name, value)| (name, Value::String(value)))
        .collect();
    let spec = spec_from(&given)?;
    let (send, lines) = tokio::sync::mpsc::channel::<String>(256);
    // Subscribed before the first look: nothing said falls between.
    let mut heard = app.feed.subscribe();
    tokio::spawn(async move {
        let mut sent_at: tokio::time::Instant;
        let line = |value: Value| format!("{value}\n");
        macro_rules! say {
            ($value:expr) => {{
                if send.send(line($value)).await.is_err() {
                    return;
                }
                sent_at = tokio::time::Instant::now();
            }};
        }
        say!(json!({ "hello": { "pid": std::process::id(), "build": current_build() } }));
        let look_every = Duration::from_millis(
            app.waits
                .timing
                .look_ms
                .load(std::sync::atomic::Ordering::Relaxed)
                .max(10),
        );
        let beat_after = Duration::from_millis(
            app.waits
                .timing
                .beat_ms
                .load(std::sync::atomic::Ordering::Relaxed)
                .max(10),
        );
        let mut look_timer =
            tokio::time::interval_at(tokio::time::Instant::now() + look_every, look_every);
        let beat_every = beat_after.min(Duration::from_secs(5));
        let mut beat_timer =
            tokio::time::interval_at(tokio::time::Instant::now() + beat_every, beat_every);
        let mut said = String::new();
        let mut untold: Option<u64> = None;
        let mut again = true;
        loop {
            if again {
                again = false;
                // What else came in the meantime is said first; one look stands for all of it.
                loop {
                    match heard.try_recv() {
                        Ok(event) => {
                            let mine = waits::wakes(&event, &spec);
                            if (mine || event.project.is_none())
                                && (event.severity != Severity::Info || event.kind == "server")
                            {
                                say!(json!({ "event": event }));
                            }
                        }
                        Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
                        Err(_) => break,
                    }
                }
                let looked = Arc::clone(&app);
                let asked = spec.clone();
                let Ok((outcome, still_untold)) = tokio::task::spawn_blocking(move || {
                    let mut untold = untold;
                    let outcome = waits::checked(&looked, &asked, &mut untold);
                    (outcome, untold)
                })
                .await
                else {
                    return;
                };
                untold = still_untold;
                if outcome.state != OutcomeState::Pending {
                    let _ = send.send(line(json!({ "end": outcome }))).await;
                    return;
                }
                if outcome.line != said {
                    said = outcome.line.clone();
                    say!(json!({ "status": outcome }));
                }
            }
            tokio::select! {
                event = heard.recv() => match event {
                    Ok(event) => {
                        let mine = waits::wakes(&event, &spec);
                        // What goes wrong around it (its project's, or the machine's own) is heard at once.
                        if (mine || event.project.is_none())
                            && (event.severity != Severity::Info || event.kind == "server")
                        {
                            say!(json!({ "event": event }));
                        }
                        again = mine;
                    }
                    Err(RecvError::Lagged(_)) => again = true,
                    Err(RecvError::Closed) => return,
                },
                _ = look_timer.tick() => again = true,
                _ = beat_timer.tick() => {
                    if sent_at.elapsed() >= beat_after {
                        say!(json!({ "beat": now_ms() }));
                    }
                }
                () = send.closed() => return,
                // The server is stopping: the command hears it's gone and looks again.
                () = app.platform.closing() => return,
            }
        }
    });
    let stream = futures_util::stream::unfold(lines, |mut lines| async move {
        let line = lines.recv().await?;
        Some((Ok::<_, Infallible>(Bytes::from(line)), lines))
    });
    Ok((
        [
            (header::CONTENT_TYPE, "application/x-ndjson; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        // The body may be polled again after EOF, when an unfused unfold would panic.
        Body::from_stream(stream.fuse()),
    )
        .into_response())
}

async fn list(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let watches = blocking(move || {
        waits::read_watches(app.store.home())
            .iter()
            .map(|watch| waits::titled(&app, watch))
            .collect::<Vec<_>>()
    })
    .await?;
    Ok(Json(json!({ "watches": watches })).into_response())
}

async fn add(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    local_cli(peer_of(&request), request.headers())?;
    let body = JsonBody::read(request).await?;
    let mut given = Map::new();
    for name in [
        "what", "project", "script", "task", "job", "effect", "since", "idle_ms", "idleMs", "open",
        "notify", "until",
    ] {
        if let Some(value) = body.value(name)? {
            given.insert(name.to_owned(), value);
        }
    }
    let spec = spec_from(&given)?;
    let now = now_ms();
    let until = given
        .number("until")
        .filter(|until| *until > now as f64)
        .map(|until| until as u64);
    let notify = given.get("notify") == Some(&Value::Bool(true));
    let made = Arc::clone(&app);
    let (watch, answer) = blocking(move || {
        let watch = waits::add_watch(&made, spec, notify, until);
        let answer = waits::titled(&made, &watch);
        (watch, answer)
    })
    .await?;
    // Looked at once now: one already over is said at once.
    tokio::spawn(waits::look_soon(app, Some(HashSet::from([watch.id]))));
    Ok(Json(answer).into_response())
}

async fn remove(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    local_cli(peer_of(&request), request.headers())?;
    let removed = blocking(move || waits::remove_watch(&app, &id))
        .await?
        .map_err(|why| ApiError::new(StatusCode::NOT_FOUND, why))?;
    Ok(Json(json!({ "removed": removed })).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::streams::tests::ndjson_through_compression;

    #[tokio::test]
    async fn a_wait_ends_cleanly_through_compression() {
        for lines in ndjson_through_compression(routes(), "/api/wait?what=task&task=t1").await {
            let build = lines.first().and_then(|line| line.pointer("/hello/build"));
            assert_eq!(build.and_then(Value::as_str), Some(current_build()));
            let end = lines.last().and_then(|line| line.pointer("/end/line"));
            assert_eq!(
                end.and_then(Value::as_str),
                Some("no task t1 (render farm retired)")
            );
        }
    }
}
