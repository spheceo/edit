//! Projects (routes.ts): list, create, read, save, delete; a frame drawn by
//! the engine in-process; exports. Plus three routes the Bun server never
//! had, for agents and the `edit` command: `/patch` (a save of what
//! changed, the PUT's `patch` on its own route), `/undo` and `/redo` (the
//! server-side change log, changes.rs, which the MCP's `undo_changes` reads).
//! The page's ⌘Z stays the page's own.
//!
//!   GET    /api/projects                      {projects: [summary]}
//!   POST   /api/projects                      {name, style?, width?, height?, fps?, person?, channel?, form?, compilation?} → {rev, project}
//!   GET    /api/projects/{id}                 {rev, project}
//!   PUT    /api/projects/{id}                 {base_rev?, project | patch, origin?} → {rev}; 409 {error: "conflict", rev, project}
//!   POST   /api/projects/{id}/patch           {base_rev?, patch, origin?} → as PUT
//!   POST   /api/projects/{id}/undo            {revs?: [rev], back_to?: rev} → {rev, what}; none: the top of the undo stack
//!   POST   /api/projects/{id}/redo            {} → {rev, what}: the top of the redo stack (changes.rs `stack`)
//!   DELETE /api/projects/{id}                 {ok: true}
//!   GET    /api/projects/{id}/frame/{frame}   PNG (`?max=` longest side, `?v=` cacheable)
//!   POST   /api/projects/{id}/export          {path?, options?} → {path}
//!   GET    /api/projects/{id}/export          {export: {state, progress, path, error?} | null}
//!   POST   /api/projects/{id}/export/cancel   {cancelled}
//!   GET    /api/projects/{id}/exports         [record + on_disk, place, file_url, version, upload, revision, stale]

use std::sync::Arc;

use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use edit_core::{Project, Settings, Style};
use serde_json::{json, Value};

use crate::changes::{Undo, REDO_ORIGIN, UNDO_CHOSEN_ORIGIN, UNDO_ORIGIN};
use crate::http::body::{bad_shape, kind_of, Body};
use crate::http::error::{bad, bad_query, failed, not_found, ApiError, ApiResult};
use crate::http::host::query_param;
use crate::routes::{blocking, live_json, live_or_404, raw_json};
use crate::store::UpdateError;
use crate::App;

/// A request from the remote control (`edit` on another computer): a project made through it is the person's.
const FROM_AFAR: &str = "x-edit-from-afar";

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/projects", get(list).post(create))
        .route("/api/projects/{id}", get(read).put(save).delete(remove))
        .route("/api/projects/{id}/patch", post(patch))
        .route("/api/projects/{id}/undo", post(undo))
        .route("/api/projects/{id}/redo", post(redo))
        .route("/api/projects/{id}/frame/{frame}", get(frame))
        .route(
            "/api/projects/{id}/export",
            post(start_export).get(export_now),
        )
        .route("/api/projects/{id}/export/cancel", post(cancel_export))
        .route("/api/projects/{id}/exports", get(exports))
}

async fn list(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let projects = blocking(move || app.store.visible()).await?;
    Ok(Json(json!({ "projects": projects })).into_response())
}

/// The frame a style starts at: a Short is 9:16 unless asked otherwise.
fn settings_for(style: Style, body: &Body) -> ApiResult<Settings> {
    let base = if style == Style::Shorts {
        Settings {
            width: 1080,
            height: 1920,
            fps: 30,
            ntsc: false,
        }
    } else {
        Settings::default()
    };
    Ok(Settings {
        width: body.u32("width")?.unwrap_or(base.width),
        height: body.u32("height")?.unwrap_or(base.height),
        fps: body.u32("fps")?.unwrap_or(base.fps),
        ntsc: false,
    })
}

async fn create(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let from_afar = request.headers().contains_key(FROM_AFAR);
    let body = Body::read(request).await?;
    let name = body.required_string("name")?;
    let style = match body.value("style")? {
        None => Style::Bodycam,
        Some(Value::String(text)) => {
            serde_json::from_value(Value::String(text.clone())).map_err(|_| unknown_style(&text))?
        }
        Some(other) => {
            let said = match &other {
                Value::Null => "null".to_owned(),
                other => other.to_string(),
            };
            return Err(unknown_style(&said));
        }
    };
    let settings = settings_for(style, &body)?;
    // A test project unless a person started it (Home's New project says so), or it came through remote control.
    let person = body.boolean("person")?.unwrap_or(from_afar);
    // A channel supplies the style and default format (channels.rs).
    if let Some(channel) = body.string("channel")? {
        let made =
            crate::channels::create_channel_project(&app, &body, &name, &channel, settings, person);
        return made.await;
    }
    if !crate::kinds::may_start(style, app.store.signed.granted().as_deref()) {
        let kind = format!("edit.{}", crate::kinds::style_name(style));
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            crate::kinds::cant_make(&kind),
        ));
    }
    let live = blocking(move || {
        let live = app
            .store
            .create_as(&name, style, settings, !person)
            .map_err(bad)?;
        app.store.set_active(&live.project.id);
        Ok::<_, ApiError>(live)
    })
    .await??;
    Ok(live_json(&live))
}

fn unknown_style(given: &str) -> ApiError {
    bad_shape(format!(
        "style: unknown variant `{given}`, expected one of `bodycam`, `interrogation`, `courtroom`, `commentary`, `shorts`"
    ))
}

async fn read(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let live = blocking(move || {
        let live = live_or_404(&app, &id)?;
        app.store.set_active(&id);
        // Each file's thumbnails, waveform and previews made in the background if they aren't yet (media.rs).
        app.media.ensure_project(&live.project);
        Ok::<_, ApiError>(live)
    })
    .await??;
    Ok(live_json(&live))
}

/// The 409 a save made against an older revision gets: the revision and project as they are now.
fn conflict(rev: u64, json: &str) -> Response {
    raw_json(
        StatusCode::CONFLICT,
        format!(r#"{{"error":"conflict","rev":{rev},"project":{json}}}"#),
    )
}

async fn save(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    put(app, id, body).await
}

async fn patch(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    if body.has("project") {
        return Err(bad_shape(
            "unknown field `project`, expected `base_rev`, `patch` or `origin`",
        ));
    }
    if !body.has("patch") {
        return Err(bad_shape("missing field `patch`"));
    }
    put(app, id, body).await
}

/// A save (routes.ts `putProject`): the whole project, or what changed (`patch`) against the revision it was made from.
async fn put(app: Arc<App>, id: String, body: Body) -> ApiResult<Response> {
    let base_rev = body.u64("base_rev")?;
    let origin = body.string("origin")?.unwrap_or_default();
    let whole = match body.raw("project") {
        None => None,
        Some(raw) => {
            let value: Value = serde_json::from_str(raw.get())
                .map_err(|error| bad_shape(format!("project: {error}")))?;
            if !value.is_object() {
                return Err(bad_shape(format!(
                    "project: invalid type: {}, expected struct Project",
                    kind_of(&value)
                )));
            }
            Some(raw.get().to_owned())
        }
    };
    let patch = if whole.is_none() {
        body.value("patch")?
    } else {
        None
    };
    blocking(move || {
        let project: Project = match (whole, patch) {
            (Some(text), _) => crate::store::parse(&text)
                .map_err(|error| bad_shape(format!("project: {error}")))?,
            (None, Some(patch)) => {
                let live = live_or_404(&app, &id)?;
                if base_rev.is_some_and(|base| base != live.rev) {
                    return Ok(conflict(live.rev, &live.json));
                }
                let misfit =
                    |error: String| bad(format!("that change doesn't fit the project: {error}"));
                let mut value = serde_json::to_value(&*live.project)
                    .map_err(|error| failed(error.to_string()))?;
                edit_core::patch::apply(&mut value, &patch).map_err(misfit)?;
                serde_json::from_value(value).map_err(|error| misfit(error.to_string()))?
            }
            (None, None) => return Err(bad_shape("missing field `project`")),
        };
        match app.store.replace(&id, base_rev, project, &origin) {
            Ok(live) => Ok(Json(json!({ "rev": live.rev })).into_response()),
            Err(UpdateError::NotFound(_)) => Err(not_found("no such project")),
            Err(UpdateError::Invalid(why)) => Err(bad(why)),
            // A cloud project someone else is editing.
            Err(UpdateError::Refused(why)) => Err(ApiError::new(StatusCode::LOCKED, why)),
            Err(UpdateError::Conflict(_, live)) => Ok(conflict(live.rev, &live.json)),
        }
    })
    .await?
}

async fn undo(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::optional(request).await?;
    let chosen = body.has("revs") || body.has("back_to");
    let which = match body.value("revs")? {
        Some(Value::Array(revs)) => Undo::Revs(
            revs.iter()
                .map(|rev| {
                    rev.as_u64().ok_or_else(|| {
                        bad_shape(format!(
                            "revs: invalid type: {}, expected u64",
                            kind_of(rev)
                        ))
                    })
                })
                .collect::<ApiResult<_>>()?,
        ),
        Some(Value::Null) | None => match body.u64("back_to")? {
            Some(back_to) => Undo::BackTo(back_to),
            None => Undo::Last,
        },
        Some(other) => {
            return Err(bad_shape(format!(
                "revs: invalid type: {}, expected a sequence",
                kind_of(&other)
            )))
        }
    };
    undone(
        app,
        id,
        which,
        if chosen {
            UNDO_CHOSEN_ORIGIN
        } else {
            UNDO_ORIGIN
        },
    )
    .await
}

async fn redo(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    undone(app, id, Undo::Redo, REDO_ORIGIN).await
}

async fn undone(
    app: Arc<App>,
    id: String,
    which: Undo,
    origin: &'static str,
) -> ApiResult<Response> {
    blocking(move || {
        live_or_404(&app, &id)?;
        let what = crate::changes::undo(&app.store, &id, which, origin).map_err(bad)?;
        let rev = live_or_404(&app, &id)?.rev;
        Ok(Json(json!({ "rev": rev, "what": what })).into_response())
    })
    .await?
}

async fn remove(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let gone = blocking(move || {
        if let Some(why) = app.store.unavailable(&id) {
            return Err(ApiError::new(StatusCode::FORBIDDEN, why));
        }
        Ok(app.store.delete(&id))
    })
    .await??;
    if !gone {
        return Err(not_found("no such project"));
    }
    Ok(Json(json!({ "ok": true })).into_response())
}

/// A `u32` query value, refused as axum's `Query` refused it.
fn u32_query(query: Option<&str>, name: &str) -> ApiResult<Option<u32>> {
    let Some(value) = query.and_then(|query| query_param(query, name)) else {
        return Ok(None);
    };
    value
        .parse::<u32>()
        .map(Some)
        .map_err(|error| bad_query(&error.to_string()))
}

async fn frame(
    State(app): State<Arc<App>>,
    Path((id, frame)): Path<(String, String)>,
    RawQuery(query): RawQuery,
) -> ApiResult<Response> {
    let text = frame.trim_end_matches(".png");
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(bad("frame must be a number"));
    }
    let number = text
        .strip_prefix('+')
        .unwrap_or(text)
        .parse::<i64>()
        .map_err(|_| bad("frame must be a number"))?;
    let max = u32_query(query.as_deref(), "max")?;
    let keep = query
        .as_deref()
        .is_some_and(|query| query_param(query, "v").is_some());
    let live = {
        let app = Arc::clone(&app);
        blocking(move || live_or_404(&app, &id)).await??
    };
    // A coded effect whose render isn't of its code yet is drawn live from its code (effects/live.rs).
    let (images, drawn_live) =
        crate::render::frames_with_effects(&app, &live, vec![number], max.unwrap_or(0))
            .await
            .map_err(failed)?;
    let image = images
        .into_iter()
        .next()
        .ok_or_else(|| failed("the frame didn't render"))?;
    let png = blocking(move || edit_engine::render::encode_png(&image))
        .await?
        .map_err(failed)?;
    let mut response = ([(header::CONTENT_TYPE, "image/png")], png).into_response();
    // `v` names the project's version: a picture of it can be kept, so a revisit renders nothing.
    // Not one drawn live: its code changes without the project's version.
    if keep && !drawn_live {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("private, max-age=86400"),
        );
    }
    Ok(response)
}

async fn start_export(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::optional(request).await?;
    let path = body.string("path")?;
    body.boolean("drive")?;
    body.boolean("keepLocal")?;
    body.string("watermark")?;
    if body
        .string("language")?
        .is_some_and(|language| !language.is_empty())
    {
        return Err(ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "an export in another language is made by the Bun server until Slice 3",
        ));
    }
    let asked = body.value("options")?;
    if let Some(asked) = asked.as_ref().filter(|asked| !asked.is_object()) {
        return Err(bad_shape(format!(
            "options: invalid type: {}, expected struct ExportOptions",
            kind_of(asked)
        )));
    }
    let options = crate::exports::options_of(asked.as_ref())
        .map_err(|error| bad_shape(format!("options: {error}")))?;
    let path = blocking(move || {
        let live = live_or_404(&app, &id)?;
        let output = match path.filter(|path| !path.trim().is_empty()) {
            Some(path) => crate::files::expand_home(&path),
            None => crate::exports::default_export_path(app.store.home(), &live.project),
        };
        crate::exports::start(&app, &id, options, &output).map_err(bad)
    })
    .await??;
    Ok(Json(json!({ "path": path.to_string_lossy() })).into_response())
}

async fn export_now(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    let now = app
        .exports
        .now(&id)
        .map(|activity| crate::exports::shown(&activity));
    Json(json!({ "export": now })).into_response()
}

async fn cancel_export(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    Json(json!({ "cancelled": app.exports.cancel(&id) })).into_response()
}

async fn exports(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    let rows = blocking(move || crate::exports::exports_of(&app, &id)).await?;
    Ok(Json(Value::Array(rows)).into_response())
}
