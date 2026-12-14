//! Ideas' HTTP API (ideas/routes.ts), for someone with an `ideas.*` capability or a channel given to them (an admin,
//! or nobody signed in, has everything): Home's Ideas section, a new idea from links, the idea page (its titles,
//! guide, pictures, the chat with Claude), sending it to the board and making the changes reviewers ask for there.
//!
//!   GET    /api/ideas/workspaces                   {workspaces}
//!   GET    /api/ideas                              Home: {ideas, changes, lanes, workspaces, boardError}
//!   POST   /api/ideas                              {links, steer?, summary?, footage?, workspace?, channel?}
//!   POST   /api/ideas/from-card                    {card, workspace?}: an existing card as an idea
//!   GET    /api/ideas/{id}                         the page: {idea, rev, place, problems, guideProblem, style, …}
//!   PUT    /api/ideas/{id}                         a person's change (only the fields given)
//!   DELETE /api/ideas/{id}
//!   POST   /api/ideas/{id}/repackage               {improve?, changes?, steer?}
//!   POST   /api/ideas/{id}/chat                    {text, images?}
//!   POST   /api/ideas/{id}/stop                    {stopped}
//!   POST   /api/ideas/{id}/comments                the card's comments read again
//!   POST   /api/ideas/{id}/send                    {lane, anyway?}: a card on the board
//!   POST   /api/ideas/{id}/update-card             the card rewritten from the idea
//!   POST   /api/ideas/{id}/images · chat-images    a picture (its bytes; ?name=)
//!   GET    /api/ideas/{id}/images/{image} · chat-images/{image} · files/{file}   a picture's bytes
//!   GET    /api/ideas/frames/{token}/video.mp4     the case's video for FFmpeg (frames.rs; the token is the key)
//!
//! Claude's tools are served at /mcp/ideas/<token> (mcp/scoped.rs), for the runs on this Mac only.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Map, Value};

use crate::http::error::{bad, not_found, ApiError, ApiResult};
use crate::http::host::query_param;
use crate::ideas::policy::{
    clean_guide, clean_title, guide_problem, js_len, length_style, title_problem,
};
use crate::ideas::run::{self, Options};
use crate::ideas::types::{
    footage_in, footage_kind, fresh, short_id, workspace_name, Card, Changes, Duplicate, Footage,
    Fresh, Idea, Image, Source, Title, WORKSPACES,
};
use crate::ideas::{
    board, by, cloud, frames, may_idea, may_ideas, may_workspace, sources, workspaces_of, youtube,
};
use crate::team_docs::{now, Failure};
use crate::team_lanes::{self, Teaching};
use crate::{channels, diag, kinds, App};

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route(frames::FORWARD_ROUTE, get(frames::forward))
        .route("/api/ideas/workspaces", get(workspaces))
        .route("/api/ideas", get(home).post(create))
        .route("/api/ideas/from-card", post(from_card))
        .route("/api/ideas/{id}", get(page).put(patch).delete(remove))
        .route("/api/ideas/{id}/repackage", post(repackage))
        .route("/api/ideas/{id}/chat", post(chat))
        .route("/api/ideas/{id}/stop", post(stop))
        .route("/api/ideas/{id}/comments", post(comments))
        .route("/api/ideas/{id}/send", post(send))
        .route("/api/ideas/{id}/update-card", post(update_card))
        .route("/api/ideas/{id}/images", post(add_image))
        .route("/api/ideas/{id}/chat-images", post(add_chat_image))
        .route("/api/ideas/{id}/chat-images/{image}", get(chat_image))
        .route("/api/ideas/{id}/files/{file}", get(file))
        .route("/api/ideas/{id}/images/{image}", get(image))
}

const NO_IDEAS: &str = "Your account can't work on ideas yet: an admin can give you Interrogation or bodycam ideas at accounts.spheceo.com.";
const PICTURE_LIMIT: usize = 16 * 1024 * 1024;
const JSON_LIMIT: usize = 2 * 1024 * 1024;

fn guard(app: &App) -> ApiResult<()> {
    if may_ideas(app.store.signed.granted().as_deref()) {
        Ok(())
    } else {
        Err(ApiError::new(StatusCode::FORBIDDEN, NO_IDEAS))
    }
}

fn guard_workspace(app: &App, workspace: &str) -> ApiResult<()> {
    if may_workspace(workspace, app.store.signed.granted().as_deref()) {
        return Ok(());
    }
    Err(ApiError::new(
        StatusCode::FORBIDDEN,
        format!(
            "Your account can't work on {} ideas: an admin can give you them at accounts.spheceo.com.",
            workspace_name(workspace)
        ),
    ))
}

/// Refuses an idea that isn't theirs: of a channel not given to them, or of a workspace they don't work on.
fn guard_idea(app: &App, idea: &Idea) -> ApiResult<()> {
    if kinds::on_channel(idea.channel.as_deref()) {
        if !may_idea(
            &idea.workspace,
            idea.channel.as_deref(),
            app.store.signed.granted().as_deref(),
        ) {
            return Err(ApiError::new(StatusCode::FORBIDDEN, "This idea is for a channel you haven't been given: an admin can give you it at accounts.spheceo.com."));
        }
        return Ok(());
    }
    guard_workspace(app, &idea.workspace)
}

/// Refuses an idea that isn't theirs (an idea that's gone is the route's to say).
async fn guard_id(app: &Arc<App>, id: &str) -> ApiResult<()> {
    guard(app)?;
    if let Ok(Some((idea, _))) = app.ideas.docs.get(id).await {
        guard_idea(app, &idea)?;
    }
    Ok(())
}

/// A failure as the page says it: the cloud's refusals plainly, the relay's reason as it gave it.
fn failed(error: Failure) -> ApiError {
    match error {
        Failure::Missing(message) => not_found(message),
        Failure::Conflict(_) => ApiError::new(
            StatusCode::CONFLICT,
            "Someone else changed this idea at the same moment: try again.",
        ),
        other => ApiError::new(StatusCode::BAD_GATEWAY, other.message()),
    }
}

/// The workspace a request names: interrogation when it names none.
fn workspace_in(given: Option<&Value>) -> ApiResult<String> {
    match given {
        None | Some(Value::Null) => Ok("interrogation".to_owned()),
        Some(Value::String(text)) if text.is_empty() => Ok("interrogation".to_owned()),
        Some(Value::String(text)) if WORKSPACES.contains(&text.as_str()) => Ok(text.clone()),
        Some(Value::String(text)) => Err(bad(format!("There are no {text} ideas."))),
        Some(_) => Err(bad("There are no such ideas.")),
    }
}

/// A JSON body, as readJson reads it.
pub(crate) async fn read_json(request: Request) -> ApiResult<Value> {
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
    let bytes = axum::body::to_bytes(request.into_body(), JSON_LIMIT)
        .await
        .map_err(|_| too_big())?;
    serde_json::from_slice(&bytes).map_err(|error| {
        ApiError::plain(
            StatusCode::BAD_REQUEST,
            format!("Failed to parse the request body as JSON: {error}"),
        )
    })
}

fn too_big() -> ApiError {
    ApiError::plain(
        StatusCode::PAYLOAD_TOO_LARGE,
        "Failed to buffer the request body: length limit exceeded",
    )
}

fn string_of<'a>(body: &'a Value, field: &str) -> Option<&'a str> {
    body.get(field).and_then(Value::as_str)
}

fn new_id() -> String {
    format!(
        "i{}-{}",
        now(),
        short_id().chars().take(6).collect::<String>()
    )
}

/// The links in what was pasted: YouTube videos and web pages, each once, in order.
pub fn links_in(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let Some(links) = crate::re!(r#"https?://[^\s<>"'\])]+"#) else {
        return out;
    };
    for found in links.find_iter(text) {
        let link = found
            .as_str()
            .trim_end_matches(['.', ',', ';', ':', '!', '?']);
        let key = match youtube::video_id(link) {
            Some(id) => format!("https://www.youtube.com/watch?v={id}"),
            None => link.to_owned(),
        };
        if !out.contains(&key) {
            out.push(key);
        }
    }
    out
}

/// A link as an idea's source: a video's details from YouTube's API, or an article read now.
async fn source_of(app: &Arc<App>, link: &str) -> Result<Source, String> {
    if let Some(id) = youtube::video_id(link) {
        return Ok(sources::video(app, &id).await?.source);
    }
    if link.contains("trello.com/c/") {
        return Err(
            "That's a Trello card: open cards waiting on changes from Home's Needs you.".to_owned(),
        );
    }
    Ok(sources::article(app, link).await?.0)
}

async fn workspaces(State(app): State<Arc<App>>) -> ApiResult<Response> {
    guard(&app)?;
    Ok(
        Json(json!({ "workspaces": workspaces_of(app.store.signed.granted().as_deref()) }))
            .into_response(),
    )
}

fn row_card(row: &Value) -> Option<&Value> {
    row.pointer("/summary/card").filter(|card| card.is_object())
}

/// Where every sent card on one board is, read a minute at a time; nothing when it can't be read.
async fn places(
    app: &App,
    rows: &[Value],
    at: &board::Where,
) -> (Map<String, Value>, Option<String>) {
    let ids: Vec<String> = rows
        .iter()
        .filter(|row| {
            let channel = row_card(row)
                .and_then(|card| card.get("channel"))
                .and_then(Value::as_str);
            channel == at.channel.as_deref()
                && (at.channel.is_some()
                    || row.get("workspace").and_then(Value::as_str) == Some(at.workspace.as_str()))
        })
        .filter_map(|row| {
            row_card(row)
                .and_then(|card| card.get("cardId"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    match board::where_cards(app, &ids, at).await {
        Ok(found) => (found, None),
        Err(error) => (Map::new(), Some(error.message())),
    }
}

async fn home(State(app): State<Arc<App>>) -> ApiResult<Response> {
    guard(&app)?;
    let given = app.store.signed.granted();
    let mine = workspaces_of(given.as_deref());
    // A channel's ideas to who was given the channel, whatever workspaces they hold; the rest by workspace.
    let rows: Vec<Value> = app
        .ideas
        .docs
        .list()
        .await
        .map_err(failed)?
        .into_iter()
        .filter(|row| {
            let channel = row.pointer("/summary/channel").and_then(Value::as_str);
            if kinds::on_channel(channel) {
                kinds::may_channel(channel, given.as_deref())
            } else {
                row.get("workspace")
                    .and_then(Value::as_str)
                    .is_some_and(|workspace| mine.iter().any(|one| one == workspace))
            }
        })
        .collect();
    let linked: HashSet<String> = rows
        .iter()
        .filter_map(|row| {
            row_card(row)
                .and_then(|card| card.get("cardId"))
                .and_then(Value::as_str)
        })
        .map(str::to_owned)
        .collect();
    // Each workspace's board, and each channel's own one its ideas use (pasted on its page) or went to.
    channels::refresh(&app).await;
    let own: HashSet<String> = app
        .channels
        .known()
        .iter()
        .filter(|one| one.get("trello").is_some_and(|board| !board.is_null()))
        .map(|one| channels::key_of(one).to_owned())
        .collect();
    let mut channel_boards: Vec<String> = Vec::new();
    for row in &rows {
        let went = row_card(row)
            .and_then(|card| card.get("channel"))
            .and_then(Value::as_str);
        let named = row.pointer("/summary/channel").and_then(Value::as_str);
        for key in [went, named].into_iter().flatten() {
            if (own.contains(key) || went == Some(key))
                && !channel_boards.iter().any(|one| one == key)
            {
                channel_boards.push(key.to_owned());
            }
        }
    }
    let first = mine
        .first()
        .cloned()
        .unwrap_or_else(|| "interrogation".to_owned());
    let mut wheres: Vec<board::Where> = mine.iter().map(|one| board::in_workspace(one)).collect();
    wheres.extend(channel_boards.into_iter().map(|channel| board::Where {
        workspace: first.clone(),
        channel: Some(channel),
    }));
    let boards = futures_util::future::join_all(wheres.iter().map(|at| {
        let app = Arc::clone(&app);
        let rows = &rows;
        let linked = &linked;
        async move {
            let (found, mut error) = places(&app, rows, at).await;
            let mut changes = Vec::new();
            match board::changes(&app, at).await {
                Ok(cards) => {
                    for one in cards {
                        let id = one.get("id").and_then(Value::as_str).unwrap_or("");
                        if linked.contains(id) {
                            continue;
                        }
                        let field = |name: &str| one.get(name).cloned().unwrap_or(Value::Null);
                        changes.push(json!({
                            "id": field("id"), "workspace": at.workspace, "name": field("name"), "url": field("url"),
                            "list": field("list"), "comments": field("comments"), "cover": field("cover"),
                        }));
                    }
                }
                Err(failure) => {
                    error = error.or_else(|| Some(failure.message()));
                }
            }
            let lanes: Vec<Value> = board::lanes(&app, at)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|mut lane| {
                    if let Some(object) = lane.as_object_mut() {
                        object.insert("workspace".to_owned(), json!(at.workspace));
                        if let Some(channel) = &at.channel {
                            object.insert("channel".to_owned(), json!(channel));
                        }
                    }
                    lane
                })
                .collect();
            (found, changes, lanes, error)
        }
    }))
    .await;
    let mut placed = Map::new();
    let mut changes = Vec::new();
    let mut lanes = Vec::new();
    let mut board_error = None;
    for (found, cards, lanes_here, error) in boards {
        placed.extend(found);
        changes.extend(cards);
        lanes.extend(lanes_here);
        if board_error.is_none() {
            board_error = error;
        }
    }
    let ideas: Vec<Value> = rows
        .into_iter()
        .map(|mut row| {
            let place = row_card(&row)
                .and_then(|card| card.get("cardId"))
                .and_then(Value::as_str)
                .and_then(|id| placed.get(id).cloned())
                .unwrap_or(Value::Null);
            if let Some(object) = row.as_object_mut() {
                object.insert("place".to_owned(), place);
            }
            row
        })
        .collect();
    Ok(Json(json!({
        "ideas": ideas, "changes": changes, "lanes": lanes, "workspaces": mine, "boardError": board_error,
    }))
    .into_response())
}

async fn create(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    guard(&app)?;
    let body = read_json(request).await?;
    let channel = match string_of(&body, "channel").filter(|key| !key.is_empty()) {
        Some(key) => Some(channels::active_channel(&app, key).await?),
        None => None,
    };
    let given = app.store.signed.granted();
    // A channel's idea: the channel given is all it takes, kept in a workspace of theirs when they have one. Any
    // other: a workspace they work on.
    let unnamed = matches!(body.get("workspace"), None | Some(Value::Null))
        || string_of(&body, "workspace") == Some("");
    let workspace = if channel.is_some() && unnamed {
        workspaces_of(given.as_deref())
            .first()
            .cloned()
            .unwrap_or_else(|| "interrogation".to_owned())
    } else {
        workspace_in(body.get("workspace"))?
    };
    let channel_key = channel.as_ref().map(|one| channels::key_of(one).to_owned());
    match (&channel, &channel_key) {
        (Some(channel), Some(key)) => {
            if !channels::token_carries(&app, std::slice::from_ref(key)).await {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    format!(
                        "{} isn't given to your account yet: ask an admin to give it to you on accounts.spheceo.com.",
                        channels::title_of(channel)
                    ),
                ));
            }
        }
        _ => guard_workspace(&app, &workspace)?,
    }
    let links = links_in(string_of(&body, "links").unwrap_or(""));
    if links.is_empty() {
        return Err(bad("Paste a YouTube video or an article's link."));
    }
    if links.len() > 20 {
        return Err(bad("Twenty links at most at once."));
    }
    let steer: String = string_of(&body, "steer")
        .unwrap_or("")
        .trim()
        .chars()
        .take(600)
        .collect();
    let (footage, refused_footage) = footage_in(string_of(&body, "footage").unwrap_or(""));
    if let Some(first) = refused_footage.first() {
        return Err(bad(format!(
            "The footage is YouTube or Google Drive links: {first} isn't one."
        )));
    }
    let who = by(&app);
    // A case someone already has as an idea is theirs to open, not a second idea.
    let existing = app.ideas.docs.list().await.map_err(failed)?;
    let mut had: HashMap<String, Value> = HashMap::new();
    for row in existing {
        for key in row
            .pointer("/summary/keys")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            if let Some(key) = key.as_str() {
                had.insert(key.to_owned(), row.clone());
            }
        }
    }
    let wants_summary = body.get("summary").and_then(Value::as_bool) == Some(true);
    let one_link = links.len() == 1;
    // One idea a link.
    let made_or_refused = futures_util::future::join_all(links.iter().map(|link| {
        let app = Arc::clone(&app);
        let (workspace, channel_key, steer, footage, who, had) =
            (&workspace, &channel_key, &steer, &footage, &who, &had);
        async move {
            let key = match youtube::video_id(link) {
                Some(id) => format!("youtube:{id}"),
                None => link.clone(),
            };
            if let Some(known) = had.get(&key) {
                let title = known.pointer("/summary/title").and_then(Value::as_str).unwrap_or("");
                let started = known
                    .pointer("/createdBy/name")
                    .and_then(Value::as_str)
                    .map(|name| format!(", started by {name}"))
                    .unwrap_or_default();
                return Err(json!({ "link": link, "why": format!("It's already an idea: “{title}”{started}."), "id": known.get("id") }));
            }
            let source = source_of(&app, link)
                .await
                .map_err(|why| json!({ "link": link, "why": why }))?;
            let idea = fresh(
                new_id(),
                who,
                Fresh {
                    workspace: workspace.clone(),
                    channel: channel_key.clone(),
                    sources: vec![source],
                    steer: steer.clone(),
                    wants_summary,
                    images: Vec::new(),
                    footage: if one_link { footage.clone() } else { Vec::new() },
                },
            );
            let id = idea.id.clone();
            app.ideas
                .docs
                .create(idea, who, None)
                .await
                .map_err(|error| json!({ "link": link, "why": error.message() }))?;
            Ok(json!({ "id": id, "link": link }))
        }
    }))
    .await;
    let mut made = Vec::new();
    let mut refused = Vec::new();
    for one in made_or_refused {
        match one {
            Ok(one) => made.push(one),
            Err(one) => refused.push(one),
        }
    }
    if !footage.is_empty() {
        for one in &made {
            if let Some(id) = one.get("id").and_then(Value::as_str) {
                name_footage(&app, id, &who, None);
            }
        }
    }
    // A channel whose ideas aren't taught yet writes nothing until told how: the idea waits, its page says so.
    let waits = match &channel_key {
        Some(key) => run::needs_teaching(&app, Some(key), &steer).await,
        None => None,
    };
    if waits.is_none() {
        for one in &made {
            let Some(id) = one.get("id").and_then(Value::as_str) else {
                continue;
            };
            if let Err(error) = run::repackage(&app, id, Options::default()).await {
                diag::warn("ideas", &format!("{id}: {}", error.message()));
            }
        }
    }
    Ok(Json(json!({ "ideas": made, "refused": refused })).into_response())
}

async fn from_card(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    guard(&app)?;
    let body = read_json(request).await?;
    let Some(card) = string_of(&body, "card")
        .map(str::trim)
        .filter(|card| !card.is_empty())
    else {
        return Err(bad("Name the card (its link or id)."));
    };
    let workspace = workspace_in(body.get("workspace"))?;
    guard_workspace(&app, &workspace)?;
    let id = idea_from_card(&app, card, &workspace)
        .await
        .map_err(failed)?;
    Ok(Json(json!({ "id": id })).into_response())
}

/// An existing card on the board as an idea: its titles, guide, links, footage and pictures, its comments when it
/// waits on changes.
async fn idea_from_card(app: &Arc<App>, given: &str, workspace: &str) -> Result<String, Failure> {
    let at = board::in_workspace(workspace);
    let card = board::card(app, given, &at).await?;
    let text = |field: &str| {
        card.get(field)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let card_id = text("id");
    let rows = app.ideas.docs.list().await?;
    if let Some(had) = rows.iter().find(|row| {
        row_card(row)
            .and_then(|card| card.get("cardId"))
            .and_then(Value::as_str)
            == Some(card_id.as_str())
    }) {
        return Ok(had
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned());
    }
    let parsed = board::parse_card(&text("name"), &text("desc"));
    let mut found = Vec::new();
    for link in parsed.links.iter().take(6) {
        match source_of(app, link).await {
            Ok(source) => found.push(source),
            Err(error) => diag::warn(
                "ideas",
                &format!(
                    "card {card_id}: its link {}: {error}",
                    link.split('?').next().unwrap_or("")
                ),
            ),
        }
    }
    let who = by(app);
    let list = text("list");
    let lane = board::lanes(app, &at)
        .await
        .unwrap_or_default()
        .iter()
        .find(|one| one.get("name").and_then(Value::as_str) == Some(list.as_str()))
        .and_then(|one| one.get("key").and_then(Value::as_str))
        .unwrap_or("")
        .to_owned();
    let cover = card.get("cover").and_then(Value::as_str).map(str::to_owned);
    let mut pictures: Vec<Value> = card
        .get("attachments")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|one| one.get("image").and_then(Value::as_bool) == Some(true))
        .collect();
    if let Some(cover) = &cover {
        pictures.sort_by_key(|one| one.get("url").and_then(Value::as_str) != Some(cover.as_str()));
    }
    let images: Vec<Image> = pictures
        .iter()
        .take(8)
        .map(|one| {
            let name = one.get("name").and_then(Value::as_str).unwrap_or("");
            let name: String =
                crate::team_docs::replaced(crate::re!(r"(?i)\.[a-z0-9]{2,5}$"), name, "")
                    .chars()
                    .take(80)
                    .collect();
            Image {
                id: short_id(),
                name: if name.is_empty() {
                    "picture".to_owned()
                } else {
                    name
                },
                url: one.get("url").and_then(Value::as_str).map(str::to_owned),
                from: "card".to_owned(),
                ..Image::default()
            }
        })
        .collect();
    let mut idea = fresh(
        new_id(),
        &who,
        Fresh {
            workspace: workspace.to_owned(),
            channel: None,
            sources: found,
            steer: String::new(),
            wants_summary: !parsed.summary.is_empty(),
            images,
            footage: footage_in(&parsed.footage).0,
        },
    );
    idea.titles = parsed
        .titles
        .iter()
        .map(|text| Title {
            id: short_id(),
            text: text.clone(),
            by: "the card".to_owned(),
            at: now(),
        })
        .collect();
    idea.main = idea.titles.first().map(|one| one.text.clone());
    idea.thumbnail_guide = if parsed.guide.is_empty() {
        String::new()
    } else {
        clean_guide(&parsed.guide)
    };
    idea.guide_by = "the card".to_owned();
    idea.summary = parsed.summary.clone();
    idea.status = "sent".to_owned();
    idea.card = Some(Card {
        card_id,
        url: text("url"),
        lane,
        list,
        sent_at: now(),
        sent_by: who.clone(),
        updated_at: None,
        channel: None,
    });
    idea.changes = (card.get("changes").and_then(Value::as_bool) == Some(true)).then(|| Changes {
        comments: board::comments_of(&card),
        at: now(),
    });
    let id = idea.id.clone();
    app.ideas.docs.create(idea, &who, None).await?;
    Ok(id)
}

/// An idea for the page: its body, rev, where its card is, the run's live turn (on this Mac), and each title's
/// problems.
async fn page_of(app: &Arc<App>, id: &str) -> ApiResult<(Idea, Value)> {
    let Some((idea, rev)) = app.ideas.docs.get(id).await.map_err(failed)? else {
        return Err(not_found("This idea was deleted."));
    };
    guard_idea(app, &idea)?;
    // Live here: its turn as it goes. Going on a Mac that stopped renewing its lease: stopped, not "running" for good.
    let mut shown =
        serde_json::to_value(&idea).map_err(|error| failed(Failure::Said(error.to_string())))?;
    if let Some(run) = &idea.run {
        let mut value = match run::live_of(app, id) {
            Some(live) => {
                let mut value = serde_json::to_value(run).unwrap_or(Value::Null);
                if let (Some(object), Some(live)) = (value.as_object_mut(), live.as_object()) {
                    for (key, field) in live {
                        object.insert(key.clone(), field.clone());
                    }
                }
                value
            }
            None => serde_json::to_value(run::stale(run)).unwrap_or(Value::Null),
        };
        if let Some(object) = shown.as_object_mut() {
            object.insert("run".to_owned(), std::mem::take(&mut value));
        }
    }
    let at = board::where_of(app, &idea);
    let approved: Vec<String> = board::approved(app, &at)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|one| one.title)
        .collect();
    let style = length_style(&approved);
    // A channel's idea is held only to what the channel was taught: no house checks on it.
    let taught = run::is_taught(idea.channel.as_deref());
    let mut problems = Map::new();
    if !taught {
        for title in &idea.titles {
            if let Some(problem) = title_problem(&title.text, style.as_ref()) {
                problems.insert(title.id.clone(), json!(problem));
            }
        }
    }
    let place = match &idea.card {
        None => Value::Null,
        Some(card) => board::where_cards(app, std::slice::from_ref(&card.card_id), &at)
            .await
            .ok()
            .and_then(|found| found.get(&card.card_id).cloned())
            .unwrap_or(Value::Null),
    };
    let untaught = match idea.channel.as_deref().filter(|_| taught) {
        Some(channel) => team_lanes::teaching_of(app, channel, "ideas").await == Teaching::Untaught,
        None => false,
    };
    // The board its card goes to, as the page names it.
    let board_name = match &at.channel {
        Some(channel) => app
            .channels
            .channel_of(Some(channel))
            .and_then(|found| {
                found
                    .pointer("/trello/name")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "the channel's".to_owned()),
        None if idea.workspace == "bodycam" => "Raw Channels".to_owned(),
        None => "Interrogation".to_owned(),
    };
    let guide = if taught || idea.thumbnail_guide.trim().is_empty() {
        None
    } else {
        guide_problem(
            &idea.thumbnail_guide,
            idea.images.iter().filter(|one| one.from == "frame").count(),
        )
    };
    let page = json!({
        "idea": shown, "rev": rev, "place": place, "problems": problems, "guideProblem": guide,
        "style": style, "untaught": untaught, "board": { "name": board_name, "channel": at.channel },
    });
    Ok((idea, page))
}

async fn page(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    guard_id(&app, &id).await?;
    let (idea, mut shown) = page_of(&app, &id).await?;
    // Footage nobody has checked, named as it's opened.
    name_footage(&app, &idea.id, &by(&app), Some(&idea));
    if app.ideas.docs.take_undone(&idea.id) {
        if let Some(object) = shown.as_object_mut() {
            object.insert("undone".to_owned(), json!(true));
        }
    }
    Ok(Json(shown).into_response())
}

fn unchecked(one: &Footage) -> bool {
    one.title.is_none() && one.problem.is_none()
}

/// Footage not yet checked, named (the video's title) or marked with why it can't be used. A YouTube video from the
/// YouTube Data API on the relay, as an idea's case is. Done in the background, so a page gone before it ends still
/// gets the names. Drive folders and Docs are checked as Script mode checks them, which comes with Slice 7.
fn name_footage(
    app: &Arc<App>,
    id: &str,
    who: &str,
    idea: Option<&Idea>,
) -> Option<tokio::task::JoinHandle<()>> {
    let wanted_youtube = |idea: &Idea| {
        idea.footage
            .iter()
            .any(|one| unchecked(one) && one.kind == "youtube")
    };
    if idea.is_some_and(|idea| !wanted_youtube(idea)) {
        return None;
    }
    if !app.ideas.naming.lock().insert(id.to_owned()) {
        return None;
    }
    let app = Arc::clone(app);
    let (id, who) = (id.to_owned(), who.to_owned());
    let given = idea.cloned();
    Some(tokio::spawn(async move {
        let found = match given {
            Some(idea) => Some(idea),
            None => app
                .ideas
                .docs
                .get(&id)
                .await
                .ok()
                .flatten()
                .map(|(idea, _)| idea),
        };
        let wanted: Vec<Footage> = found
            .map(|idea| {
                idea.footage
                    .into_iter()
                    .filter(|one| unchecked(one) && one.kind == "youtube")
                    .collect()
            })
            .unwrap_or_default();
        let mut checked: HashMap<String, (String, Option<String>)> = HashMap::new();
        for one in &wanted {
            let check = match youtube::video_id(&one.url) {
                None => (
                    String::new(),
                    Some("That isn't a YouTube video's link.".to_owned()),
                ),
                Some(video) => match sources::video(&app, &video).await {
                    Ok(found) => (found.source.title().to_owned(), None),
                    Err(error) => (String::new(), Some(error)),
                },
            };
            checked.insert(one.url.clone(), check);
        }
        if !checked.is_empty() {
            let done = app
                .ideas
                .docs
                .change(
                    &id,
                    &who,
                    Arc::new(move |fresh: &mut Idea| {
                        let mut changed = false;
                        for one in &mut fresh.footage {
                            let Some((title, problem)) = checked.get(&one.url) else {
                                continue;
                            };
                            if !unchecked(one) {
                                continue;
                            }
                            if !title.is_empty() {
                                one.title = Some(title.chars().take(300).collect());
                            } else if let Some(problem) = problem {
                                one.problem = Some(problem.chars().take(300).collect());
                            } else {
                                continue;
                            }
                            changed = true;
                        }
                        Ok(changed)
                    }),
                    None,
                )
                .await;
            if let Err(error) = done {
                diag::warn(
                    "ideas",
                    &format!("{id}: naming its footage: {}", error.message()),
                );
            }
        }
        app.ideas.naming.lock().remove(&id);
    }))
}

/// A footage link as a change gives it: `(id, url, kind, …)` as footage_in reads it.
type FootageChange = (Option<String>, String, &'static str, bool, Option<String>);

/// A person's change, read and checked before it's made (what depends on the idea is checked as it's made).
#[derive(Default)]
struct Patch {
    titles: Option<Vec<(Option<String>, String)>>,
    main: Option<Option<String>>,
    guide: Option<String>,
    texts: Vec<(&'static str, String)>,
    footage: Option<Vec<FootageChange>>,
    wants_summary: Option<bool>,
    images: Option<Vec<String>>,
    base_cleared: bool,
    status: Option<String>,
}

fn read_patch(body: &Value) -> ApiResult<Patch> {
    let mut patch = Patch::default();
    if let Some(given) = body.get("titles") {
        let list = given
            .as_array()
            .filter(|list| list.len() <= 20)
            .ok_or_else(|| bad("titles must be at most 20."))?;
        let mut titles = Vec::new();
        for one in list {
            let text = clean_title(one.get("text").and_then(Value::as_str).unwrap_or(""));
            if text.is_empty() {
                continue;
            }
            if text.chars().count() > 200 {
                return Err(bad("A title is at most 200 characters."));
            }
            titles.push((
                one.get("id").and_then(Value::as_str).map(str::to_owned),
                text,
            ));
        }
        patch.titles = Some(titles);
    }
    if let Some(given) = body.get("main") {
        patch.main = Some(given.as_str().map(str::to_owned));
    }
    if let Some(given) = body.get("thumbnailGuide") {
        let guide = given
            .as_str()
            .filter(|guide| js_len(guide) <= 2000)
            .ok_or_else(|| bad("The guide is at most 2,000 characters."))?;
        patch.guide = Some(if guide.trim().is_empty() {
            String::new()
        } else {
            clean_guide(guide)
        });
    }
    for (key, max) in [("summary", 600), ("notes", 8000), ("steer", 600)] {
        let Some(given) = body.get(key) else { continue };
        let text = given
            .as_str()
            .filter(|text| js_len(text) <= max)
            .ok_or_else(|| bad(format!("{key} is at most {max} characters.")))?;
        patch.texts.push((key, text.trim().to_owned()));
    }
    if let Some(given) = body.get("footage") {
        let list = given
            .as_array()
            .filter(|list| list.len() <= 30)
            .ok_or_else(|| bad("footage is a list of at most 30 links."))?;
        let mut footage = Vec::new();
        for one in list {
            let url = one
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            let kind = footage_kind(&url).filter(|_| url.len() <= 2000);
            let Some(kind) = kind else {
                return Err(bad(format!(
                    "{} isn't a YouTube or Google Drive link.",
                    if url.is_empty() { "That" } else { &url }
                )));
            };
            let title = one
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|title| !title.is_empty())
                .map(|title| title.chars().take(300).collect());
            footage.push((
                one.get("id").and_then(Value::as_str).map(str::to_owned),
                url,
                kind,
                one.get("reuse").and_then(Value::as_bool) == Some(true),
                title,
            ));
        }
        patch.footage = Some(footage);
    }
    if let Some(given) = body.get("wantsSummary") {
        patch.wants_summary = Some(given.as_bool() == Some(true));
    }
    if let Some(given) = body.get("images") {
        let list = given
            .as_array()
            .ok_or_else(|| bad("images must be the pictures' ids, in order."))?;
        patch.images = Some(
            list.iter()
                .filter_map(|one| one.as_str().map(str::to_owned))
                .collect(),
        );
    }
    patch.base_cleared = body.get("base").is_some_and(Value::is_null);
    if let Some(given) = body.get("status") {
        match given.as_str() {
            Some(status @ ("draft" | "ready")) => patch.status = Some(status.to_owned()),
            _ => return Err(bad("status is draft or ready.")),
        }
    }
    Ok(patch)
}

/// What an idea still needs before it goes to the board.
pub fn readiness(idea: &Idea) -> Vec<&'static str> {
    let mut missing = Vec::new();
    if idea.titles.is_empty() {
        missing.push("a title");
    }
    if idea.thumbnail_guide.trim().is_empty() {
        missing.push("a thumbnail guide");
    }
    if idea.sources.is_empty() {
        missing.push("the case link");
    }
    missing
}

/// A person's change to an idea: their titles and guide are theirs (Claude's next fresh run keeps them). A refusal
/// that depends on the idea is said as `Err`.
fn apply_patch(idea: &mut Idea, patch: &Patch, who: &str) -> Result<(), String> {
    if let Some(titles) = &patch.titles {
        let before: HashMap<String, Title> = idea
            .titles
            .iter()
            .map(|one| (one.id.clone(), one.clone()))
            .collect();
        // The main title followed by its id: rewording it keeps it the main one.
        let main_id = idea
            .titles
            .iter()
            .find(|one| Some(&one.text) == idea.main.as_ref())
            .map(|one| one.id.clone());
        let mut next: Vec<Title> = Vec::new();
        for (id, text) in titles {
            let was = id.as_ref().and_then(|id| before.get(id));
            next.push(match was {
                Some(was) if &was.text == text => was.clone(),
                _ => Title {
                    id: was.map_or_else(short_id, |was| was.id.clone()),
                    text: text.clone(),
                    by: who.to_owned(),
                    at: now(),
                },
            });
        }
        idea.titles = next;
        if let Some(renamed) = idea
            .titles
            .iter()
            .find(|one| Some(&one.id) == main_id.as_ref())
        {
            idea.main = Some(renamed.text.clone());
        }
        if idea
            .main
            .as_ref()
            .is_some_and(|main| !idea.titles.iter().any(|one| &one.text == main))
            || idea.main.is_none()
        {
            idea.main = idea.titles.first().map(|one| one.text.clone());
        }
    }
    if let Some(main) = &patch.main {
        if let Some(main) = main {
            if !idea.titles.iter().any(|one| &one.text == main) {
                return Err("The main title must be one of the idea's titles.".to_owned());
            }
        }
        idea.main = main.clone();
    }
    if let Some(guide) = &patch.guide {
        idea.thumbnail_guide = guide.clone();
        idea.guide_by = who.to_owned();
    }
    for (key, text) in &patch.texts {
        match *key {
            "summary" => idea.summary = text.clone(),
            "notes" => idea.notes = text.clone(),
            _ => idea.steer = text.clone(),
        }
    }
    if let Some(footage) = &patch.footage {
        let before: HashMap<String, Footage> = idea
            .footage
            .iter()
            .map(|one| (one.id.clone(), one.clone()))
            .collect();
        let mut next: Vec<Footage> = Vec::new();
        for (id, url, kind, reuse, title) in footage {
            if next.iter().any(|one| &one.url == url) {
                continue;
            }
            let was = id.as_ref().and_then(|id| before.get(id));
            let same = was.filter(|was| &was.url == url);
            // A script's Doc is only ever a reuse (its case, as written).
            next.push(Footage {
                id: was.map_or_else(short_id, |was| was.id.clone()),
                url: url.clone(),
                kind: (*kind).to_owned(),
                reuse: *kind == "doc" || *reuse,
                title: title
                    .clone()
                    .or_else(|| same.and_then(|was| was.title.clone())),
                problem: same.and_then(|was| was.problem.clone()),
            });
        }
        idea.footage = next;
    }
    if let Some(wants) = patch.wants_summary {
        idea.wants_summary = wants;
    }
    if let Some(order) = &patch.images {
        let by_id: HashMap<String, Image> = idea
            .images
            .iter()
            .map(|one| (one.id.clone(), one.clone()))
            .collect();
        idea.images = order
            .iter()
            .filter_map(|id| by_id.get(id).cloned())
            .collect();
        if !idea.images.iter().any(|one| one.from == "base") {
            idea.base = None;
        }
    }
    if patch.base_cleared {
        idea.base = None;
        idea.images.retain(|one| one.from != "base");
    }
    if let Some(status) = &patch.status {
        if idea.status == "sent" {
            return Err(
                "This idea is on the board: change it there, or make its changes.".to_owned(),
            );
        }
        if status == "ready" {
            let missing = readiness(idea);
            if !missing.is_empty() {
                return Err(format!("Not ready: {}.", missing.join(", ")));
            }
        }
        idea.status = status.clone();
    }
    Ok(())
}

/// A change made with the idea's own refusals said as 400s.
async fn change_checked(
    app: &Arc<App>,
    id: &str,
    who: &str,
    change: impl Fn(&mut Idea) -> Result<bool, String> + Send + Sync + 'static,
) -> ApiResult<(Idea, i64)> {
    let refused: Arc<parking_lot::Mutex<Option<String>>> = Arc::default();
    let said = Arc::clone(&refused);
    let done = app
        .ideas
        .docs
        .change(
            id,
            who,
            Arc::new(move |idea: &mut Idea| {
                change(idea).map_err(|why| {
                    *said.lock() = Some(why.clone());
                    Failure::Said(why)
                })
            }),
            None,
        )
        .await;
    match done {
        Ok(done) => Ok(done),
        Err(error) => match refused.lock().take() {
            Some(why) => Err(bad(why)),
            None => Err(failed(error)),
        },
    }
}

async fn patch(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    guard_id(&app, &id).await?;
    let body = read_json(request).await?;
    let patch = Arc::new(read_patch(&body)?);
    let who = by(&app);
    let footage = patch.footage.is_some();
    let (given, name) = (Arc::clone(&patch), who.clone());
    let (idea, rev) = change_checked(&app, &id, &who, move |idea| {
        apply_patch(idea, &given, &name)?;
        Ok(true)
    })
    .await?;
    // New footage named before the answer when it's quick (YouTube's are), so the page shows the names at once.
    if footage && idea.footage.iter().any(unchecked) {
        if let Some(naming) = name_footage(&app, &idea.id, &who, Some(&idea)) {
            if tokio::time::timeout(Duration::from_secs(8), naming)
                .await
                .is_ok()
            {
                if let Ok(Some((idea, rev))) = app.ideas.docs.get(&id).await {
                    return Ok(Json(json!({ "idea": idea, "rev": rev })).into_response());
                }
            }
        }
    }
    Ok(Json(json!({ "idea": idea, "rev": rev })).into_response())
}

async fn remove(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    guard_id(&app, &id).await?;
    run::stop(&app, &id);
    app.ideas
        .docs
        .remove(&id, &by(&app))
        .await
        .map_err(failed)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn repackage(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    guard_id(&app, &id).await?;
    let body = read_json(request).await.unwrap_or_else(|_| json!({}));
    let who = by(&app);
    if let Some(steer) = string_of(&body, "steer") {
        let steer: String = steer.trim().chars().take(600).collect();
        app.ideas
            .docs
            .change(
                &id,
                &who,
                Arc::new(move |idea: &mut Idea| {
                    idea.steer = steer.clone();
                    Ok(true)
                }),
                None,
            )
            .await
            .map_err(failed)?;
    }
    let changes = body.get("changes").and_then(Value::as_bool) == Some(true);
    if changes {
        // The reviewers' comments, read fresh from the card: they're the brief.
        let found = app.ideas.docs.get(&id).await.map_err(failed)?;
        let Some((idea, card)) =
            found.and_then(|(idea, _)| idea.card.clone().map(|card| (idea, card)))
        else {
            return Err(bad("This idea isn't on the board."));
        };
        let read = board::card(&app, &card.card_id, &board::where_of(&app, &idea))
            .await
            .map_err(failed)?;
        let comments = board::comments_of(&read);
        app.ideas
            .docs
            .change(
                &id,
                &who,
                Arc::new(move |idea: &mut Idea| {
                    idea.changes = Some(Changes {
                        comments: comments.clone(),
                        at: now(),
                    });
                    Ok(true)
                }),
                None,
            )
            .await
            .map_err(failed)?;
    }
    if let Ok(Some((idea, _))) = app.ideas.docs.get(&id).await {
        if let Some(waits) = run::needs_teaching(&app, idea.channel.as_deref(), &idea.steer).await {
            return Err(bad(waits));
        }
    }
    let options = Options {
        improve: body.get("improve").and_then(Value::as_bool) == Some(true),
        changes,
    };
    run::repackage(&app, &id, options).await.map_err(failed)?;
    Ok(Json(json!({ "ok": true })).into_response())
}

/// The pictures a chat message carries: ones uploaded to this idea's folder (chat-images), at most eight.
fn chat_images(id: &str, given: Option<&Value>) -> ApiResult<Vec<Image>> {
    let list = match given {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(list)) => list,
        Some(_) => return Err(bad("images must be the attached pictures.")),
    };
    if list.len() > 8 {
        return Err(bad("Eight pictures at most with one message."));
    }
    let folder = format!("edit/ideas/{id}/");
    list.iter()
        .map(|item| {
            let (Some(image), Some(key)) = (
                item.get("id").and_then(Value::as_str),
                item.get("key")
                    .and_then(Value::as_str)
                    .filter(|key| key.starts_with(&folder)),
            ) else {
                return Err(bad("An attached picture isn't this idea's."));
            };
            Ok(Image {
                id: image.to_owned(),
                name: item.get("name").and_then(Value::as_str).map_or_else(
                    || "picture".to_owned(),
                    |name| name.chars().take(80).collect(),
                ),
                key: Some(key.to_owned()),
                from: "upload".to_owned(),
                ..Image::default()
            })
        })
        .collect()
}

async fn chat(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    guard_id(&app, &id).await?;
    let body = read_json(request).await?;
    let images = chat_images(&id, body.get("images"))?;
    match run::chat(&app, &id, string_of(&body, "text").unwrap_or(""), images).await {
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

async fn stop(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    guard_id(&app, &id).await?;
    Ok(Json(json!({ "stopped": run::stop(&app, &id) })).into_response())
}

async fn comments(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    guard_id(&app, &id).await?;
    let Some((idea, _)) = app.ideas.docs.get(&id).await.map_err(failed)? else {
        return Err(not_found("This idea was deleted."));
    };
    let Some(card) = &idea.card else {
        return Ok(Json(json!({ "changes": null })).into_response());
    };
    let read = board::card(&app, &card.card_id, &board::where_of(&app, &idea))
        .await
        .map_err(failed)?;
    let waiting = read.get("changes").and_then(Value::as_bool) == Some(true);
    let comments = board::comments_of(&read);
    let list = read
        .get("list")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let (idea, _) = app
        .ideas
        .docs
        .change(
            &id,
            &by(&app),
            Arc::new(move |idea: &mut Idea| {
                idea.changes = waiting.then(|| Changes {
                    comments: comments.clone(),
                    at: now(),
                });
                if let Some(card) = &mut idea.card {
                    card.list = list.clone();
                }
                Ok(true)
            }),
            None,
        )
        .await
        .map_err(failed)?;
    Ok(Json(json!({ "changes": idea.changes })).into_response())
}

async fn send(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    guard_id(&app, &id).await?;
    let body = read_json(request).await?;
    let Some(lane) = string_of(&body, "lane").map(str::to_owned) else {
        return Err(bad("Choose the lane it goes to."));
    };
    let who = by(&app);
    let Some((found, _)) = app.ideas.docs.get(&id).await.map_err(failed)? else {
        return Err(not_found("This idea was deleted."));
    };
    let missing = readiness(&found);
    if !missing.is_empty() {
        return Err(bad(format!("Not ready: {}.", missing.join(", "))));
    }
    if found.card.is_some() && found.status == "sent" {
        return Err(bad(
            "This idea is already on the board: update its card instead.",
        ));
    }
    if run::is_running(&app, &found.id) {
        return Err(bad("Claude is still working on this idea."));
    }
    // The board checked again first: someone may have put the video there since (it fails closed). A second card
    // for a video already there only when the person says so.
    if found.card.is_none() && body.get("anyway").and_then(Value::as_bool) != Some(true) {
        let ids: Vec<String> = found
            .sources
            .iter()
            .filter_map(|one| one.video_id().map(str::to_owned))
            .collect();
        let hits = board::duplicates(&app, &ids, &board::where_of(&app, &found))
            .await
            .map_err(failed)?;
        if let Some(hit) = hits.values().next() {
            let text = |field: &str| {
                hit.get(field)
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned()
            };
            let duplicate = Duplicate {
                card_id: text("cardId"),
                name: text("name"),
                url: text("url"),
                list: text("list"),
            };
            let said = format!(
                "It's already on the board as “{}” ({}). Nothing was sent.",
                duplicate.name,
                if duplicate.list.is_empty() {
                    "archived"
                } else {
                    &duplicate.list
                }
            );
            app.ideas
                .docs
                .change(
                    &found.id,
                    &who,
                    Arc::new(move |idea: &mut Idea| {
                        idea.duplicate = Some(duplicate.clone());
                        Ok(true)
                    }),
                    None,
                )
                .await
                .map_err(failed)?;
            return Err(ApiError::new(StatusCode::CONFLICT, said));
        }
    }
    let card = board::send(&app, &found, &lane, &who)
        .await
        .map_err(failed)?;
    let (list, url) = (card.list.clone(), card.url.clone());
    let (idea, _) = app
        .ideas
        .docs
        .change(
            &found.id,
            &who,
            Arc::new(move |idea: &mut Idea| {
                idea.card = Some(card.clone());
                idea.status = "sent".to_owned();
                Ok(true)
            }),
            None,
        )
        .await
        .map_err(failed)?;
    diag::info("ideas", &format!("{}: sent to {list} ({url})", idea.id));
    Ok(Json(json!({ "idea": idea })).into_response())
}

async fn update_card(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    guard_id(&app, &id).await?;
    let who = by(&app);
    let Some((found, _)) = app.ideas.docs.get(&id).await.map_err(failed)? else {
        return Err(not_found("This idea was deleted."));
    };
    if found.card.is_none() {
        return Err(bad("This idea isn't on the board yet: send it first."));
    }
    let missing = readiness(&found);
    if !missing.is_empty() {
        return Err(bad(format!("Not ready: {}.", missing.join(", "))));
    }
    if run::is_running(&app, &found.id) {
        return Err(bad("Claude is still working on this idea."));
    }
    let done = board::update(&app, &found).await.map_err(failed)?;
    let url = done
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let (idea, _) = app
        .ideas
        .docs
        .change(
            &found.id,
            &who,
            Arc::new(move |idea: &mut Idea| {
                if let Some(card) = &mut idea.card {
                    card.url = url.clone();
                    card.updated_at = Some(now());
                }
                idea.changes = None;
                Ok(true)
            }),
            None,
        )
        .await
        .map_err(failed)?;
    Ok(Json(
        json!({ "idea": idea, "labelled": done.get("labelled").cloned().unwrap_or(Value::Null) }),
    )
    .into_response())
}

/// A picture's type, as its extension.
fn extension_of(kind: &str) -> Option<&'static str> {
    match kind {
        "image/jpeg" => Some("jpg"),
        "image/png" => Some("png"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        _ => None,
    }
}

/// A picture uploaded to the idea's folder on R2.
async fn upload(
    app: &App,
    id: &str,
    headers: &HeaderMap,
    bytes: Vec<u8>,
    name: &str,
) -> ApiResult<Image> {
    let kind = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_owned();
    let Some(extension) = extension_of(&kind) else {
        return Err(bad("Add a JPEG, PNG, WebP or GIF picture."));
    };
    if bytes.is_empty() || bytes.len() > 15 * 1024 * 1024 {
        return Err(bad("A picture is at most 15 MB."));
    }
    let key = cloud::put_picture(app, &format!("edit/ideas/{id}"), bytes, &kind, extension)
        .await
        .map_err(|error| ApiError::new(StatusCode::BAD_GATEWAY, error))?;
    let named = crate::team_docs::replaced(crate::re!(r"(?i)\.[a-z0-9]{2,5}$"), name, "");
    let named = crate::team_docs::replaced(crate::re!(r"[^\p{L}\p{N} _-]+"), &named, " ");
    let named: String = named.trim().chars().take(80).collect();
    Ok(Image {
        id: short_id(),
        name: if named.is_empty() {
            "picture".to_owned()
        } else {
            named
        },
        key: Some(key),
        from: "upload".to_owned(),
        ..Image::default()
    })
}

async fn picture_bytes(request: Request) -> ApiResult<(HeaderMap, Vec<u8>)> {
    let (parts, body) = request.into_parts();
    let declared = parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if declared.is_some_and(|length| length > PICTURE_LIMIT) {
        return Err(too_big());
    }
    let bytes = axum::body::to_bytes(body, PICTURE_LIMIT)
        .await
        .map_err(|_| too_big())?;
    Ok((parts.headers, bytes.to_vec()))
}

async fn add_image(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    request: Request,
) -> ApiResult<Response> {
    guard_id(&app, &id).await?;
    let (headers, bytes) = picture_bytes(request).await?;
    let name =
        query_param(query.as_deref().unwrap_or(""), "name").unwrap_or_else(|| "picture".to_owned());
    let image = upload(&app, &id, &headers, bytes, &name).await?;
    let (idea, _) = change_checked(&app, &id, &by(&app), move |idea| {
        if idea.images.len() >= 8 {
            return Err("Eight pictures at most.".to_owned());
        }
        idea.images.push(image.clone());
        Ok(true)
    })
    .await?;
    Ok(Json(json!({ "idea": idea })).into_response())
}

/// A picture attached to a chat message: stored as the idea's are, but not one of its eight.
async fn add_chat_image(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    request: Request,
) -> ApiResult<Response> {
    guard_id(&app, &id).await?;
    let (headers, bytes) = picture_bytes(request).await?;
    let name =
        query_param(query.as_deref().unwrap_or(""), "name").unwrap_or_else(|| "picture".to_owned());
    let image = upload(&app, &id, &headers, bytes, &name).await?;
    Ok(Json(json!({ "image": image })).into_response())
}

/// A picture's bytes for the page: from the idea's folder on R2, YouTube's own, or a board's through the relay.
async fn picture(app: &App, key: Option<&str>, url: Option<&str>) -> ApiResult<Response> {
    if let Some(key) = key {
        let (bytes, kind) = cloud::get_picture(app, key)
            .await
            .map_err(|_| not_found("That picture isn't in the cloud."))?;
        return Ok((
            [
                (header::CONTENT_TYPE, kind),
                (header::CACHE_CONTROL, "private, max-age=86400".to_owned()),
            ],
            bytes,
        )
            .into_response());
    }
    let url = url.unwrap_or("");
    if url.starts_with("https://i.ytimg.com/") {
        return Ok(Redirect::to(url).into_response()).map(|mut response| {
            *response.status_mut() = StatusCode::FOUND;
            response
        });
    }
    let answer = app
        .relay
        .ask(
            Method::GET,
            &format!("/v1/ideas/trello/image?url={}", board::encode(url)),
            None,
            Duration::from_secs(30),
            None,
        )
        .await
        .map_err(|error| ApiError::new(StatusCode::BAD_GATEWAY, error.message()))?;
    if !(200..300).contains(&answer.status) {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            format!("The board's picture: {}", answer.status),
        ));
    }
    let kind = answer
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("image/jpeg")
        .to_owned();
    Ok((
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "private, max-age=3600".to_owned()),
        ],
        answer.body,
    )
        .into_response())
}

async fn image_of(app: &Arc<App>, id: &str) -> ApiResult<Idea> {
    guard_id(app, id).await?;
    match app.ideas.docs.get(id).await.map_err(failed)? {
        Some((idea, _)) => Ok(idea),
        None => Err(not_found("This idea was deleted.")),
    }
}

async fn chat_image(
    State(app): State<Arc<App>>,
    Path((id, image)): Path<(String, String)>,
) -> ApiResult<Response> {
    let idea = image_of(&app, &id).await?;
    let Some(found) = idea
        .chat
        .iter()
        .flat_map(|turn| turn.images.iter().flatten())
        .find(|one| one.id == image)
    else {
        return Err(not_found("That picture isn't in this idea's chat."));
    };
    picture(&app, found.key.as_deref(), found.url.as_deref()).await
}

/// A picture Claude showed in the chat (a frame, a sheet), kept in the idea's folder.
async fn file(
    State(app): State<Arc<App>>,
    Path((id, file)): Path<(String, String)>,
) -> ApiResult<Response> {
    guard_id(&app, &id).await?;
    if !crate::team_docs::matches(crate::re!(r"^[a-f0-9]+\.(png|jpg|webp|gif)$"), &file) {
        return Err(not_found("No such picture."));
    }
    picture(&app, Some(&format!("edit/ideas/{id}/{file}")), None).await
}

async fn image(
    State(app): State<Arc<App>>,
    Path((id, image)): Path<(String, String)>,
) -> ApiResult<Response> {
    let idea = image_of(&app, &id).await?;
    let Some(found) = idea.images.iter().find(|one| one.id == image) else {
        return Err(not_found("That picture isn't with this idea."));
    };
    picture(&app, found.key.as_deref(), found.url.as_deref()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_read_once_each() {
        assert_eq!(
            links_in("see https://youtu.be/abcdefghijk, and https://example.com/a.  https://www.youtube.com/watch?v=abcdefghijk"),
            vec!["https://www.youtube.com/watch?v=abcdefghijk".to_owned(), "https://example.com/a".to_owned()]
        );
    }
}
