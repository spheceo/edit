//! Media in and out (routes.ts, missing_media.ts, footage_ready.ts, media_tools.ts's library): imports, streamed
//! uploads, each file's previews and analysis, the window's sources, footage that isn't here, and the sound library.
//!
//!   POST /api/projects/{id}/import                     {paths, place?, origin?} → {rev, added, errors, project}
//!   POST /api/projects/{id}/upload?name=&size=&origin=&chat= (the file, streamed) → {rev, added, project[, file]}
//!   GET  /api/projects/{id}/media-status               {media: {id: status + stamps}}
//!   GET  /api/projects/{id}/media/{media}/{kind}       proxy, audio, light, thumbs, peaks, transcript (ranges), frames
//!   GET  /api/projects/{id}/native-sources             the native window's sources
//!   GET  /api/projects/{id}/missing                    {used, missing, unavailable?}
//!   POST /api/projects/{id}/missing/retry              {used, missing}
//!   POST /api/projects/{id}/missing/{media}/without    {used, missing}
//!   GET  /api/projects/{id}/footage/ready              progress and estimated readiness for playback
//!   GET  /api/library?refresh=                          {sounds, guide}
//!   POST /api/projects/{id}/library                    {sound, origin} → {media, project, rev}

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use edit_core::{Media, MediaKind};
use serde_json::{json, Value};

use crate::files::is_file;
use crate::http::body::{bad_shape, kind_of, Body, BODY_LIMIT};
use crate::http::error::{bad, bad_query, failed, not_found, ApiError, ApiResult};
use crate::http::files::serve_file;
use crate::http::host::query_param;
use crate::media::{file_stamp, statuses_of, stream_key};
use crate::missing_media::Without;
use crate::routes::{blocking, live_or_404, raw_json};
use crate::uploads::{self, Plan, Uploaded, LIMIT};
use crate::{import, library, missing_media, timeline_media, App};

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/projects/{id}/import", post(import_media))
        .route("/api/projects/{id}/upload", post(upload_media))
        .route("/api/projects/{id}/media-status", get(media_status))
        .route("/api/projects/{id}/media/{media}/{kind}", get(media_file))
        .route("/api/projects/{id}/native-sources", get(native_sources))
        .route("/api/projects/{id}/missing", get(missing))
        .route("/api/projects/{id}/missing/retry", post(missing_retry))
        .route(
            "/api/projects/{id}/missing/{media}/without",
            post(missing_without),
        )
        .route("/api/projects/{id}/footage/ready", get(footage_ready))
        .route("/api/library", get(library_list))
        .route("/api/projects/{id}/library", post(library_import))
}

/// A JSON body's bytes, read as http/router.ts `readJson` reads them: 415 without a JSON content type, 413 past the
/// limit, 400 when it doesn't parse.
pub(crate) async fn json_bytes(request: Request) -> ApiResult<Bytes> {
    let kind = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let mime = kind.split(';').next().unwrap_or("").trim().to_lowercase();
    if !(mime == "application/json"
        || (mime.starts_with("application/") && mime.ends_with("+json")))
    {
        return Err(ApiError::plain(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Expected request with `Content-Type: application/json`",
        ));
    }
    let too_big = || {
        ApiError::plain(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Failed to buffer the request body: length limit exceeded",
        )
    };
    let declared = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if declared.is_some_and(|length| length > BODY_LIMIT) {
        return Err(too_big());
    }
    let bytes = axum::body::to_bytes(request.into_body(), BODY_LIMIT)
        .await
        .map_err(|_| too_big())?;
    if let Err(error) = serde_json::from_slice::<Value>(&bytes) {
        return Err(ApiError::plain(
            StatusCode::BAD_REQUEST,
            format!("Failed to parse the request body as JSON: {error}"),
        ));
    }
    Ok(bytes)
}

fn json_text(status: StatusCode, value: &Value) -> Response {
    raw_json(status, value.to_string())
}

// ---------------------------------------------------------------------------
// Media in

async fn import_media(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let paths: Vec<String> = match body.value("paths")? {
        None => return Err(bad_shape("missing field `paths`")),
        Some(Value::Array(items)) if items.iter().all(Value::is_string) => items
            .iter()
            .filter_map(|one| one.as_str().map(str::to_owned))
            .collect(),
        Some(_) => {
            return Err(bad_shape(
                "paths: invalid type, expected a sequence of strings",
            ))
        }
    };
    let place = body.boolean("place")?.unwrap_or(false);
    let origin = body.string("origin")?.unwrap_or_default();
    if paths.is_empty() {
        return Err(bad("no paths"));
    }
    let answer = blocking(move || {
        let imported = import::import_paths(&app, &id, &paths, place, &origin).map_err(bad)?;
        let live = app.store.get(&id);
        // What the person added, for the agent's context (uploads.rs).
        let dir = app.store.uploads_dir(&id);
        for media in &imported.added {
            let name = live
                .as_ref()
                .and_then(|live| live.project.media(media).map(|one| one.name.clone()))
                .unwrap_or_else(|| media.clone());
            uploads::note(
                &dir,
                Uploaded::new(crate::files::now_ms(), &name, Some(media), None, None),
            );
        }
        Ok::<_, ApiError>(format!(
            r#"{{"rev":{},"added":{},"errors":{},"project":{}}}"#,
            imported.rev,
            json!(imported.added),
            json!(imported.errors),
            live.as_ref().map_or("null", |live| &*live.json)
        ))
    })
    .await??;
    Ok(raw_json(StatusCode::OK, answer))
}

/// A `u64` query value as axum's `Query` reads one (routes.ts `u64Query`); past `u64` it's past any limit.
fn u64_query(value: &str) -> ApiResult<u64> {
    let digits = value.strip_prefix('+').unwrap_or(value);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(bad_query(if value.is_empty() {
            "cannot parse integer from empty string"
        } else {
            "invalid digit found in string"
        }));
    }
    Ok(digits.parse::<u64>().unwrap_or(u64::MAX))
}

/// Streams a file from the browser's device to disk, then imports it. The body is never buffered (no body limit), so
/// multi-GB footage is fine; anything that isn't media is kept as one of the project's files.
async fn upload_media(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    request: Request,
) -> ApiResult<Response> {
    let query = query.unwrap_or_default();
    let given = query_param(&query, "name").ok_or_else(|| bad_query("missing field `name`"))?;
    let size = query_param(&query, "size")
        .map(|value| u64_query(&value))
        .transpose()?;
    let origin = query_param(&query, "origin").unwrap_or_default();
    let chat = query_param(&query, "chat").as_deref() == Some("true");
    let transfer = query_param(&query, "transfer");
    let place = query_param(&query, "place").as_deref() == Some("true");
    let background =
        transfer.is_some() && query_param(&query, "background").as_deref() == Some("true");
    {
        let app = Arc::clone(&app);
        let id = id.clone();
        blocking(move || live_or_404(&app, &id).map(|_| ())).await??;
    }

    let name = std::path::Path::new(&given)
        .file_name()
        .map(|name| name.to_string_lossy().trim().to_owned())
        .unwrap_or_default();
    if name.is_empty() || name.starts_with('.') {
        return Err(bad("invalid file name"));
    }
    let dir = app.store.uploads_dir(&id);
    if let Some(size) = size {
        if size == 0 || size > LIMIT {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("upload must be between 1 and {LIMIT} bytes"),
            ));
        }
    }
    let target = {
        let (dir, name) = (dir.clone(), name.clone());
        blocking(move || {
            std::fs::create_dir_all(&dir)?;
            uploads::reserve(&dir, &name)
        })
        .await?
        .map_err(|error| bad(error.to_string()))?
    };
    if let Some(key) = transfer.as_deref().filter(|_| background) {
        // A repeated finish (its first answer lost) follows the import already under way.
        let claimed = app.transfers.begin_landing(&id, key);
        if !matches!(claimed, Ok(super::transfers::Begun::New)) {
            let reserved = target.clone();
            let _ = blocking(move || std::fs::remove_file(reserved)).await;
            claimed?;
            return Ok(job_started(key));
        }
    }
    let mut partial = target.clone().into_os_string();
    partial.push(".uploading");
    let partial = PathBuf::from(partial);
    let pieces = {
        use futures_util::StreamExt;
        request
            .into_body()
            .into_data_stream()
            .map(|piece| piece.map_err(|error| error.to_string()))
    };
    if transfer.is_none() {
        if let Err(error) = uploads::stream_to_file(pieces, &partial, size, LIMIT).await {
            let (partial, target) = (partial.clone(), target.clone());
            let _ = blocking(move || {
                let _ = std::fs::remove_file(partial);
                let _ = std::fs::remove_file(target);
            })
            .await;
            return Err(bad(format!("upload of {name} failed: {error}")));
        }
    }
    let job = transfer.clone().filter(|_| background);
    let app_now = Arc::clone(&app);
    let work = move || {
        let kept_target = std::cell::Cell::new(false);
        let result = (|| {
            if let Some(key) = transfer {
                app.transfers
                    .finish(super::transfers::Lane::Edit, &id, &key, size, &target)?;
            } else {
                std::fs::rename(&partial, &target).map_err(|error| bad(error.to_string()))?;
            }
            // Any file: media as it is or converted (a HEIC a PNG, a WMV an MP4), anything else kept as the project's
            // file.
            match uploads::plan(&target, &dir.join("converted")) {
                Plan::File => {
                    let kept = uploads::keep_file(&dir, &target, &name, true)
                        .map_err(|error| bad(error.to_string()))?;
                    kept_target.set(true);
                    uploads::note(
                        &dir,
                        Uploaded::new(crate::files::now_ms(), &name, None, Some(&kept), None),
                    );
                    let live = app.store.get(&id);
                    Ok::<_, ApiError>(format!(
                        r#"{{"rev":{},"added":[],"project":{},"file":{}}}"#,
                        live.as_ref().map_or(0, |live| live.rev),
                        live.as_ref().map_or("null", |live| &*live.json),
                        Value::String(name.clone())
                    ))
                }
                Plan::Media { path, from } => {
                    let origin = if origin.is_empty() { "upload" } else { &origin };
                    let imported = import::import_paths(
                        &app,
                        &id,
                        &[path.to_string_lossy().into_owned()],
                        place,
                        origin,
                    )
                    .map_err(bad)?;
                    if let Some(first) = imported.errors.first() {
                        return Err(bad(first.clone()));
                    }
                    // Converted: the media is the copy Edit reads; the dropped file isn't kept beside it.
                    kept_target.set(from.is_none());
                    if let Some(added) = imported.added.first() {
                        uploads::note(
                            &dir,
                            Uploaded::new(
                                crate::files::now_ms(),
                                &name,
                                Some(added),
                                None,
                                from.as_deref(),
                            ),
                        );
                        if chat {
                            let (app, id, media) = (Arc::clone(&app), id.clone(), added.clone());
                            tokio::spawn(async move {
                                if let Err(error) =
                                    crate::voiceover::place_chat_recording(&app, &id, media).await
                                {
                                    crate::diag::warn("voiceover", &format!("{id}: {error}"));
                                }
                            });
                        }
                    }
                    let live = app.store.get(&id);
                    Ok(format!(
                        r#"{{"rev":{},"added":{},"project":{}}}"#,
                        imported.rev,
                        json!(imported.added),
                        live.as_ref().map_or("null", |live| &*live.json)
                    ))
                }
            }
        })();
        if !kept_target.get() {
            let _ = std::fs::remove_file(&target);
        }
        result
    };
    if let Some(key) = job {
        let job_key = key.clone();
        tokio::spawn(async move {
            let answer = match blocking(work).await {
                Ok(answer) => answer,
                Err(error) => Err(error),
            };
            if let Err(error) = &answer {
                crate::diag::warn(
                    "upload",
                    &format!("a background import failed: {}", error.message),
                );
            }
            app_now.transfers.landed(&job_key, answer);
        });
        return Ok(job_started(&key));
    }
    let answer = blocking(work).await??;
    Ok(raw_json(StatusCode::OK, answer))
}

/// A transfer's import is under way: follow it at `…/uploads/{job}`.
fn job_started(key: &str) -> Response {
    (StatusCode::ACCEPTED, Json(json!({ "job": key }))).into_response()
}

// ---------------------------------------------------------------------------
// Previews and analysis

async fn media_status(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let value = blocking(move || {
        let live = live_or_404(&app, &id)?;
        Ok::<_, ApiError>(statuses_of(&app.media, &live.project))
    })
    .await??;
    Ok(json_text(StatusCode::OK, &value))
}

async fn native_sources(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let (worker, project) = (Arc::clone(&app), id.clone());
    let value = blocking(move || {
        let live = live_or_404(&worker, &project)?;
        Ok::<_, ApiError>(crate::native_sources::native_sources(
            &worker,
            &live.project,
        ))
    })
    .await??;
    if value.get("coming") == Some(&Value::Bool(true)) {
        tokio::spawn(async move {
            let _ = crate::cloud_media::prefetch_native(&app, &id).await;
        });
    }
    Ok(Json(value).into_response())
}

/// Which file of `media` a kind is, and whether the URL names its current version (kept by the browser for good).
fn chosen_file(app: &App, media: &Media, kind: &str, query: &str) -> ApiResult<(PathBuf, bool)> {
    let source = media.path.clone();
    let paths = app.media.paths(&source);
    // `v=<preview|light>~<stamp>`: the URL names one version of the file, so when it's that version the browser may
    // keep it (no round trip to check).
    let named = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("v="))
        .map(|named| named.replace("%7E", "~").replace("%7e", "~"));
    let mut lasting = false;
    if let Some((which, stamp)) = named.as_deref().and_then(|named| named.split_once('~')) {
        if which == "light" && kind == "light" {
            lasting = file_stamp(&paths.light).as_deref() == Some(stamp);
        } else if which == "preview" && (kind == "proxy" || kind == "audio") {
            lasting = file_stamp(&paths.proxy_done).as_deref() == Some(stamp);
        }
    }
    let file = match kind {
        // Until the proxy exists, the original is streamed. One URL, one file: the page names the preview it reads
        // (`v=preview~…`), else it reads the source, even once a preview appears under it.
        "proxy" | "audio" => {
            let proxy = if kind == "proxy" {
                paths.proxy
            } else {
                paths.audio
            };
            let preview = named
                .as_deref()
                .is_none_or(|named| named == "preview" || named.starts_with("preview~"));
            if preview && is_file(&paths.proxy_done) && is_file(&proxy) {
                proxy
            } else {
                PathBuf::from(&source)
            }
        }
        // Only once it exists: the client asks for it by name when it's ready.
        "light" => paths.light,
        "thumbs" => paths.thumbs,
        "peaks" => paths.peaks,
        "transcript" => paths.transcript,
        _ => return Err(not_found("unknown media file")),
    };
    Ok((file, lasting))
}

async fn media_file(
    State(app): State<Arc<App>>,
    Path((id, media_id, kind)): Path<(String, String, String)>,
    RawQuery(query): RawQuery,
    method: Method,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let query = query.unwrap_or_default();
    let media = {
        let app = Arc::clone(&app);
        blocking(move || {
            let live = live_or_404(&app, &id)?;
            live.project
                .media(&media_id)
                .cloned()
                .ok_or_else(|| not_found("no such media"))
        })
        .await??
    };
    crate::cloud_media::restore_still(&app, &media).await;
    // The timeline's pictures, by moment (timeline_media.rs).
    if kind == "frames" {
        let path = std::path::Path::new(&media.path);
        if crate::drives::drive_of(path).is_some() {
            crate::drives::present(path)
                .await
                .map_err(|why| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, why.to_string()))?;
        }
        return timeline_frames(app, media, &query).await;
    }
    // Cloud playback always reads R2, even while an obsolete local preview exists.
    if stream_key(media.cloud.as_ref(), &kind).is_some() {
        return crate::cloud_media::stream_from_cloud(
            &app,
            &method,
            &headers,
            media.cloud.as_ref(),
            &kind,
        )
        .await
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "cloud previews need Edit's cloud connection",
            )
        });
    }
    let (file, lasting) = {
        let (app, media, kind) = (Arc::clone(&app), media.clone(), kind.clone());
        blocking(move || {
            let (file, lasting) = chosen_file(&app, &media, &kind, &query)?;
            let present = crate::drives::present_blocking(&file)
                .map_err(|why| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, why.to_string()))?;
            if present {
                return Ok((file, lasting));
            }
            if kind == "peaks" {
                let path = std::path::Path::new(&media.path);
                if crate::drives::drive_of(path).is_some() {
                    crate::drives::present_blocking(path).map_err(|why| {
                        ApiError::new(StatusCode::SERVICE_UNAVAILABLE, why.to_string())
                    })?;
                }
            }
            // A waveform this computer has none of, made now from wherever the sound is read.
            let made = if kind == "peaks" {
                timeline_media::peaks_here(&app.media, app.port(), &media)
            } else {
                None
            };
            made.map(|made| (made, lasting))
                .ok_or_else(|| not_found("not ready"))
        })
        .await??
    };
    let mut response = serve_file(&method, &headers, file.clone()).await;
    if kind == "peaks" {
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
        response.headers_mut().remove(header::CONTENT_DISPOSITION);
    }
    // Never the original standing in while the preview is missing.
    let keep = lasting
        && file.as_path() != std::path::Path::new(&media.path)
        && response.status().is_success();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if keep {
            "private, max-age=31536000, immutable"
        } else {
            "no-cache"
        }),
    );
    Ok(response)
}

/// `GET …/media/{media}/frames?t=<seconds,…>&h=<px>`: the frames of a media at those seconds of it, packed as one body;
/// one that couldn't be made now is empty, for the page to ask again. Kept a day by the browser once whole.
async fn timeline_frames(app: Arc<App>, media: Media, query: &str) -> ApiResult<Response> {
    let Some((times, h)) = timeline_media::parse_ask(query) else {
        return Err(bad(
            "t must be up to 32 seconds of the media, and h one of 36, 72, 108 or 144",
        ));
    };
    if media.kind == MediaKind::Audio {
        return Err(not_found("a sound has no pictures"));
    }
    if timeline_media::unrendered(&media) {
        return Err(not_found("not rendered yet"));
    }
    let frames =
        blocking(move || timeline_media::frames_of(&app.media, app.port(), &media, &times, h))
            .await?;
    let whole = frames.iter().all(Option::is_some);
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (
                header::CACHE_CONTROL,
                if whole {
                    "private, max-age=86400"
                } else {
                    "no-store"
                },
            ),
        ],
        timeline_media::pack_frames(&frames),
    )
        .into_response())
}

// ---------------------------------------------------------------------------
// Footage that isn't here

async fn missing(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let state = blocking(move || missing_media::state(&app, &id, true)).await?;
    let state = state.ok_or_else(|| not_found("no such project"))?;
    Ok(json_text(StatusCode::OK, &state))
}

async fn missing_retry(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let state = missing_media::try_again(&app, &id).await;
    let state = state.ok_or_else(|| not_found("no such project"))?;
    Ok(json_text(StatusCode::OK, &state))
}

async fn missing_without(
    State(app): State<Arc<App>>,
    Path((id, media)): Path<(String, String)>,
) -> ApiResult<Response> {
    let state = blocking(move || {
        missing_media::go_without(&app, &id, &media).map_err(|why| match why {
            Without::NoProject => not_found("no such project"),
            Without::NoMedia => not_found("That file isn't in this project."),
            Without::Failed(error) => failed(error),
        })?;
        missing_media::state(&app, &id, false).ok_or_else(|| not_found("no such project"))
    })
    .await??;
    Ok(json_text(StatusCode::OK, &state))
}

pub(crate) mod readiness;

async fn footage_ready(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> ApiResult<Response> {
    let waiting = query_param(&query.unwrap_or_default(), "waiting").as_deref() == Some("1");
    let result = readiness::readiness(&app, &id, waiting).await?;
    app.blocks.wait_for_footage(
        &id,
        waiting && result.get("done").and_then(Value::as_bool) == Some(false),
    );
    Ok(json_text(StatusCode::OK, &result))
}

// ---------------------------------------------------------------------------
// The sound library

/// `Query<{ #[serde(default)] refresh: bool }>`: the last `refresh` given.
fn refresh_query(query: &str) -> ApiResult<bool> {
    let last = query
        .split('&')
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (key == "refresh").then_some(value)
        })
        .next_back();
    match last {
        None => Ok(false),
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(_) => Err(bad_query(
            "refresh: provided string was not `true` or `false`",
        )),
    }
}

async fn library_list(
    State(app): State<Arc<App>>,
    RawQuery(query): RawQuery,
) -> ApiResult<Response> {
    let refresh = refresh_query(query.as_deref().unwrap_or(""))?;
    let listing = library::list(&app, refresh)
        .await
        .map_err(|error| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, error))?;
    Ok(Json(&*listing).into_response())
}

/// Downloads a library sound (the first time) and adds it to the project's media.
async fn library_import(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let bytes = json_bytes(request).await?;
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if !value.is_object() {
        return Err(bad_shape(format!(
            "invalid type: {}, expected struct LibraryImportBody",
            kind_of(&value)
        )));
    }
    let body = Body::parse(&bytes)?;
    // Each field's kind first, in name order, then what's missing.
    body.string("origin")?;
    body.string("sound")?;
    let origin = body.required_string("origin")?;
    let sound = body.required_string("sound")?;
    let media = library::import_sound(&app, &id, &sound, &origin)
        .await
        .map_err(bad)?;
    let found = blocking(move || app.store.get(&id)).await?;
    let live = found.ok_or_else(|| not_found("no such project"))?;
    let project =
        serde_json::to_value(&*live.project).map_err(|error| failed(error.to_string()))?;
    Ok(json_text(
        StatusCode::OK,
        &json!({"media": media, "project": project, "rev": live.rev}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_read_as_axum_reads_a_u64() {
        assert_eq!(u64_query("12").unwrap(), 12);
        assert_eq!(u64_query("+12").unwrap(), 12);
        assert_eq!(u64_query("99999999999999999999999").unwrap(), u64::MAX);
        assert!(u64_query("").is_err());
        assert!(u64_query("1.5").is_err());
    }

    #[test]
    fn refresh_is_the_last_one_given() {
        assert!(!refresh_query("").unwrap());
        assert!(refresh_query("refresh=false&refresh=true").unwrap());
        assert!(!refresh_query("refresh=true&refresh=false").unwrap());
        assert!(refresh_query("refresh=yes").is_err());
    }
}

#[cfg(test)]
mod drive_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use axum::body::to_bytes;
    use std::time::Duration;
    use tower::ServiceExt;

    #[tokio::test]
    async fn a_silent_file_leaves_status_import_and_missing_media_responsive() {
        let home = tempfile::tempdir().unwrap();
        let mut config = crate::Config::new(home.path());
        config.port = 0;
        let app = App::open(&config).unwrap();
        let bad = std::path::PathBuf::from("/Volumes/edit-test-silent-file/camera.mp4");
        let good = home.path().join("working.mp4");
        std::fs::write(&good, "footage").unwrap();
        let mut project =
            edit_core::Project::new("disk".into(), "Drive".into(), Default::default());
        project.media.push(
            serde_json::from_value(json!({
                "id":"m1","name":"camera.mp4","path":bad,"kind":"video","duration":1
            }))
            .unwrap(),
        );
        project.media.push(
            serde_json::from_value(json!({
                "id":"m2","name":"working.mp4","path":good,"kind":"video","duration":1
            }))
            .unwrap(),
        );
        project.clips.push(
            serde_json::from_value(json!({
                "id":"c1","track":"v1","start":0,"duration":30,"type":"video","media":"m1"
            }))
            .unwrap(),
        );
        app.store.put(project, "test").unwrap();

        let pause = crate::drives::pause_stat(bad.clone(), good);
        assert!(crate::drives::answering(&bad), "the drive's root answers");
        let router = routes().with_state(app.clone());
        let body = json!({"paths":[bad]});
        let ask = |method, route, body: Option<Value>| {
            let request = Request::builder()
                .method(method)
                .uri(route)
                .header(header::CONTENT_TYPE, "application/json")
                .body(body.map_or_else(axum::body::Body::empty, |value| {
                    axum::body::Body::from(value.to_string())
                }))
                .unwrap();
            let router = router.clone();
            async move {
                let response = router.oneshot(request).await.unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
                serde_json::from_slice::<Value>(&bytes).unwrap()
            }
        };
        let began = std::time::Instant::now();
        let (status, import, missing, healthy) =
            tokio::time::timeout(crate::drives::FILE_CHECK + Duration::from_secs(1), async {
                tokio::join!(
                    ask(Method::GET, "/api/projects/disk/media-status", None),
                    ask(Method::POST, "/api/projects/disk/import", Some(body)),
                    ask(Method::GET, "/api/projects/disk/missing", None),
                    async {
                        let request = Request::builder()
                            .uri("/api/projects/disk/media/m2/proxy")
                            .body(axum::body::Body::empty())
                            .unwrap();
                        let response = router.clone().oneshot(request).await.unwrap();
                        assert!(began.elapsed() < Duration::from_secs(1));
                        response.status()
                    },
                )
            })
            .await
            .unwrap();
        assert_eq!(healthy, StatusCode::OK);
        assert_eq!(status["media"]["m1"]["proxy"], "waiting");
        assert!(status["media"]["m1"]["error"]
            .as_str()
            .unwrap()
            .contains("drive isn't answering"));
        assert_eq!(import["added"], json!([]));
        assert!(import["errors"][0]
            .as_str()
            .unwrap()
            .contains("drive isn't answering"));
        assert_eq!(missing["missing"], json!([]));
        assert!(missing["unavailable"][0]["why"]
            .as_str()
            .unwrap()
            .contains("drive isn't answering"));
        assert!(app.jobs.list().iter().all(|job| job.kind != "media"));
        assert!(!crate::drives::answering(&bad));

        pause.release();
        let restored = ask(Method::GET, "/api/projects/disk/missing", None);
        tokio::time::timeout(Duration::from_secs(1), async {
            while !crate::drives::present(&bad).await.unwrap_or(false) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let restored = restored.await;
        assert_eq!(restored["missing"], json!([]));
        assert!(restored.get("unavailable").is_none());
    }
}
