//! Channels and groups (channels.ts), watermarks (channel_marks.ts), an older
//! edit prepared for a channel (routes.ts `/prepare`, channel_move.ts),
//! what each person has seen (seen.ts) and Home's Done (later.ts).
//!
//!   GET    /api/channels                {channels, groups, teacher}
//!   GET    /api/channels/voices         {voices, used}
//!   GET    /api/channels/board?url=     {trello}: a Trello board from a link (a teacher's)
//!   GET    /api/channels/resolve?url=   {channel}: what YouTube says, not saved
//!   POST   /api/channels                {url} or {title} → {channel} (a teacher's)
//!   POST   /api/channels/{key}/link     {url} → {channel}: a placeholder linked to its YouTube channel
//!   GET    /api/channels/{key}          {channel, taught, group, addons, teacher}
//!   PUT    /api/channels/{key}          {narration?, style?, compilation?, lanes?, label?, watermark?, watermarkLook?, trello?, competitors?} → {channel}
//!   DELETE /api/channels/{key}          put away (its teaching kept)
//!   POST   /api/channels/{key}/restore  brought back
//!   GET    /api/channels/{key}/videos?order=top|recent   {channel, videos}
//!   POST   /api/channels/{key}/projects/{id}   an edit moved onto the channel
//!   GET    /api/groups/{key}            {group, taught, teacher}
//!   POST   /api/groups                  {channels, from} → {group}
//!   PUT    /api/groups/{key}            {lanes} → {group}
//!   DELETE /api/groups/{key}            put away
//!   POST   /api/groups/{key}/channels   {channel} → {group}
//!   DELETE /api/groups/{key}/channels/{channel}
//!   POST   /api/groups/{key}/move       {item}
//!   GET    /api/watermarks?project=     what the Export dialog offers
//!   GET    /api/channels/{key}/watermark[/preview], POST …/watermark[/preview]
//!   POST   /api/projects/{id}/prepare   {channel?} → {state}
//!   POST   /api/activity                {key, event, at} → {ok}, deliberate visits and work
//!   GET    /api/seen                    {on, seen};   POST {key, at?} → {ok}
//!   GET    /api/later                   {entries};    POST {key, done | back}

use std::sync::Arc;

use axum::body::to_bytes;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{header, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Map, Value};

use crate::channel_marks::{self, PreviewAsk};
use crate::channels::{
    self, archived_of, key_of, mutation, need_cloud, need_teacher, query, title_of,
};
use crate::http::body::Body;
use crate::http::error::{bad, failed, ApiError, ApiResult};
use crate::http::host::query_param;
use crate::routes::blocking;
use crate::{diag, App};

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/channels", get(list).post(add))
        .route("/api/channels/voices", get(voices))
        .route("/api/channels/board", get(board))
        .route("/api/channels/resolve", get(resolve))
        .route(
            "/api/channels/{key}",
            get(read).put(change).delete(put_away),
        )
        .route("/api/channels/{key}/link", post(link))
        .route("/api/channels/{key}/restore", post(restore))
        .route("/api/channels/{key}/videos", get(videos))
        .route("/api/channels/{key}/projects/{id}", post(move_project))
        .route(
            "/api/channels/{key}/watermark",
            get(watermark_picture).post(upload_watermark),
        )
        .route(
            "/api/channels/{key}/watermark/preview",
            get(preview_saved).post(preview_given),
        )
        .route("/api/groups", post(make_group))
        .route(
            "/api/groups/{key}",
            get(read_group).put(change_group).delete(put_group_away),
        )
        .route("/api/groups/{key}/channels", post(add_to_group))
        .route(
            "/api/groups/{key}/channels/{channel}",
            axum::routing::delete(take_out_of_group),
        )
        .route("/api/groups/{key}/move", post(move_into_group))
        .route("/api/watermarks", get(watermarks))
        .route("/api/projects/{id}/prepare", post(prepare))
        .route("/api/activity", post(mark_activity))
        .route("/api/seen", get(seen).post(mark_seen))
        .route("/api/later", get(later).post(mark_later))
        .merge(crate::avatars::routes())
}

fn ok(value: Value) -> Response {
    Json(value).into_response()
}

fn param(query: Option<&str>, name: &str) -> Option<String> {
    query.and_then(|query| query_param(query, name))
}

async fn list(State(app): State<Arc<App>>) -> ApiResult<Response> {
    if !channels::enabled(&app) {
        return Ok(ok(
            json!({ "channels": [], "groups": [], "teacher": false }),
        ));
    }
    let listed = channels::list(&app, false).await?;
    // One given since this token was issued: a fresh token, so its work isn't refused meanwhile.
    let keys: Vec<String> = listed.iter().map(|one| key_of(one).to_owned()).collect();
    let fresh = Arc::clone(&app);
    tokio::spawn(async move {
        channels::token_carries(&fresh, &keys).await;
    });
    crate::skills::refresh(&app).await;
    let shown: Vec<Value> = listed.into_iter().map(channels::with_made).collect();
    Ok(ok(json!({
        "channels": shown,
        "groups": app.channels.known_groups(),
        "teacher": channels::teacher(&app),
    })))
}

async fn voices(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let listing = channels::voices(&app).await?;
    let given = if channels::enabled(&app) {
        match channels::list(&app, false).await {
            Ok(listed) => listed,
            Err(_) => app
                .channels
                .known()
                .into_iter()
                .filter(|one| !archived_of(one))
                .collect(),
        }
    } else {
        Vec::new()
    };
    Ok(ok(json!({
        "voices": listing.get("voices").cloned().unwrap_or_else(|| json!([])),
        "used": channels::used_voices(&given),
    })))
}

async fn board(State(app): State<Arc<App>>, RawQuery(raw): RawQuery) -> ApiResult<Response> {
    need_teacher(&app)?;
    let link = param(raw.as_deref(), "url")
        .unwrap_or_default()
        .trim()
        .to_owned();
    if link.is_empty() {
        return Err(bad("url: a link to the Trello board."));
    }
    let mut route = reqwest::Url::parse("http://relay/v1/ideas/trello/board")
        .map_err(|error| bad(error.to_string()))?;
    route.query_pairs_mut().append_pair("url", &link);
    let path = format!("{}?{}", route.path(), route.query().unwrap_or_default());
    let found = channels::relay_get(&app, &path, "the Trello board").await?;
    Ok(ok(json!({
        "trello": {
            "boardId": found.get("id").cloned().unwrap_or(Value::Null),
            "name": found.get("name").cloned().unwrap_or(Value::Null),
            "url": found.get("url").cloned().unwrap_or(Value::Null),
            "lanes": found.get("lanes").cloned().unwrap_or_else(|| json!([])),
        }
    })))
}

async fn resolve(State(app): State<Arc<App>>, RawQuery(raw): RawQuery) -> ApiResult<Response> {
    need_cloud(&app)?;
    let url = param(raw.as_deref(), "url").unwrap_or_default();
    Ok(ok(
        json!({ "channel": channels::resolve(&app, &url).await? }),
    ))
}

fn nonempty(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
}

async fn add(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    need_teacher(&app)?;
    let body = Body::read(request).await?;
    let title = body.value("title")?;
    let url = body.value("url")?;
    if let (Some(Value::String(title)), None) = (&title, &url) {
        if title.trim().is_empty() {
            return Err(bad("title: the placeholder's name."));
        }
        let channel = mutation(&app, "channels:addPlaceholder", json!({ "title": title })).await?;
        diag::info(
            "channels",
            &format!(
                "{} ({}) added as a placeholder",
                title_of(&channel),
                key_of(&channel)
            ),
        );
        app.channels.forget();
        channels::token_carries(&app, &[key_of(&channel).to_owned()]).await;
        return Ok(ok(json!({ "channel": channel })));
    }
    let Some(url) = nonempty(url.as_ref()) else {
        return Err(bad("url: a link to the channel."));
    };
    let youtube = channels::resolve(&app, url).await?;
    let channel = mutation(&app, "channels:saveChannel", json!({ "youtube": youtube })).await?;
    diag::info(
        "channels",
        &format!("{} ({}) added", title_of(&channel), key_of(&channel)),
    );
    app.channels.forget();
    channels::token_carries(&app, &[key_of(&channel).to_owned()]).await;
    Ok(ok(json!({ "channel": channel })))
}

async fn link(
    State(app): State<Arc<App>>,
    Path(key): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    need_teacher(&app)?;
    let body = Body::read(request).await?;
    let url = body.value("url")?;
    let Some(url) = nonempty(url.as_ref()) else {
        return Err(bad("url: a link to the YouTube channel."));
    };
    let youtube = channels::resolve(&app, url).await?;
    let channel = mutation(
        &app,
        "channels:linkChannel",
        json!({ "key": key, "youtube": youtube }),
    )
    .await?;
    diag::info(
        "channels",
        &format!(
            "{} linked to {} on YouTube",
            key_of(&channel),
            title_of(&channel)
        ),
    );
    app.channels.forget();
    Ok(ok(json!({ "channel": channel })))
}

async fn videos(
    State(app): State<Arc<App>>,
    Path(key): Path<String>,
    RawQuery(raw): RawQuery,
) -> ApiResult<Response> {
    need_cloud(&app)?;
    let Some(channel) = channels::get(&app, &key).await? else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            format!("no channel {key}"),
        ));
    };
    let Some(youtube) = channel.get("youtubeId").and_then(Value::as_str) else {
        let why = if channel.get("masked") == Some(&Value::Bool(true)) {
            format!(
                "{}'s videos aren't shown to your account.",
                title_of(&channel)
            )
        } else {
            format!("{} isn't on YouTube yet.", title_of(&channel))
        };
        return Err(bad(why));
    };
    let order = if param(raw.as_deref(), "order").as_deref() == Some("recent") {
        "recent"
    } else {
        "top"
    };
    Ok(ok(channels::videos_of(&app, youtube, order, 25).await?))
}

/// Dec 18: The port allowed a channel change during a turn, changing the agent's teaching mid-edit.
fn check_move_turn(app: &App, id: &str) -> ApiResult<()> {
    if app
        .agent
        .running_projects()
        .iter()
        .any(|project| project == id)
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Its agent is working: move it once the turn is done.",
        ));
    }
    Ok(())
}

async fn move_project(
    State(app): State<Arc<App>>,
    Path((key, id)): Path<(String, String)>,
) -> ApiResult<Response> {
    let found = {
        let (app, id) = (Arc::clone(&app), id.clone());
        blocking(move || app.store.get(&id)).await?
    };
    let Some(found) = found else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "This edit isn't on this computer: open it here once, then move it.",
        ));
    };
    check_move_turn(&app, &id)?;
    let has_channel = found
        .project
        .channel
        .as_deref()
        .is_some_and(|channel| !channel.is_empty());
    if !has_channel {
        let channel = channels::active_channel(&app, &key).await?;
        if !channels::token_carries(&app, &[key_of(&channel).to_owned()]).await {
            return Err(ApiError::new(StatusCode::FORBIDDEN, channels::NOT_GIVEN));
        }
        let moved = channels::convert(&app, &id, &channel).await?;
        return Ok(ok(json!({ "project": moved })));
    }
    need_teacher(&app)?;
    let channel = channels::get(&app, &key)
        .await?
        .filter(|channel| !archived_of(channel))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("no channel {key}")))?;
    let channel_key = key_of(&channel).to_owned();
    let title = title_of(&channel).to_owned();
    let moved = {
        let app = Arc::clone(&app);
        blocking(move || {
            check_move_turn(&app, &id)?;
            app.store
                .update(&id, "channel", |project| {
                    project.channel = Some(channel_key.clone());
                    Ok(())
                })
                .map_err(bad)
        })
        .await??
    };
    app.channels.forget();
    diag::info(
        "channels",
        &format!("{} moved onto {title}", moved.0.project.name),
    );
    Ok(ok(
        json!({ "project": { "id": moved.0.project.id, "channel": moved.0.project.channel } }),
    ))
}

async fn read(State(app): State<Arc<App>>, Path(key): Path<String>) -> ApiResult<Response> {
    need_cloud(&app)?;
    let Some(channel) = channels::get(&app, &key).await? else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            format!("no channel {key}"),
        ));
    };
    let own = key_of(&channel).to_owned();
    let group = match channel.get("group").and_then(Value::as_str) {
        Some(group_key) => {
            let listed = query(&app, "groups:listGroups", json!({ "archived": true })).await;
            let known = app.channels.known();
            listed
                .ok()
                .and_then(|listed| {
                    listed
                        .as_array()?
                        .iter()
                        .find(|one| one.get("key").and_then(Value::as_str) == Some(group_key))
                        .cloned()
                })
                .map(|mut found| {
                    let kept: Vec<Value> = found
                        .get("channels")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter(|one| {
                            let key = one.as_str().unwrap_or_default();
                            key == own
                                || !known
                                    .iter()
                                    .any(|known| key_of(known) == key && archived_of(known))
                        })
                        .cloned()
                        .collect();
                    if let Some(fields) = found.as_object_mut() {
                        fields.insert("channels".to_owned(), Value::Array(kept));
                    }
                    found
                })
        }
        None => None,
    };
    let taught = channels::taught_of(&app, &own).await?;
    let group = match group {
        Some(mut group) => {
            let group_key = group
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let taught = channels::taught_of(&app, &group_key).await?;
            if let Some(fields) = group.as_object_mut() {
                fields.insert("taught".to_owned(), taught);
            }
            group
        }
        None => Value::Null,
    };
    tokio::join!(channels::refresh(&app), crate::skills::refresh(&app));
    Ok(ok(json!({
        "channel": channels::with_made(channel),
        "taught": taught,
        "group": group,
        "addons": crate::addons::names_on(&own),
        "teacher": channels::teacher(&app),
    })))
}

async fn change(
    State(app): State<Arc<App>>,
    Path(key): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    need_teacher(&app)?;
    let body = Body::read(request).await?;
    let mut args = Map::new();
    args.insert("key".to_owned(), Value::String(key));
    if let Some(narration) = body.value("narration")? {
        args.insert("narration".to_owned(), channels::narration_of(&narration)?);
    }
    if let Some(style) = body.value("style")? {
        let fine = style.is_null() || style.as_str().is_some_and(channels::known_style);
        if !fine {
            return Err(bad(format!(
                "style is one of {}, or null for its narration's",
                channels::style_values()
            )));
        }
        args.insert("style".to_owned(), style);
    }
    if let Some(compilation) = body.value("compilation")? {
        if !compilation.is_boolean() {
            return Err(bad("compilation is true or false"));
        }
        args.insert("compilation".to_owned(), compilation);
    }
    if let Some(lanes) = body.value("lanes")? {
        let Some(given) = lanes.as_object() else {
            return Err(bad("lanes is {ideas?, thumbnails?, script?, edit?}"));
        };
        let mut kept = Map::new();
        for lane in channels::LANES {
            match given.get(lane) {
                None => {}
                Some(Value::String(text)) => {
                    kept.insert(lane.to_owned(), Value::String(text.clone()));
                }
                Some(_) => return Err(bad(format!("lanes.{lane} is its description"))),
            }
        }
        args.insert("lanes".to_owned(), Value::Object(kept));
    }
    if let Some(label) = body.value("label")? {
        if !label.is_string() {
            return Err(bad("label is what someone allowed only its label sees"));
        }
        args.insert("label".to_owned(), label);
    }
    if let Some(watermark) = body.value("watermark")? {
        let fine = watermark.is_null() || watermark.as_str().is_some_and(|id| !id.is_empty());
        if !fine {
            return Err(bad(
                "watermark is its picture's Drive id in the Watermarks folder, or null for none",
            ));
        }
        args.insert("watermark".to_owned(), watermark);
    }
    if let Some(look) = body.value("watermarkLook")? {
        let look = channel_marks::look_of(&look)?;
        args.insert(
            "watermarkLook".to_owned(),
            look.map_or(Value::Null, |look| {
                serde_json::to_value(look).unwrap_or(Value::Null)
            }),
        );
    }
    if let Some(trello) = body.value("trello")? {
        args.insert("trello".to_owned(), channels::trello_of(&trello)?);
    }
    if let Some(competitors) = body.value("competitors")? {
        if !competitors.is_string() {
            return Err(bad("competitors is the team's list, as text"));
        }
        args.insert("competitors".to_owned(), competitors);
    }
    let channel = mutation(&app, "channels:setChannel", Value::Object(args)).await?;
    app.channels.forget();
    Ok(ok(json!({ "channel": channel })))
}

async fn put_away(State(app): State<Arc<App>>, Path(key): Path<String>) -> ApiResult<Response> {
    need_teacher(&app)?;
    mutation(
        &app,
        "channels:archiveChannel",
        json!({ "key": key, "archived": true }),
    )
    .await?;
    app.channels.forget();
    Ok(ok(json!({ "ok": true })))
}

async fn restore(State(app): State<Arc<App>>, Path(key): Path<String>) -> ApiResult<Response> {
    need_cloud(&app)?;
    let Some(mut channel) = channels::get(&app, &key).await? else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "That channel isn't in Edit, or isn't shown to your account: ask an admin to give it to you.",
        ));
    };
    if !archived_of(&channel) {
        return Ok(ok(json!({ "channel": channel })));
    }
    if channel.get("masked") == Some(&Value::Bool(true)) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Only someone who sees this channel in full can bring it back: ask an admin.",
        ));
    }
    let channel_key = key_of(&channel).to_owned();
    mutation(
        &app,
        "channels:archiveChannel",
        json!({ "key": channel_key, "archived": false }),
    )
    .await?;
    app.channels.forget();
    diag::info(
        "channels",
        &format!("{} ({channel_key}) brought back", title_of(&channel)),
    );
    if let Some(fields) = channel.as_object_mut() {
        fields.insert("archived".to_owned(), Value::Bool(false));
    }
    Ok(ok(json!({ "channel": channel })))
}

/// A group changed: the channels read again at the next ask.
fn changed(app: &App) {
    app.channels.forget();
}

async fn read_group(State(app): State<Arc<App>>, Path(key): Path<String>) -> ApiResult<Response> {
    need_cloud(&app)?;
    let groups = query(&app, "groups:listGroups", json!({})).await?;
    let group = groups
        .as_array()
        .and_then(|groups| {
            groups
                .iter()
                .find(|one| one.get("key").and_then(Value::as_str) == Some(key.as_str()))
        })
        .cloned()
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("no group {key}")))?;
    let taught = channels::taught_of(&app, &key).await?;
    Ok(ok(
        json!({ "group": group, "taught": taught, "teacher": channels::teacher(&app) }),
    ))
}

async fn make_group(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    need_teacher(&app)?;
    let body = Body::read(request).await?;
    let given = body.value("channels")?;
    let from = body.value("from")?;
    let keys = given
        .as_ref()
        .and_then(Value::as_array)
        .filter(|keys| keys.iter().all(Value::is_string));
    let (Some(keys), Some(Value::String(from))) = (keys, from) else {
        return Err(bad(
            "{channels: [keys], from: the channel whose style it starts from}",
        ));
    };
    let group = mutation(
        &app,
        "groups:makeGroup",
        json!({ "channels": keys, "from": from }),
    )
    .await?;
    let made: Vec<&str> = group
        .get("channels")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    diag::info(
        "channels",
        &format!(
            "group {} made of {}, from {from}'s style",
            group.get("key").and_then(Value::as_str).unwrap_or_default(),
            made.join(", ")
        ),
    );
    changed(&app);
    Ok(ok(json!({ "group": group })))
}

async fn change_group(
    State(app): State<Arc<App>>,
    Path(key): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    need_teacher(&app)?;
    let body = Body::read(request).await?;
    let mut args = Map::new();
    args.insert("key".to_owned(), Value::String(key));
    if let Some(lanes) = body.value("lanes")? {
        let fine = lanes
            .as_object()
            .is_some_and(|lanes| lanes.values().all(Value::is_string));
        if !fine {
            return Err(bad("lanes is {ideas?, thumbnails?, script?, edit?}"));
        }
        args.insert("lanes".to_owned(), lanes);
    }
    let group = mutation(&app, "groups:setGroup", Value::Object(args)).await?;
    changed(&app);
    Ok(ok(json!({ "group": group })))
}

async fn put_group_away(
    State(app): State<Arc<App>>,
    Path(key): Path<String>,
) -> ApiResult<Response> {
    need_teacher(&app)?;
    mutation(&app, "groups:archiveGroup", json!({ "key": key })).await?;
    diag::info(
        "channels",
        &format!("group {key} put away, its channels each with a copy of its teaching"),
    );
    changed(&app);
    Ok(ok(json!({ "ok": true })))
}

async fn add_to_group(
    State(app): State<Arc<App>>,
    Path(key): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    need_teacher(&app)?;
    let body = Body::read(request).await?;
    let Some(Value::String(channel)) = body.value("channel")? else {
        return Err(bad("channel is a channel's key"));
    };
    let group = mutation(
        &app,
        "groups:addChannel",
        json!({ "key": key, "channel": channel }),
    )
    .await?;
    changed(&app);
    Ok(ok(json!({ "group": group })))
}

async fn take_out_of_group(
    State(app): State<Arc<App>>,
    Path((key, channel)): Path<(String, String)>,
) -> ApiResult<Response> {
    need_teacher(&app)?;
    let left = mutation(
        &app,
        "groups:removeChannel",
        json!({ "key": key, "channel": channel }),
    )
    .await?;
    diag::info(
        "channels",
        &format!("{channel} taken out of group {key} with a copy of its teaching"),
    );
    changed(&app);
    Ok(ok(left))
}

async fn move_into_group(
    State(app): State<Arc<App>>,
    Path(_key): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    need_teacher(&app)?;
    let body = Body::read(request).await?;
    let Some(Value::String(item)) = body.value("item")? else {
        return Err(bad("item is a channel's own item's key"));
    };
    let moved = mutation(&app, "groups:moveIntoGroup", json!({ "item": item })).await?;
    changed(&app);
    Ok(ok(moved))
}

// ── Watermarks ──

async fn watermarks(State(app): State<Arc<App>>, RawQuery(raw): RawQuery) -> ApiResult<Response> {
    let id = param(raw.as_deref(), "project").filter(|id| !id.is_empty());
    let channel = match id {
        Some(id) => {
            let app = Arc::clone(&app);
            blocking(move || app.store.get(&id).map(|live| live.project.channel.clone()))
                .await?
                .flatten()
        }
        None => None,
    };
    let (given, ()) = tokio::join!(
        channel_marks::pictures(&app, false),
        channels::refresh(&app)
    );
    let given = given.map_err(failed)?;
    let home = app.store.home().to_path_buf();
    let picked = blocking(move || channel_marks::share_watermarks(&home)).await?;
    Ok(ok(channel_marks::offer_for(
        &app,
        channel.as_deref(),
        &given,
        &picked,
    )?))
}

async fn watermark_picture(
    State(app): State<Arc<App>>,
    Path(key): Path<String>,
) -> ApiResult<Response> {
    let channel = channels::read(&app, &key).await?;
    let path = channel_marks::channel_picture(&app, &channel)
        .await
        .map_err(failed)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "This channel has no watermark."))?;
    let kind = match path.extension().and_then(|ext| ext.to_str()) {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        _ => "image/png",
    };
    let reading = path.clone();
    let bytes = blocking(move || std::fs::read(&reading))
        .await?
        .map_err(|error| failed(error.to_string()))?;
    Ok((
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "private, max-age=300"),
        ],
        bytes,
    )
        .into_response())
}

/// A request's bytes, at most `limit` (413 past it).
async fn bytes_of(request: Request, limit: usize) -> ApiResult<Vec<u8>> {
    to_bytes(request.into_body(), limit)
        .await
        .map(|bytes| bytes.to_vec())
        .map_err(|_| {
            ApiError::plain(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Failed to buffer the request body: length limit exceeded",
            )
        })
}

async fn upload_watermark(
    State(app): State<Arc<App>>,
    Path(key): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    need_teacher(&app)?;
    let bytes = bytes_of(request, channel_marks::UPLOAD_LIMIT).await?;
    let channel = channel_marks::upload_watermark(&app, &key, bytes).await?;
    Ok(ok(json!({ "channel": channel })))
}

/// The preview's options from its query: numbers checked, `motion` true or false.
fn preview_ask(raw: Option<&str>) -> ApiResult<PreviewAsk> {
    let number = |name: &str| -> ApiResult<Option<f64>> {
        match param(raw, name).filter(|value| !value.is_empty()) {
            None => Ok(None),
            Some(value) => value
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|value| value.is_finite())
                .map(Some)
                .ok_or_else(|| bad(format!("{name} must be a number"))),
        }
    };
    let motion = match param(raw, "motion").as_deref() {
        None | Some("") => None,
        Some("true" | "1") => Some(true),
        Some("false" | "0") => Some(false),
        Some(_) => return Err(bad("motion must be true or false")),
    };
    Ok(PreviewAsk {
        bytes: None,
        opacity: number("opacity")?,
        size: number("size")?,
        speed: number("speed")?,
        motion,
        project: param(raw, "project").filter(|id| !id.is_empty()),
        time: number("time")?,
        frame: number("frame")?,
        max_side: number("max_size")?,
    })
}

fn js_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        #[allow(clippy::cast_possible_truncation)]
        let whole = value as i64;
        whole.to_string()
    } else {
        value.to_string()
    }
}

fn preview_response(preview: channel_marks::Preview) -> Response {
    let mut response = (
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        preview.png,
    )
        .into_response();
    let headers = response.headers_mut();
    let mut set = |name: &'static str, value: String| {
        if let Ok(value) = HeaderValue::from_str(&value) {
            headers.insert(HeaderName::from_static(name), value);
        }
    };
    set("x-edit-watermark-frame", preview.frame.to_string());
    set("x-edit-watermark-time", js_number(preview.time));
    set(
        "x-edit-watermark-look",
        serde_json::to_string(&preview.look).unwrap_or_default(),
    );
    if let Some((id, name)) = preview.project {
        set("x-edit-watermark-project", id);
        let encoded: String = url_encode(&name);
        set("x-edit-watermark-project-name", encoded);
    }
    response
}

/// `encodeURIComponent`.
fn url_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

async fn preview_saved(
    State(app): State<Arc<App>>,
    Path(key): Path<String>,
    RawQuery(raw): RawQuery,
) -> ApiResult<Response> {
    let channel = channels::read(&app, &key).await?;
    let ask = preview_ask(raw.as_deref())?;
    Ok(preview_response(
        channel_marks::preview(&app, &channel, ask).await?,
    ))
}

async fn preview_given(
    State(app): State<Arc<App>>,
    Path(key): Path<String>,
    RawQuery(raw): RawQuery,
    request: Request,
) -> ApiResult<Response> {
    let channel = channels::read(&app, &key).await?;
    let bytes = bytes_of(request, channel_marks::UPLOAD_LIMIT).await?;
    let ask = PreviewAsk {
        bytes: Some(bytes),
        ..preview_ask(raw.as_deref())?
    };
    Ok(preview_response(
        channel_marks::preview(&app, &channel, ask).await?,
    ))
}

// ── An older edit prepared for a channel ──

async fn prepare(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::optional(request).await?;
    let choice = body.value("channel")?;
    Ok(ok(channels::prepare_edit(&app, &id, choice).await?))
}

// ── Seen and Done ──

fn seen_key(key: &str) -> bool {
    key_with(key, &["edit", "script", "idea"])
}

fn later_key(key: &str) -> bool {
    key_with(key, &["edit", "script", "idea", "card"])
}

fn key_with(key: &str, kinds: &[&str]) -> bool {
    let Some((kind, id)) = key.split_once(':') else {
        return false;
    };
    kinds.contains(&kind)
        && (1..=120).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// Whether a failure of the seen marks was said since they last worked: once, not every poll.
static SEEN_WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn seen_failed(doing: &str, message: &str) {
    if !SEEN_WARNED.swap(true, std::sync::atomic::Ordering::AcqRel) {
        diag::warn(
            "seen",
            &format!("seen: {doing}: {message} (Home shows no New or Changed until it answers)"),
        );
    }
}

async fn seen(State(app): State<Arc<App>>) -> Response {
    let off = json!({ "on": false, "seen": {} });
    if !app.cloud.enabled() {
        return ok(off);
    }
    match app.cloud.query("edit:listSeen", &json!({})).await {
        Ok(rows) => {
            let mut seen = Map::new();
            for row in rows.as_array().into_iter().flatten() {
                if let (Some(key), Some(at)) = (
                    row.get("key")
                        .and_then(Value::as_str)
                        .filter(|key| seen_key(key)),
                    row.get("at").filter(|at| at.is_number()),
                ) {
                    seen.insert(key.to_owned(), at.clone());
                }
            }
            SEEN_WARNED.store(false, std::sync::atomic::Ordering::Release);
            ok(json!({ "on": true, "seen": seen }))
        }
        Err(failure) => {
            seen_failed("listing", &failure.message());
            ok(off)
        }
    }
}

/// Keep the local clock even without a connection. A late retry from another
/// window can't shorten the grace period or move it to the time of reconnect.
fn record_activity(home: &std::path::Path, id: &str, at: u64) -> Result<(), String> {
    static OPENED: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _held = OPENED.lock();
    let file = home.join("opened.json");
    let mut times = match crate::files::read_state(&file)? {
        Some(Value::Object(saved)) => saved,
        None => Map::new(),
        _ => return Err("Couldn't read the local project activity.".to_owned()),
    };
    if times.get(id).and_then(Value::as_u64).unwrap_or(0) >= at {
        return Ok(());
    }
    times.insert(id.to_owned(), json!(at));
    let bytes = serde_json::to_vec(&times).map_err(|e| e.to_string())?;
    crate::files::write_atomic(&file, &bytes).map_err(|e| e.to_string())
}

async fn mark_activity(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let key = body
        .string("key")?
        .filter(|key| key_with(key, &["edit", "script"]))
        .ok_or_else(|| bad("Expected an edit or script key."))?;
    let event = body
        .string("event")?
        .filter(|event| matches!(event.as_str(), "open" | "work"))
        .ok_or_else(|| bad("Expected open or work."))?;
    let at = body
        .u64("at")?
        .filter(|at| *at > 0)
        .ok_or_else(|| bad("Expected the time of the event."))?
        .min(crate::files::now_ms());
    if let Some(id) = key.strip_prefix("edit:") {
        let (home, id) = (app.store.home().to_owned(), id.to_owned());
        if let Err(error) = blocking(move || record_activity(&home, &id, at)).await? {
            diag::warn("activity", &error);
        }
    }
    let args = json!({ "key": key, "event": event, "at": at });
    // Not yet in the cloud (its first save is still to come): the browser keeps the visit and sends it again.
    let marked = !app.cloud.enabled()
        || app
            .cloud
            .mutation("edit:markActivity", &args)
            .await
            .is_ok_and(|answer| answer.get("missing") != Some(&Value::Bool(true)));
    Ok(ok(json!({ "ok": marked })))
}

async fn mark_seen(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let key = body.value("key")?;
    let Some(key) = key
        .as_ref()
        .and_then(Value::as_str)
        .filter(|key| seen_key(key))
    else {
        return Err(bad("key is edit:, script: or idea: and an id."));
    };
    let at = body
        .value("at")?
        .filter(|at| at.as_f64().is_some_and(f64::is_finite));
    if !app.cloud.enabled() {
        return Ok(ok(json!({ "ok": false })));
    }
    let args = match at {
        Some(at) => json!({ "key": key, "at": at }),
        None => json!({ "key": key }),
    };
    let marked = match app.cloud.mutation("edit:markSeen", &args).await {
        Ok(_) => {
            SEEN_WARNED.store(false, std::sync::atomic::Ordering::Release);
            true
        }
        Err(failure) => {
            seen_failed(&format!("marking {key}"), &failure.message());
            false
        }
    };
    Ok(ok(json!({ "ok": marked })))
}

async fn later(State(app): State<Arc<App>>) -> ApiResult<Response> {
    if !app.cloud.enabled() {
        return Ok(ok(json!({ "entries": [] })));
    }
    let rows = app
        .cloud
        .query("edit:listLater", &json!({}))
        .await
        .map_err(|failure| {
            diag::warn("later", &format!("done: list: {}", failure.message()));
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                format!("Done didn't load: {}", failure.message()),
            )
        })?;
    let entries: Vec<Value> = rows
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let key = row.get("key").and_then(Value::as_str).filter(|key| later_key(key))?;
            let at = row.get("at").filter(|at| at.is_number())?;
            if row.get("done") != Some(&Value::Bool(true)) {
                return None;
            }
            let by = row
                .get("by")
                .filter(|by| by.get("name").is_some_and(Value::is_string))
                .map_or(Value::Null, |by| {
                    let sub = match by.get("sub") {
                        Some(Value::String(sub)) => sub.clone(),
                        Some(Value::Null) | None => String::new(),
                        Some(other) => other.to_string(),
                    };
                    json!({
                        "sub": sub,
                        "name": by["name"],
                        "picture": by.get("picture").filter(|picture| picture.is_string()).cloned().unwrap_or(Value::Null),
                    })
                });
            Some(json!({ "key": key, "until": null, "done": true, "at": at, "by": by }))
        })
        .collect();
    Ok(ok(json!({ "entries": entries })))
}

async fn mark_later(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    if !app.cloud.enabled() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Sign in to mark things done: Done is the team's, kept in the cloud.",
        ));
    }
    let body = Body::read(request).await?;
    let key = body.value("key")?;
    let Some(key) = key
        .as_ref()
        .and_then(Value::as_str)
        .filter(|key| later_key(key))
    else {
        return Err(bad("key is edit:, script:, idea: or card: and an id."));
    };
    let back = body.value("back")? == Some(Value::Bool(true));
    let done = body.value("done")? == Some(Value::Bool(true));
    if !back && !done {
        return Err(bad("say done: true, or back: true."));
    }
    let asked = if back {
        app.cloud
            .mutation("edit:clearLater", &json!({ "key": key }))
            .await
    } else {
        app.cloud
            .mutation("edit:setLater", &json!({ "key": key, "done": true }))
            .await
    };
    if let Err(failure) = asked {
        let doing = if back { "move back" } else { "mark done" };
        diag::warn(
            "later",
            &format!("done: {doing} {key}: {}", failure.message()),
        );
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            format!("Done didn't take it: {}", failure.message()),
        ));
    }
    Ok(ok(if back {
        json!({ "key": key, "back": true })
    } else {
        let mut result = json!({ "key": key, "done": true });
        if let Some(project) = key.strip_prefix("edit:") {
            if let Some(moved) = crate::script::trello::follow(&app, project, true).await {
                crate::script::store::object(&mut result).insert("trello".into(), moved);
            }
        }
        result
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::asked;

    #[test]
    fn keys_are_checked() {
        assert!(seen_key("edit:p1-2"));
        assert!(!seen_key("card:abc"));
        assert!(later_key("card:abc"));
        assert!(!later_key("edit:"));
        assert!(!later_key("edit:a b"));
    }

    #[test]
    fn names_are_encoded_as_the_page_decodes_them() {
        assert_eq!(url_encode("Sam's case #1"), "Sam's%20case%20%231");
    }

    #[test]
    fn asked_is_used_for_relay_words() {
        assert_eq!(asked("offline").status, StatusCode::SERVICE_UNAVAILABLE);
    }
}
