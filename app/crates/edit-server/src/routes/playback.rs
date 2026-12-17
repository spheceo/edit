//! Smooth playback's routes (playback_render.ts, playback_stream.ts, playback_ready.ts, storyboard.ts): its status
//! and the ask for it, the finished render as a file, its chunks as the page's MediaSource and a phone's HLS take them,
//! the edit's sections, what's here to play, and the progress bar's frames.
//!
//!   GET  /api/projects/{id}/playback                  {state, rev, progress, url, error, stream, note, hls, hls_start_frame, project_rev}
//!   POST /api/projects/{id}/playback                  {frame?} → the status; the render asked for (its frame's chunk first)
//!   GET  /api/projects/{id}/playback/file             ?v=<stamp>: the render, byte ranges; 410 replaced, 404 none
//!   GET  /api/projects/{id}/playback.mp4              the same (the address before Dec 9)
//!   GET  /api/projects/{id}/sections                  {rev, fps, render_start_frame, sections: [{label, kind, start_frame, end_frame}]}
//!   GET  /api/projects/{id}/playback/stream           ?rev=: {segments, codec, sound, soundUrl}
//!   GET  /api/projects/{id}/playback/live.m3u8        ?rev=&from=: the EVENT playlist; 410 for a revision not here
//!   GET  /api/projects/{id}/playback/hls/{rev}/{key}  a chunk as MPEG-TS; 503 Retry-After: 1 not made yet; 410 stale
//!   GET  /api/projects/{id}/playback/segment/{key}    a chunk as fragmented MP4 (picture only)
//!   GET  /api/projects/{id}/playback/sound            ?v=: the render's sound
//!   GET  /api/projects/{id}/playback/ready            {ready: [[start, end]], keeping}
//!   POST /api/projects/{id}/playback/warm             {frame?, playing?, holding?} → {ok: true}
//!   GET  /api/projects/{id}/storyboard                ?v=<stamp>: {state: "making"} | {state: "ready", …board}
//!   GET  /api/projects/{id}/storyboard/{n}            `<n>.jpg?v=<stamp>`: sheet n

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Path, RawQuery, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::http::error::{not_found, ApiError, ApiResult};
use crate::http::host::query_param;
use crate::playback::{self, Serve, Viewer};
use crate::playback_stream;
use crate::routes::blocking;
use crate::storyboard::{self, Answer};
use crate::App;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/writer/scripts/{id}/playback", get(status).post(ask))
        .route("/api/writer/scripts/{id}/playback/file", get(playback_file))
        .route("/api/writer/scripts/{id}/playback.mp4", get(playback_file))
        .route("/api/writer/scripts/{id}/playback/stream", get(stream))
        .route(
            "/api/writer/scripts/{id}/playback/live.m3u8",
            get(live_playlist),
        )
        .route(
            "/api/writer/scripts/{id}/playback/hls/{rev}/{key}",
            get(hls_chunk),
        )
        .route(
            "/api/writer/scripts/{id}/playback/segment/{key}",
            get(segment),
        )
        .route("/api/writer/scripts/{id}/playback/sound", get(sound))
        .route("/api/writer/scripts/{id}/cut", get(script_cut))
        .route("/api/projects/{id}/playback", get(status).post(ask))
        .route("/api/projects/{id}/playback/file", get(playback_file))
        .route("/api/projects/{id}/playback.mp4", get(playback_file))
        .route("/api/projects/{id}/sections", get(sections))
        .route("/api/projects/{id}/playback/stream", get(stream))
        .route("/api/projects/{id}/playback/live.m3u8", get(live_playlist))
        .route(
            "/api/projects/{id}/playback/hls/{rev}/{key}",
            get(hls_chunk),
        )
        .route("/api/projects/{id}/playback/segment/{key}", get(segment))
        .route("/api/projects/{id}/playback/sound", get(sound))
        .route("/api/projects/{id}/playback/ready", get(ready))
        .route("/api/projects/{id}/playback/warm", post(warm))
        .route("/api/projects/{id}/storyboard", get(board))
        .route("/api/projects/{id}/storyboard/{n}", get(sheet))
}

/// Who asks: this computer's own page and window, or another device (a phone through the tunnel).
fn viewer_of(request: &Request) -> Viewer {
    let remote = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|ConnectInfo(peer)| !peer.ip().is_loopback());
    if remote {
        Viewer::Remote
    } else {
        Viewer::Here
    }
}

fn number(query: Option<&str>, name: &str) -> Option<f64> {
    query
        .and_then(|query| query_param(query, name))
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite())
}

fn gone() -> ApiError {
    ApiError::new(
        StatusCode::GONE,
        "that revision's render isn't here: ask for the playback again",
    )
}

async fn script_cut(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> ApiResult<Response> {
    let rev = query
        .as_deref()
        .and_then(|q| query_param(q, "rev"))
        .map(|r| r.parse::<u64>().map_err(|_| gone()))
        .transpose()?;
    let key = playback::cut::resolve(&app, id, true, true).await?;
    let clock = blocking(move || playback::cut::clock(&app, &key, rev)).await??;
    Ok(Json(clock).into_response())
}
async fn status(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let writer = request.uri().path().starts_with("/api/writer/scripts/");
    let viewer = viewer_of(&request);
    if writer {
        if let Some(status) = playback::cut::waiting(&app, &id, viewer, None).await? {
            return Ok(Json(status).into_response());
        }
    }
    let id = playback::cut::resolve(&app, id, writer, false).await?;
    playback::cut::watching(&app, &id, viewer);
    let status = blocking(move || playback::status(&app, &id)).await?;
    Ok(Json(status).into_response())
}

async fn ask(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let writer = request.uri().path().starts_with("/api/writer/scripts/");
    let viewer = viewer_of(&request);
    let bytes = axum::body::to_bytes(request.into_body(), 1 << 20)
        .await
        .unwrap_or_default();
    let frame = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|body| body.get("frame").and_then(Value::as_f64));
    if writer {
        if let Some(status) = playback::cut::waiting(&app, &id, viewer, Some(frame)).await? {
            return Ok(Json(status).into_response());
        }
    }
    let id = playback::cut::resolve(&app, id, writer, false).await?;
    playback::cut::watching(&app, &id, viewer);
    let status = blocking(move || playback::request(&app, &id, frame, Some(viewer)))
        .await?
        .ok_or_else(|| not_found("no such project"))?;
    Ok(Json(status).into_response())
}

async fn playback_file(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    request: Request,
) -> ApiResult<Response> {
    let id = playback::cut::resolve(
        &app,
        id,
        request.uri().path().starts_with("/api/writer/scripts/"),
        true,
    )
    .await?;
    let asked = query.as_deref().and_then(|query| query_param(query, "v"));
    let served = blocking({
        let app = Arc::clone(&app);
        let id = id.clone();
        move || playback::serve_playback(&app, &id, asked.as_deref())
    })
    .await?;
    let mut response = match served {
        Serve::File(path) => {
            crate::http::files::serve_file(request.method(), request.headers(), path).await
        }
        Serve::Cloud(key) => {
            let response = crate::cloud_media::stream_key_from_cloud(
                &app,
                request.method(),
                request.headers(),
                &key,
            )
            .await
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "smooth playback needs Edit's cloud connection",
                )
            })?;
            if response.status() == StatusCode::NOT_FOUND {
                blocking(move || playback::forget_missing(&app, &id, &key)).await?;
                return Err(gone());
            }
            if !response.status().is_success() {
                return Ok(response);
            }
            response
        }
        Serve::Gone => {
            return Err(ApiError::new(
                StatusCode::GONE,
                "a newer smooth playback replaced this one: ask for it again",
            ))
        }
        Serve::None => return Err(not_found("no smooth playback yet")),
    };
    // Each render is a new address (`v`), so a version may be kept.
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=86400"),
    );
    Ok(response)
}

async fn sections(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let answer = blocking(move || {
        app.store
            .get(&id)
            .map(|live| playback::sections_of(live.rev, &live.project))
    })
    .await?
    .ok_or_else(|| not_found("no such project"))?;
    Ok(Json(answer).into_response())
}

async fn stream(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    request: Request,
) -> ApiResult<Response> {
    let id = playback::cut::resolve(
        &app,
        id,
        request.uri().path().starts_with("/api/writer/scripts/"),
        false,
    )
    .await?;
    let viewer = viewer_of(&request);
    let rev = number(query.as_deref(), "rev").unwrap_or(-1.0);
    let answer = blocking(move || {
        let found = (rev >= 0.0)
            .then(|| playback::lookup(&app, &id, rev as u64, Some(viewer)))
            .flatten();
        match found {
            Some(found) => playback_stream::stream(&app.store.cache_dir(), &id, &found),
            None => json!({ "segments": [], "codec": null, "sound": "pending", "soundUrl": null }),
        }
    })
    .await?;
    Ok(Json(answer).into_response())
}

async fn live_playlist(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    request: Request,
) -> ApiResult<Response> {
    let id = playback::cut::resolve(
        &app,
        id,
        request.uri().path().starts_with("/api/writer/scripts/"),
        false,
    )
    .await?;
    let viewer = viewer_of(&request);
    let rev = number(query.as_deref(), "rev")
        .filter(|rev| *rev >= 0.0)
        .ok_or_else(gone)? as u64;
    let from = number(query.as_deref(), "from").unwrap_or(0.0).max(0.0) as i64;
    let text = blocking(move || {
        let found = playback::lookup(&app, &id, rev, Some(viewer)).ok_or_else(gone)?;
        let (chunks, whole) = playback_stream::playable(&app.store.cache_dir(), &id, &found, from)
            .unwrap_or_default();
        Ok::<_, ApiError>(playback_stream::playlist(rev, found.fps, &chunks, whole))
    })
    .await??;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/vnd.apple.mpegurl"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        text,
    )
        .into_response())
}

async fn hls_chunk(
    State(app): State<Arc<App>>,
    Path((id, rev, key)): Path<(String, String, String)>,
    request: Request,
) -> ApiResult<Response> {
    let id = playback::cut::resolve(
        &app,
        id,
        request.uri().path().starts_with("/api/writer/scripts/"),
        false,
    )
    .await?;
    let viewer = viewer_of(&request);
    let rev: u64 = rev.parse().map_err(|_| gone())?;
    let key = key.strip_suffix(".ts").unwrap_or(&key).to_owned();
    blocking(move || {
        let found = playback::lookup(&app, &id, rev, Some(viewer)).ok_or_else(gone)?;
        Ok(playback_stream::hls_segment(
            &app.store.cache_dir(),
            &id,
            &key,
            &found,
        ))
    })
    .await?
}

async fn segment(
    State(app): State<Arc<App>>,
    Path((id, key)): Path<(String, String)>,
    request: Request,
) -> ApiResult<Response> {
    let id = playback::cut::resolve(
        &app,
        id,
        request.uri().path().starts_with("/api/writer/scripts/"),
        false,
    )
    .await?;
    blocking(move || {
        let fps = app.store.get(&id).map_or(30.0, |live| live.project.fps());
        playback_stream::segment(
            &app.store.cache_dir(),
            &id,
            &key,
            fps,
            &playback::file(&app, &id),
        )
    })
    .await
}

async fn sound(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    request: Request,
) -> ApiResult<Response> {
    let id = playback::cut::resolve(
        &app,
        id,
        request.uri().path().starts_with("/api/writer/scripts/"),
        false,
    )
    .await?;
    let asked = query.as_deref().and_then(|query| query_param(query, "v"));
    let path = blocking(move || {
        playback_stream::sound_path(
            &app.store.cache_dir(),
            &id,
            &playback::file(&app, &id),
            asked.as_deref(),
        )
    })
    .await?
    .ok_or_else(|| not_found("the sound isn't mixed yet"))?;
    let mut response =
        crate::http::files::serve_file(request.method(), request.headers(), path).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=86400"),
    );
    Ok(response)
}

async fn ready(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let ready = crate::routes::media::readiness::playable(&app, &id).await?;
    let keeping = app.blocks.keeping();
    Ok(Json(json!({ "ready": ready, "keeping": keeping })).into_response())
}

/// A seek alone doesn't end a play. Only explicit play and pause reports change the fill limits.
async fn warm(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let bytes = axum::body::to_bytes(request.into_body(), 1 << 20)
        .await
        .unwrap_or_default();
    let body = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
    if let Some(frame) = body.get("frame").and_then(Value::as_f64) {
        crate::routes::media::readiness::warm(&app, id.clone(), frame);
        let (worker, project) = (Arc::clone(&app), id.clone());
        tokio::spawn(async move {
            if let Err(why) =
                crate::cloud_media::prefetch(&worker, &project, Some(frame), None).await
            {
                crate::diag::warn("cloud", &why);
            }
        });
    }
    if let Some(playing) = body.get("playing").and_then(Value::as_bool) {
        let holding = body
            .get("holding")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let frame = body
            .get("frame")
            .and_then(Value::as_f64)
            .unwrap_or_default();
        let blocks = Arc::clone(&app.blocks);
        let soon = blocking({
            let id = id.clone();
            move || {
                if !playing {
                    return Some(std::collections::HashSet::new());
                }
                let live = app.store.get(&id)?;
                let project = &live.project;
                let end = frame + 60.0 * project.fps();
                let needed: std::collections::HashSet<_> = project
                    .clips
                    .iter()
                    .filter(|clip| {
                        (clip.start as f64) < end && (clip.start + clip.duration) as f64 > frame
                    })
                    .filter_map(|clip| clip.media_id())
                    .collect();
                Some(
                    project
                        .media
                        .iter()
                        .filter(|media| needed.contains(media.id.as_str()))
                        .filter_map(|media| crate::media::stream_key(media.cloud.as_ref(), "proxy"))
                        .collect(),
                )
            }
        })
        .await?;
        if let Some(soon) = soon {
            blocks.note_play(id, playing, holding, soon);
        }
    }
    Ok(Json(json!({ "ok": true })).into_response())
}

async fn board(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> ApiResult<Response> {
    let stamp = query
        .as_deref()
        .and_then(|query| query_param(query, "v"))
        .unwrap_or_default();
    let answer = blocking(move || storyboard::board(&app, &id, &stamp)).await?;
    match answer {
        Answer::Ready(board) => {
            let mut value = serde_json::to_value(board).unwrap_or_else(|_| json!({}));
            if let Some(map) = value.as_object_mut() {
                map.insert("state".to_owned(), json!("ready"));
            }
            Ok(Json(value).into_response())
        }
        Answer::Making => Ok(Json(json!({ "state": "making" })).into_response()),
        Answer::Failed => Err(not_found("the frames couldn't be cut from this render")),
        Answer::None => Err(not_found("no smooth render to cut frames from")),
    }
}

async fn sheet(
    State(app): State<Arc<App>>,
    Path((id, n)): Path<(String, String)>,
    RawQuery(query): RawQuery,
    request: Request,
) -> ApiResult<Response> {
    let stamp = query
        .as_deref()
        .and_then(|query| query_param(query, "v"))
        .unwrap_or_default();
    let n: u32 = n
        .strip_suffix(".jpg")
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| not_found("no such sheet"))?;
    let path = blocking(move || storyboard::sheet(&app, &id, &stamp, n))
        .await?
        .ok_or_else(|| not_found("no such sheet"))?;
    let mut response =
        crate::http::files::serve_file(request.method(), request.headers(), path).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=86400"),
    );
    Ok(response)
}
