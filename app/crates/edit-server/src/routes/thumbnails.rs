//! Thumbnails' HTTP API (thumbnails/routes.ts), for the same people as ideas (an `ideas.*` capability or a channel
//! given to them; an admin, or nobody signed in, has everything): the list, a thumbnail's page (its layers, its
//! images, the chat with Claude), the library of overlays, the fonts, and the page headless Chrome draws on.
//!
//!   GET    /api/thumbnails                          {thumbnails}: the rows of the ones theirs
//!   POST   /api/thumbnails                          {title?, brief?, channel?} → {id}
//!   GET    /api/thumbnails/renderer                 the page Chrome draws on (thumbnails/render.rs)
//!   GET    /api/thumbnails/fonts/{name}             a house font
//!   GET    /api/thumbnails/openart                  {credits, picture}: the team's OpenArt credits
//!   POST   /api/thumbnails/assets                   a picture (its bytes; ?name=&note=&kind=&id=) → {asset}: one of
//!                                                   the team's overlays added, or changed (the same id; the REC
//!                                                   overlay is `bodycam-rec`)
//!   GET    /api/thumbnails/assets/{asset}/file      an overlay's bytes
//!   GET    /api/thumbnails/{id}                     {thumb, rev, undone?}, its turn as it goes on this Mac
//!   PUT    /api/thumbnails/{id}                     {title?, brief?, quality?: {layers, value}}: the rest of the layout is Claude's
//!   DELETE /api/thumbnails/{id}
//!   POST   /api/thumbnails/{id}/chat                {text, images?, version?}
//!   POST   /api/thumbnails/{id}/comments            {x, y, text, version?}
//!   PUT    /api/thumbnails/{id}/comments/{comment}  {x?, y?, text?}
//!   DELETE /api/thumbnails/{id}/comments/{comment}
//!   POST   /api/thumbnails/{id}/versions/final      {version}
//!   POST   /api/thumbnails/{id}/versions/switch     {version}
//!   POST   /api/thumbnails/{id}/share               {version?} → {url}: that version on its review link
//!   POST   /api/thumbnails/{id}/stop                {stopped}
//!   POST   /api/thumbnails/{id}/images              a picture (its bytes; ?name=) → {image, thumb}
//!   GET    /api/thumbnails/{id}/images/{image} · files/{file} · render   a picture's bytes (an image's `?small`: as tall as a chat shows it)
//!
//! Claude's tools are served at /mcp/thumbnails/<token> (mcp/scoped.rs), for the turns on this Mac only.

use std::sync::Arc;

use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::http::error::{bad, not_found, ApiError, ApiResult};
use crate::http::host::query_param;
use crate::ideas::types::short_id;
use crate::ideas::{by, may_idea, may_ideas, workspaces_of};
use crate::routes::ideas::read_json;
use crate::team_docs::{now, Failure};
use crate::thumbnails::design::{
    add_comment, edit_comment, record, same_design, switch_version, take_final, with_quality,
};
use crate::thumbnails::types::{fresh, new_id, Render, ThumbImage, Thumbnail};
use crate::thumbnails::{assets, cloud, openart, render, review, run, size};
use crate::{channels, diag, App};

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/thumbnails", get(list).post(create))
        .route("/api/thumbnails/renderer", get(renderer))
        .route("/api/thumbnails/fonts/{name}", get(font))
        .route("/api/thumbnails/openart", get(openart_state))
        .route("/api/thumbnails/assets", post(add_asset))
        .route("/api/thumbnails/assets/{asset}/file", get(asset_file))
        .route("/api/thumbnails/{id}", get(page).put(patch).delete(remove))
        .route("/api/thumbnails/{id}/chat", post(chat))
        .route("/api/thumbnails/{id}/comments", post(add_comment_route))
        .route(
            "/api/thumbnails/{id}/comments/{comment}",
            put(edit_comment_route).delete(remove_comment),
        )
        .route("/api/thumbnails/{id}/versions/final", post(final_version))
        .route("/api/thumbnails/{id}/versions/switch", post(show_version))
        .route("/api/thumbnails/{id}/share", post(share))
        .route("/api/thumbnails/{id}/stop", post(stop))
        .route("/api/thumbnails/{id}/images", post(add_image))
        .route("/api/thumbnails/{id}/images/{image}", get(image))
        .route("/api/thumbnails/{id}/files/{file}", get(file))
        .route("/api/thumbnails/{id}/render", get(drawing))
}

const NO_THUMBNAILS: &str =
    "Your account can't make thumbnails yet: ask an admin for a channel at accounts.spheceo.com.";
/// A thumbnail's brief: what it's for, or its whole thumbnail guide (an idea's is a paragraph).
const GUIDE_MOST: usize = 2000;
const PICTURE_LIMIT: usize = 20 * 1024 * 1024;
/// How long the page's answer waits for its reviewers' comments, and Claude's turn does.
const REVIEW_PEEK: std::time::Duration = std::time::Duration::from_millis(1_500);
const REVIEW_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

fn guard(app: &App) -> ApiResult<()> {
    if may_ideas(app.store.signed.granted().as_deref()) {
        Ok(())
    } else {
        Err(ApiError::new(StatusCode::FORBIDDEN, NO_THUMBNAILS))
    }
}

/// A failure as the page says it: the cloud's refusals plainly, the relay's reason as it gave it.
fn failed(error: Failure) -> ApiError {
    match error {
        Failure::Missing(message) => not_found(message),
        Failure::Conflict(_) => ApiError::new(
            StatusCode::CONFLICT,
            "Someone else changed this thumbnail at the same moment: try again.",
        ),
        other => ApiError::new(StatusCode::BAD_GATEWAY, other.message()),
    }
}

fn gateway(message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_GATEWAY, message)
}

fn string_of<'a>(body: &'a Value, field: &str) -> Option<&'a str> {
    body.get(field).and_then(Value::as_str)
}

/// `String(value)` as the page's own words would show it.
fn shown(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_owned(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

fn trimmed(text: &str, most: usize) -> String {
    text.trim().chars().take(most).collect()
}

/// `{thumb, rev}` as the page reads a change.
fn answer(thumb: &Thumbnail, rev: i64) -> Response {
    Json(json!({ "thumb": thumb, "rev": rev })).into_response()
}

/// A person's change on a thumbnail; its own refusal is a bad request in its words, the cloud's a failure.
async fn change(
    app: &Arc<App>,
    id: &str,
    make: impl Fn(&mut Thumbnail) -> Result<bool, String> + Send + Sync + 'static,
) -> ApiResult<(Thumbnail, i64)> {
    let refused: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let noted = Arc::clone(&refused);
    let changed = app
        .thumbnails
        .docs
        .change(
            id,
            &by(app),
            Arc::new(move |thumb: &mut Thumbnail| {
                *noted.lock() = None;
                make(thumb).map_err(|message| {
                    *noted.lock() = Some(message.clone());
                    Failure::Said(message)
                })
            }),
            None,
        )
        .await;
    match changed {
        Ok(done) => Ok(done),
        Err(error) => match refused.lock().take() {
            Some(message) => Err(bad(message)),
            None => Err(failed(error)),
        },
    }
}

fn picture(bytes: Vec<u8>, kind: &str, cache: &str) -> Response {
    (
        [
            (header::CONTENT_TYPE, kind.to_owned()),
            (header::CACHE_CONTROL, cache.to_owned()),
        ],
        bytes,
    )
        .into_response()
}

const KEPT: &str = "private, max-age=86400";

async fn list(State(app): State<Arc<App>>) -> ApiResult<Response> {
    guard(&app)?;
    let rows = app.thumbnails.docs.list().await.map_err(failed)?;
    let given = app.store.signed.granted();
    // Only the workspaces this person works on (the cloud refuses the rest too); a channel's by the channel alone.
    let thumbnails: Vec<Value> = rows
        .into_iter()
        .filter(|row| {
            let channel = row
                .get("summary")
                .and_then(|summary| summary.get("channel"))
                .and_then(Value::as_str);
            let workspace = row
                .get("workspace")
                .and_then(Value::as_str)
                .unwrap_or("interrogation");
            may_idea(workspace, channel, given.as_deref())
        })
        .collect();
    Ok(Json(json!({ "thumbnails": thumbnails })).into_response())
}

async fn create(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    guard(&app)?;
    let body = read_json(request).await.unwrap_or_else(|_| json!({}));
    let channel = match string_of(&body, "channel").filter(|key| !key.is_empty()) {
        Some(key) => Some(channels::active_channel(&app, key).await?),
        None => None,
    };
    // The channel given is all a channel's thumbnail takes; one given since this token was issued, a fresh one first.
    if let Some(channel) = &channel {
        let key = channels::key_of(channel).to_owned();
        if !channels::token_carries(&app, std::slice::from_ref(&key)).await {
            return Err(ApiError::new(StatusCode::FORBIDDEN, channels::NOT_GIVEN));
        }
    }
    let who = by(&app);
    // A new one starts under a placeholder title ("Thumbnail 1", the next free number) until the person names it.
    let mut title = string_of(&body, "title")
        .map(|title| trimmed(title, 120))
        .unwrap_or_default();
    if title.is_empty() {
        let rows = app.thumbnails.docs.list().await.unwrap_or_else(|error| {
            diag::warn(
                "thumbnails",
                &format!(
                    "the team's thumbnails, for a free placeholder title: {}",
                    error.message()
                ),
            );
            Vec::new()
        });
        let taken: Vec<&str> = rows
            .iter()
            .filter_map(|row| {
                row.get("summary")
                    .and_then(|summary| summary.get("title"))
                    .and_then(Value::as_str)
            })
            .collect();
        let mut next = 1;
        while taken.contains(&format!("Thumbnail {next}").as_str()) {
            next += 1;
        }
        title = format!("Thumbnail {next}");
    }
    let brief = string_of(&body, "brief")
        .map(|brief| trimmed(brief, GUIDE_MOST))
        .unwrap_or_default();
    let mut thumb = fresh(&new_id("t"), &who, &title, &brief);
    // Its workspace, chosen for them: the one they work on, or Interrogation's for someone on both.
    thumb.workspace = Some(
        workspaces_of(app.store.signed.granted().as_deref())
            .first()
            .cloned()
            .unwrap_or_else(|| "interrogation".to_owned()),
    );
    thumb.channel = channel.as_ref().map(|one| channels::key_of(one).to_owned());
    let (made, _) = app
        .thumbnails
        .docs
        .create(thumb, &who, None)
        .await
        .map_err(failed)?;
    Ok(Json(json!({ "id": made.id })).into_response())
}

/// The page headless Chrome draws on (thumbnails/render.rs).
async fn renderer() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        render::page(),
    )
        .into_response()
}

async fn font(Path(name): Path<String>) -> ApiResult<Response> {
    let Some((_, bytes)) = assets::FONT_FILES.iter().find(|(file, _)| *file == name) else {
        return Err(not_found("No such font."));
    };
    let kind = if name.ends_with(".otf") {
        "font/otf"
    } else {
        "font/ttf"
    };
    // Read by a graphic's sandboxed frame too (render.rs): its origin is no one's, so the font says anyone may.
    Ok((
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "public, max-age=604800"),
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        ],
        bytes.to_vec(),
    )
        .into_response())
}

/// The team's OpenArt credits, all accounts together, and what a picture costs on the house's model.
async fn openart_state(State(app): State<Arc<App>>) -> ApiResult<Response> {
    guard(&app)?;
    let Some(credits) = openart::total_credits(&app).await else {
        return Err(gateway("OpenArt didn't answer."));
    };
    let list = openart::image_models(&app, None)
        .await
        .unwrap_or_else(|error| {
            diag::warn(
                "thumbnails",
                &format!("OpenArt's image models (the picture's cost isn't shown): {error}"),
            );
            Vec::new()
        });
    // No account can afford the house's model: the credits say so.
    let picked = run::pick_model(&list, false).ok().flatten();
    let picture = list
        .iter()
        .find(|one| Some(&one.id) == picked.as_ref())
        .and_then(|one| {
            one.credits
                .map(|cost| json!({ "model": one.name, "credits": cost }))
        });
    Ok(Json(json!({ "credits": credits, "picture": picture })).into_response())
}

async fn add_asset(
    State(app): State<Arc<App>>,
    RawQuery(query): RawQuery,
    request: Request,
) -> ApiResult<Response> {
    guard(&app)?;
    let query = query.unwrap_or_default();
    let name = clean_name(&query_param(&query, "name").unwrap_or_default(), "");
    if name.is_empty() {
        return Err(bad("Name the overlay."));
    }
    let id = query_param(&query, "id").unwrap_or_else(|| {
        crate::team_docs::replaced(crate::re!(r"[^a-z0-9]+"), &name.to_lowercase(), "-")
            .trim_matches('-')
            .to_owned()
    });
    let fair = |one: char| one.is_ascii_alphanumeric() || one == '-' || one == '_';
    if !(4..=80).contains(&id.len()) || !id.chars().all(fair) {
        return Err(bad("An asset's id is 4 to 80 letters, digits, - or _."));
    }
    let kind = query_param(&query, "kind").unwrap_or_else(|| "overlay".to_owned());
    if kind != "overlay" && kind != "sticker" {
        return Err(bad("An asset is an overlay or a sticker."));
    }
    let note = query_param(&query, "note").unwrap_or_default();
    let (bytes, content_type, extension) = picture_body(request).await?;
    if size::size_of(&bytes).is_none() {
        return Err(bad("That picture can't be read."));
    }
    let new = assets::NewAsset {
        id: &id,
        name: &name,
        note: &note,
        kind: &kind,
    };
    let asset = assets::add(&app, &new, bytes, &content_type, extension)
        .await
        .map_err(failed)?;
    Ok(Json(json!({ "asset": asset })).into_response())
}

async fn asset_file(State(app): State<Arc<App>>, Path(asset): Path<String>) -> ApiResult<Response> {
    let (bytes, kind) = assets::bytes_of(&app, &asset).await.map_err(failed)?;
    Ok(picture(bytes, kind, KEPT))
}

async fn page(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    guard(&app)?;
    let deleted = || not_found("This thumbnail was deleted.");
    let Some((thumb, _)) = app.thumbnails.docs.get(&id).await.map_err(failed)? else {
        return Err(deleted());
    };
    // What its reviewers said since, in this answer when they're quick to read and in the next one otherwise.
    review::sync(&app, &thumb, true, REVIEW_PEEK).await;
    let Some((thumb, rev)) = app.thumbnails.docs.get(&id).await.map_err(failed)? else {
        return Err(deleted());
    };
    let mut shown = serde_json::to_value(&thumb).map_err(|error| gateway(error.to_string()))?;
    // Going on a Mac that stopped renewing its lease: stopped, not "running" for good.
    if let Some(turn) = &thumb.run {
        let live = run::live_of(&app, &thumb.id);
        let mut run_value = match &live {
            Some(_) => serde_json::to_value(turn),
            None => serde_json::to_value(run::stale(turn)),
        }
        .map_err(|error| gateway(error.to_string()))?;
        if let (Some(Value::Object(live)), Some(object)) = (live, run_value.as_object_mut()) {
            object.extend(live);
        }
        if let Some(object) = shown.as_object_mut() {
            object.insert("run".to_owned(), run_value);
        }
    }
    let mut out = json!({ "thumb": shown, "rev": rev });
    if app.thumbnails.docs.take_undone(&thumb.id) {
        if let Some(object) = out.as_object_mut() {
            object.insert("undone".to_owned(), json!(true));
        }
    }
    Ok(Json(out).into_response())
}

/// The person's change: its title or brief (only what's given). The layout is Claude's.
async fn patch(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    guard(&app)?;
    let body = read_json(request).await?;
    let (title, brief) = (
        string_of(&body, "title").map(|title| trimmed(title, 120)),
        string_of(&body, "brief").map(|brief| trimmed(brief, GUIDE_MOST)),
    );
    let quality = body.get("quality").cloned();
    let who = by(&app);
    let (thumb, rev) = change(&app, &id, move |thumb| {
        if let Some(title) = &title {
            thumb.title = title.clone();
        }
        if let Some(brief) = &brief {
            thumb.brief = brief.clone();
        }
        if let Some(quality) = &quality {
            let next = with_quality(&thumb.design, quality)?;
            record(thumb, next, &who);
        }
        Ok(true)
    })
    .await?;
    Ok(answer(&thumb, rev))
}

async fn remove(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    guard(&app)?;
    run::stop(&app, &id);
    app.thumbnails
        .docs
        .remove(&id, &by(&app))
        .await
        .map_err(failed)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn chat(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    guard(&app)?;
    let body = read_json(request).await?;
    let images: Vec<String> = body
        .get("images")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .take(8)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let version = string_of(&body, "version").map(str::to_owned);
    if let Ok(Some((thumb, _))) = app.thumbnails.docs.get(&id).await {
        review::sync(&app, &thumb, false, REVIEW_WAIT).await;
    }
    match run::chat(
        &app,
        &id,
        string_of(&body, "text").unwrap_or(""),
        images,
        version,
    )
    .await
    {
        Ok(()) => Ok(Json(json!({ "ok": true })).into_response()),
        Err(Failure::Said(message))
            if ["Write what", "Keep the message", "Claude is"]
                .iter()
                .any(|start| message.starts_with(start)) =>
        {
            Err(bad(message))
        }
        Err(error) => Err(failed(error)),
    }
}

/// A comment pinned where the person clicked, on the version showing.
async fn add_comment_route(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    guard(&app)?;
    let body = read_json(request).await?;
    let who = by(&app);
    let number = |field: &str| {
        crate::thumbnails::design::js_number_of(body.get(field).unwrap_or(&Value::Null))
    };
    let (x, y) = (number("x"), number("y"));
    let text = string_of(&body, "text").unwrap_or("").to_owned();
    let version = string_of(&body, "version").map(str::to_owned);
    let (thumb, rev) = change(&app, &id, move |thumb| {
        add_comment(thumb, x, y, &text, &who, version.as_deref()).map(|_| true)
    })
    .await?;
    Ok(answer(&thumb, rev))
}

/// A comment's pin dragged to another spot, or its words changed.
async fn edit_comment_route(
    State(app): State<Arc<App>>,
    Path((id, comment)): Path<(String, String)>,
    request: Request,
) -> ApiResult<Response> {
    guard(&app)?;
    let body = read_json(request).await?;
    let (thumb, rev) = change(&app, &id, move |thumb| edit_comment(thumb, &comment, &body)).await?;
    Ok(answer(&thumb, rev))
}

async fn remove_comment(
    State(app): State<Arc<App>>,
    Path((id, comment)): Path<(String, String)>,
) -> ApiResult<Response> {
    guard(&app)?;
    let (thumb, rev) = change(&app, &id, move |thumb| {
        let Some(comments) = thumb.comments.as_mut() else {
            return Ok(false);
        };
        let before = comments.len();
        comments.retain(|one| one.id != comment);
        Ok(comments.len() != before)
    })
    .await?;
    Ok(answer(&thumb, rev))
}

/// The version that ships.
async fn final_version(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    guard(&app)?;
    let body = read_json(request).await?;
    let wanted = body.get("version").cloned();
    let (thumb, rev) = change(&app, &id, move |thumb| {
        let refused = || format!("No version {} to take as final.", shown(wanted.as_ref()));
        let Some(version) = wanted.as_ref().and_then(Value::as_str) else {
            return Err(refused());
        };
        take_final(thumb, version).map(|_| true).ok_or_else(refused)
    })
    .await?;
    Ok(answer(&thumb, rev))
}

/// Another version showing.
async fn show_version(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    guard(&app)?;
    let body = read_json(request).await?;
    let wanted = body.get("version").cloned();
    let (thumb, rev) = change(&app, &id, move |thumb| {
        let version = wanted.as_ref().and_then(Value::as_str);
        let known = version.is_some_and(|version| {
            thumb
                .versions
                .iter()
                .flatten()
                .any(|one| one.id == version || one.name == version)
        });
        let (true, Some(version)) = (known, version) else {
            return Err(format!("No version {} to show.", shown(wanted.as_ref())));
        };
        // The one showing already: nothing to change (the page may be a step behind Claude's own switching).
        Ok(switch_version(thumb, version).is_some())
    })
    .await?;
    Ok(answer(&thumb, rev))
}

/// The version being looked at, on the thumbnail's review link.
async fn share(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    guard(&app)?;
    let body = read_json(request).await.unwrap_or_else(|_| json!({}));
    let url = review::share(&app, &id, string_of(&body, "version"))
        .await
        .map_err(failed)?;
    Ok(Json(json!({ "url": url })).into_response())
}

async fn stop(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    guard(&app)?;
    Ok(Json(json!({ "stopped": run::stop(&app, &id) })).into_response())
}

/// A picture's name as the images list shows it: without its extension or odd marks.
fn clean_name(name: &str, fallback: &str) -> String {
    let stem = crate::team_docs::replaced(crate::re!(r"(?i)\.[a-z0-9]{2,5}$"), name, "");
    let words = crate::team_docs::replaced(crate::re!(r"[^\p{L}\p{N} _-]+"), &stem, " ");
    let out: String = words.trim().chars().take(80).collect();
    if out.is_empty() {
        fallback.to_owned()
    } else {
        out
    }
}

/// A picture sent as the request's body: its bytes, type and extension.
async fn picture_body(request: Request) -> ApiResult<(Vec<u8>, String, &'static str)> {
    let kind = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_owned();
    let extension = match kind.as_str() {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        _ => return Err(bad("Add a JPEG, PNG or WebP picture.")),
    };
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
    if declared.is_some_and(|length| length > PICTURE_LIMIT) {
        return Err(too_big());
    }
    let bytes = axum::body::to_bytes(request.into_body(), PICTURE_LIMIT)
        .await
        .map_err(|_| too_big())?
        .to_vec();
    Ok((bytes, kind, extension))
}

async fn add_image(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    request: Request,
) -> ApiResult<Response> {
    guard(&app)?;
    let (bytes, kind, extension) = picture_body(request).await?;
    let Some((width, height)) = size::size_of(&bytes) else {
        return Err(bad("That picture can't be read."));
    };
    let who = by(&app);
    let key = cloud::put(&app, &id, bytes.clone(), &kind, extension)
        .await
        .map_err(gateway)?;
    // The chat shows it, and Claude reads it, a moment from now: neither waits to download it again.
    if let Err(error) = assets::keep(&app.store.cache_dir(), &key, &bytes) {
        crate::diag::warn("thumbnails", &format!("keeping {key} here: {error}"));
    }
    let name = query_param(query.as_deref().unwrap_or(""), "name").unwrap_or_default();
    let image = ThumbImage {
        id: short_id(),
        name: clean_name(&name, "picture"),
        key,
        from: "upload".to_owned(),
        width: f64::from(width),
        height: f64::from(height),
        at: now(),
        by: who,
        ..ThumbImage::default()
    };
    let added = image.clone();
    let (thumb, _) = change(&app, &id, move |thumb| {
        thumb.add_images([added.clone()]);
        Ok(true)
    })
    .await?;
    Ok(Json(json!({ "image": image, "thumb": thumb })).into_response())
}

async fn image(
    State(app): State<Arc<App>>,
    Path((id, image)): Path<(String, String)>,
    RawQuery(query): RawQuery,
) -> ApiResult<Response> {
    let found = app.thumbnails.docs.get(&id).await.map_err(failed)?;
    let Some(image) = found.as_ref().and_then(|(thumb, _)| thumb.image(&image)) else {
        return Err(not_found("That picture isn't with this thumbnail."));
    };
    if query.as_deref() == Some("small") {
        let (bytes, kind) = assets::small(&app, &image.key).await.map_err(failed)?;
        return Ok(picture(bytes, kind, KEPT));
    }
    let bytes = assets::cached(&app, &image.key).await.map_err(failed)?;
    Ok(picture(bytes, assets::type_of(&image.key), KEPT))
}

/// A picture Claude showed in the chat (a look, a comparison), kept in the thumbnail's folder.
async fn file(
    State(app): State<Arc<App>>,
    Path((id, file)): Path<(String, String)>,
) -> ApiResult<Response> {
    if !crate::team_docs::matches(crate::re!(r"^[a-f0-9]{24}\.(png|jpg|webp|gif)$"), &file)
        || !crate::team_docs::matches(crate::re!(r"(?i)^[a-z0-9-]+$"), &id)
    {
        return Err(not_found("No such picture."));
    }
    let key = format!("edit/thumbnails/{id}/{file}");
    let bytes = assets::cached(&app, &key).await.map_err(failed)?;
    Ok(picture(bytes, assets::type_of(&key), KEPT))
}

/// The thumbnail as last drawn; drawn here and kept when it changed with nobody's page open to draw it (Claude's
/// undo, another Mac), or its kept drawing is gone from the cloud.
async fn drawing(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    guard(&app)?;
    let Some((thumb, _)) = app.thumbnails.docs.get(&id).await.map_err(failed)? else {
        return Err(not_found("This thumbnail was deleted."));
    };
    if let Some(render) = &thumb.render {
        match assets::cached(&app, &render.key).await {
            Ok(kept) => return Ok(picture(kept, assets::type_of(&render.key), KEPT)),
            Err(Failure::Missing(_)) => {}
            Err(error) => return Err(failed(error)),
        }
    }
    if thumb.design.layers.is_empty() {
        return Err(not_found("Nothing on it yet."));
    }
    let (bytes, _) = render::draw(&app, &thumb.id, &thumb.design, render::Options::default())
        .await
        .map_err(gateway)?;
    let key = cloud::put(&app, &thumb.id, bytes.clone(), "image/png", "png")
        .await
        .map_err(gateway)?;
    let (before, design) = (
        thumb.render.as_ref().map(|render| render.key.clone()),
        thumb.design.clone(),
    );
    change(&app, &thumb.id, move |fresh| {
        let moved = fresh
            .render
            .as_ref()
            .is_some_and(|render| Some(&render.key) != before.as_ref());
        if moved || !same_design(&fresh.design, &design) {
            return Ok(false);
        }
        fresh.render = Some(Render {
            key: key.clone(),
            at: now(),
        });
        Ok(true)
    })
    .await?;
    Ok(picture(bytes, "image/png", "private, no-cache"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_names_are_cleaned() {
        assert_eq!(clean_name("My house (2).JPEG", "picture"), "My house  2");
        assert_eq!(clean_name("???.png", "picture"), "picture");
        assert_eq!(shown(None), "undefined");
    }
}
