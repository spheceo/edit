//! Channels (channels.ts): the team's YouTube channels, each its own record
//! in mamagi (Convex `channels:*`, `groups:*`, through the relay), with
//! lanes (ideas, thumbnails, script, edit), each taught in V2's library
//! under `<channel>--<lane>`. Who sees which is mamagi's: an admin every
//! channel, anyone else those given on accounts.spheceo.com, in full or by
//! its label alone. A group is channels that share one style.
//!
//! This is the server side of `/api/channels*`, `/api/groups*` and making a
//! channel's project (`POST /api/projects` with `channel`), and moving an
//! older edit onto one (`/api/projects/{id}/prepare`, channel_move.ts). The
//! routes are in routes/channels.rs.
//!
//! Channels and groups are kept as mamagi sends them (JSON), read through
//! accessors: the page reads every field, and a field mamagi adds reaches
//! it without a change here. Add-ons (addons.ts) aren't here yet: every
//! channel makes long-form edits from a case's footage, as one with none set
//! does (MIGRATION.md).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use axum::response::Response;
use edit_core::{Settings, Style};
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::cloud::{readable, ConvexFailure};
use crate::files::now_ms;
use crate::http::body::Body;
use crate::http::error::{bad, ApiError, ApiResult};
use crate::routes::{blocking, live_json};
use crate::{diag, kinds, App};

pub const LANES: [&str; 4] = ["ideas", "thumbnails", "script", "edit"];
const FRESH_MS: u64 = 30_000;
/// How long a read of the channels is waited for before work goes on with what was read before.
const READ_WAIT: Duration = Duration::from_secs(20);
const VIDEOS_FRESH_MS: u64 = 6 * 3_600_000;
const VOICES_FRESH_MS: u64 = 600_000;
/// Edit's house voice (voice.ts `HOUSE_VOICE`).
pub const HOUSE_VOICE: &str = "gUABw7pXQjhjt0kNFBTF";
/// The names of add-on skills (addons.ts `ADDON_PREFIX`): Edit's code switched on, not teaching.
const ADDON_PREFIX: &str = "addon-";
/// The person's change, as changes.ts reads an origin ("ui-…": the person), from no page.
pub const MOVE_ORIGIN: &str = "ui-home";

/// The styles and how they're named (model.ts `STYLES`), with their narrators (styles.ts `VOICES`).
const STYLES: [(&str, &str, Option<&str>); 4] = [
    ("bodycam", "Bodycam", Some(HOUSE_VOICE)),
    ("interrogation", "Interrogation", None),
    ("courtroom", "Courtroom", Some("vVj9i7yXuhHiV9JHF0kj")),
    ("shorts", "Shorts", None),
];

/// A lane's place in the library.
pub fn lane_key(channel: &str, lane: &str) -> String {
    format!("{channel}--{lane}")
}

/// The channel and lane a place in the library is, or `None` when it isn't a lane's.
pub fn lane_of(place: &str) -> Option<(String, String)> {
    let at = place.rfind("--").filter(|at| *at > 0)?;
    let lane = place.get(at + 2..)?;
    LANES.contains(&lane).then(|| {
        (
            place.get(..at).unwrap_or_default().to_owned(),
            lane.to_owned(),
        )
    })
}

/// The place an item's key makes it its own (`<kind>:@<place>/<name>`), or `None` (Edit's shared library).
pub fn own_place_of(key: &str) -> Option<String> {
    let rest = key.split_once(":@")?.1;
    let (place, _) = rest.split_once('/')?;
    let valid = !place.is_empty()
        && place.len() <= 40
        && place
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && place
            .chars()
            .all(|char| char.is_ascii_lowercase() || char.is_ascii_digit() || char == '-');
    let kind = key.split_once(":@")?.0;
    (valid && !kind.is_empty() && kind.chars().all(|char| char.is_ascii_lowercase()))
        .then(|| place.to_owned())
}

fn text<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value.get(name).and_then(Value::as_str)
}

/// A channel's key.
pub fn key_of(channel: &Value) -> &str {
    text(channel, "key").unwrap_or_default()
}

pub fn title_of(channel: &Value) -> &str {
    text(channel, "title").unwrap_or_default()
}

pub fn archived_of(channel: &Value) -> bool {
    channel.get("archived") == Some(&Value::Bool(true))
}

pub fn masked(channel: &Value) -> bool {
    channel.get("masked") == Some(&Value::Bool(true))
}

/// The style a channel's edits are made in: the one set on its page, else its narration's (the editor's recording
/// an interrogation, a voice bodycam).
pub fn style_of(channel: &Value) -> Style {
    let set = channel
        .get("style")
        .filter(|style| !style.is_null())
        .and_then(|style| serde_json::from_value::<Style>(style.clone()).ok());
    set.unwrap_or_else(|| {
        let recorded = channel
            .get("narration")
            .and_then(|narration| text(narration, "kind"))
            == Some("recorded");
        if recorded {
            Style::Interrogation
        } else {
            Style::Bodycam
        }
    })
}

/// What's kept between asks: the channels and groups as last read, and the caches.
#[derive(Default)]
struct Kept {
    known: Vec<Value>,
    groups: Vec<Value>,
    read_at: u64,
    renewed_at: u64,
    videos: HashMap<String, (u64, Value)>,
    voices: Option<(u64, Value)>,
    pub(crate) pictures: Option<(u64, Vec<crate::channel_marks::DrivePicture>)>,
}

/// This server's channels.
#[derive(Default)]
pub struct Channels {
    kept: Mutex<Kept>,
    reading: tokio::sync::Mutex<()>,
}

impl Channels {
    /// Every channel as last read, those put away too.
    pub fn known(&self) -> Vec<Value> {
        self.kept.lock().known.clone()
    }

    /// A project's channel, as last read.
    pub fn channel_of(&self, channel: Option<&str>) -> Option<Value> {
        let channel = channel.filter(|channel| !channel.is_empty())?;
        self.kept
            .lock()
            .known
            .iter()
            .find(|one| key_of(one) == channel)
            .cloned()
    }

    /// The groups as they're shown (their put-away channels left out), as last read.
    pub fn known_groups(&self) -> Vec<Value> {
        let kept = self.kept.lock();
        let put_away = |key: &str| {
            kept.known
                .iter()
                .any(|one| key_of(one) == key && archived_of(one))
        };
        kept.groups
            .iter()
            .filter_map(|group| {
                let channels: Vec<Value> = group
                    .get("channels")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|key| key.as_str().is_some_and(|key| !put_away(key)))
                    .cloned()
                    .collect();
                if channels.is_empty() {
                    return None;
                }
                let mut shown = group.clone();
                if let Some(fields) = shown.as_object_mut() {
                    fields.insert("channels".to_owned(), Value::Array(channels));
                }
                Some(shown)
            })
            .collect()
    }

    fn keep(&self, known: Vec<Value>, groups: Vec<Value>) {
        // Each channel's group and style, where the add-ons and the library's places read them (channels.ts
        // `groupOf`, `placesOf`): the group it names, else the one listing it.
        {
            let mut index = crate::addons::index().write();
            for channel in &known {
                let key = key_of(channel);
                if key.is_empty() {
                    continue;
                }
                let group = text(channel, "group")
                    .filter(|group| !group.is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        groups
                            .iter()
                            .find(|group| {
                                group.get("channels").and_then(Value::as_array).is_some_and(
                                    |list| list.iter().any(|one| one.as_str() == Some(key)),
                                )
                            })
                            .map(|group| key_of(group).to_owned())
                    });
                match group {
                    Some(group) => index.groups.insert(key.to_owned(), group),
                    None => index.groups.remove(key),
                };
                index.styles.insert(key.to_owned(), style_of(channel));
            }
        }
        let mut kept = self.kept.lock();
        kept.known = known;
        kept.groups = groups;
        kept.read_at = now_ms();
    }

    /// A channel's group, as last read (channels.ts `groupOf`): None when it's in none.
    pub fn group_of(&self, channel: &str) -> Option<Value> {
        let kept = self.kept.lock();
        let named = kept
            .known
            .iter()
            .find(|one| key_of(one) == channel)
            .and_then(|one| text(one, "group"))
            .filter(|group| !group.is_empty())
            .map(str::to_owned);
        let key = named.or_else(|| {
            kept.groups
                .iter()
                .find(|group| {
                    group
                        .get("channels")
                        .and_then(Value::as_array)
                        .is_some_and(|list| list.iter().any(|one| one.as_str() == Some(channel)))
                })
                .map(|group| key_of(group).to_owned())
        })?;
        Some(
            kept.groups
                .iter()
                .find(|group| key_of(group) == key)
                .cloned()
                .unwrap_or_else(|| json!({ "key": key, "lanes": { "ideas": "", "thumbnails": "", "script": "", "edit": "" }, "channels": [channel] })),
        )
    }

    /// A group as it's called: its channels' names together (those put away left out unless that's all).
    pub fn group_name(&self, group: &Value) -> String {
        let kept = self.kept.lock();
        let listed: Vec<&str> = group
            .get("channels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let put_away = |key: &str| {
            kept.known
                .iter()
                .any(|one| key_of(one) == key && archived_of(one))
        };
        let shown: Vec<&str> = listed
            .iter()
            .copied()
            .filter(|key| !put_away(key))
            .collect();
        let named = if shown.is_empty() { listed } else { shown };
        let titles: Vec<String> = named
            .iter()
            .filter_map(|key| {
                kept.known
                    .iter()
                    .find(|one| key_of(one) == *key)
                    .map(|one| title_of(one).to_owned())
            })
            .collect();
        match titles.as_slice() {
            [] => String::new(),
            [one] => one.clone(),
            [rest @ .., last] => format!("{} & {last}", rest.join(", ")),
        }
    }

    /// Where a lesson of a channel's lane is kept, and how it's said ("" in no group): its group's unless `given`
    /// says this channel alone ("channel"); a channel in no group its own (channels.ts `keptIn`).
    pub fn kept_in(
        &self,
        channel: &str,
        lane: &str,
        given: Option<&Value>,
    ) -> Result<(String, String), String> {
        let given = given.filter(|value| !value.is_null());
        if let Some(given) = given {
            if given.as_str() != Some("group") && given.as_str() != Some("channel") {
                return Err("for is \"group\" or \"channel\"".to_owned());
            }
        }
        let Some(group) = self.group_of(channel) else {
            return Ok((lane_key(channel, lane), String::new()));
        };
        if given.and_then(Value::as_str) == Some("channel") {
            return Ok((lane_key(channel, lane), "for this channel only".to_owned()));
        }
        Ok((
            lane_key(key_of(&group), lane),
            format!("for the group ({})", self.group_name(&group)),
        ))
    }

    /// Read again at the next ask (one was just added or changed here).
    pub fn forget(&self) {
        self.kept.lock().read_at = 0;
    }

    /// Tests: the channels as given.
    pub fn use_for_tests(&self, known: Vec<Value>, groups: Vec<Value>) {
        self.keep(known, groups);
    }

    pub(crate) fn pictures(&self) -> Option<(u64, Vec<crate::channel_marks::DrivePicture>)> {
        self.kept.lock().pictures.clone()
    }

    pub(crate) fn keep_pictures(&self, pictures: Vec<crate::channel_marks::DrivePicture>) {
        self.kept.lock().pictures = Some((now_ms(), pictures));
    }
}

/// Whether this computer can reach the channels: signed in (or a relay token).
pub fn enabled(app: &App) -> bool {
    app.relay.cloud_enabled()
}

/// Whether the person here is a teacher (`agent.teach`; an admin, or nobody signed in, is one).
pub fn teacher(app: &App) -> bool {
    app.store
        .signed
        .granted()
        .is_none_or(|given| given.contains("agent.teach"))
}

pub fn need_cloud(app: &App) -> ApiResult<()> {
    if enabled(app) {
        Ok(())
    } else {
        Err(bad("Channels need this computer signed in to Edit."))
    }
}

pub fn need_teacher(app: &App) -> ApiResult<()> {
    need_cloud(app)?;
    if teacher(app) {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Adding a channel or changing one is a teacher's: an admin can make you one at accounts.spheceo.com.",
        ))
    }
}

/// A failure of the relay or mamagi as a route says it: offline-looking ones as 503 with what to do, a teacher's or
/// a forbidden one as 403, the rest as 400 in their words.
pub fn asked(said: &str) -> ApiError {
    let message = readable(said);
    let lower = message.to_lowercase();
    let offline = [
        "could not reach",
        "didn't answer within",
        "etimedout",
        "econnrefused",
        "getaddrinfo",
        "socket connection was closed",
        "offline",
    ]
    .iter()
    .any(|word| lower.contains(word));
    if offline {
        diag::warn("channels", &message);
        return ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Couldn't reach Edit's cloud: check the connection, then try again in a moment.",
        );
    }
    if lower.contains("teacher") || lower.contains("forbidden") || lower.contains("403") {
        ApiError::new(StatusCode::FORBIDDEN, message)
    } else {
        bad(message)
    }
}

fn convex_asked(failure: &ConvexFailure) -> ApiError {
    asked(&failure.said)
}

/// A Convex query, its failure said as a route says it.
pub async fn query(app: &App, path: &str, args: Value) -> ApiResult<Value> {
    app.cloud
        .query(path, &args)
        .await
        .map_err(|failure| convex_asked(&failure))
}

/// A Convex mutation, its failure said as a route says it.
pub async fn mutation(app: &App, path: &str, args: Value) -> ApiResult<Value> {
    app.cloud
        .mutation(path, &args)
        .await
        .map_err(|failure| convex_asked(&failure))
}

/// A relay call's JSON, its failure said as a route says it.
pub async fn relay_get(app: &App, route: &str, feature: &str) -> ApiResult<Value> {
    app.relay
        .json(
            reqwest::Method::GET,
            route,
            None,
            feature,
            Duration::from_secs(30),
        )
        .await
        .map_err(|error| asked(error.message()))
}

fn as_list(value: Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items,
        _ => Vec::new(),
    }
}

/// The groups this person sees, with their put-away channels when `archived` (none from a mamagi before groups).
async fn list_groups(app: &App, archived: bool) -> Vec<Value> {
    let args = if archived {
        json!({ "archived": true })
    } else {
        json!({})
    };
    match app.cloud.query("groups:listGroups", &args).await {
        Ok(groups) => as_list(groups),
        Err(failure) => {
            diag::warn(
                "channels",
                &format!("the channel groups from the cloud: {}", failure.message()),
            );
            Vec::new()
        }
    }
}

/// The channels, newest change first (what's put away only with `archived`); kept for finding work's channel.
pub async fn list(app: &App, with_archived: bool) -> ApiResult<Vec<Value>> {
    let (found, groups) = tokio::join!(
        query(app, "channels:listChannels", json!({ "archived": true })),
        list_groups(app, true)
    );
    let found = as_list(found?);
    app.channels.keep(found.clone(), groups);
    Ok(if with_archived {
        found
    } else {
        found.into_iter().filter(|one| !archived_of(one)).collect()
    })
}

/// Reads the channels again, at most every 30 s, waiting at most 20 s: a failure keeps what was read before.
pub async fn refresh(app: &App) {
    if !enabled(app) {
        return;
    }
    let fresh = now_ms().saturating_sub(app.channels.kept.lock().read_at) < FRESH_MS;
    if fresh {
        return;
    }
    let read = async {
        let _reading = app.channels.reading.lock().await;
        if now_ms().saturating_sub(app.channels.kept.lock().read_at) < FRESH_MS {
            return;
        }
        if let Err(error) = list(app, false).await {
            app.channels.kept.lock().read_at = now_ms().saturating_sub(FRESH_MS) + 5_000;
            diag::warn(
                "channels",
                &format!("the channels from the cloud: {}", error.message),
            );
        }
    };
    let _ = tokio::time::timeout(READ_WAIT, read).await;
}

/// A project's narrator (channels.ts `voiceOf`): its channel's voice, else its style's (None: the house voice).
pub async fn voice_of(app: &App, project: &edit_core::Project) -> Option<String> {
    if let Some(channel) = project
        .channel
        .as_deref()
        .filter(|channel| !channel.is_empty())
    {
        refresh(app).await;
        match app.channels.channel_of(Some(channel)) {
            Some(known) => {
                let narration = known.get("narration");
                if narration.and_then(|narration| text(narration, "kind")) == Some("voice") {
                    if let Some(voice) = narration.and_then(|narration| text(narration, "id")) {
                        return Some(voice.to_owned());
                    }
                }
            }
            None => diag::warn(
                "channels",
                &format!("channel {channel} isn't known here: its voice-over is made in its style's voice"),
            ),
        }
    }
    let style = serde_json::to_value(project.style).ok();
    STYLES
        .iter()
        .find(|(value, _, _)| style.as_ref().and_then(Value::as_str) == Some(*value))
        .and_then(|(_, _, voice)| voice.map(str::to_owned))
}

/// The channel as this person sees it, or `None` when it isn't there for them.
pub async fn get(app: &App, key: &str) -> ApiResult<Option<Value>> {
    let found = query(app, "channels:getChannel", json!({ "key": key })).await?;
    Ok((!found.is_null()).then_some(found))
}

/// A channel as this person sees it, for a route: 404 when it isn't there for them.
pub async fn read(app: &App, key: &str) -> ApiResult<Value> {
    need_cloud(app)?;
    get(app, key)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("no channel {key}")))
}

/// A channel work may be made for: there for this person, and not put away.
pub async fn active_channel(app: &App, key: &str) -> ApiResult<Value> {
    need_cloud(app)?;
    let Some(channel) = get(app, key).await? else {
        return Err(bad("That channel isn't in Edit, or isn't shown to your account: pick another, or ask an admin to give it to you."));
    };
    if archived_of(&channel) {
        return Err(bad(format!(
            "{} was put away: an admin can bring it back (add it again), or pick another channel.",
            title_of(&channel)
        )));
    }
    Ok(channel)
}

/// A channel their token doesn't carry, never named (Sphe, Dec 17: errors show no channel outside their permissions).
pub const NOT_GIVEN: &str =
    "That channel isn't given to your account yet: ask an admin to give it to you at accounts.spheceo.com.";

/// Whether this person's token carries `keys` (a channel given since it was issued is in mamagi's grants at once
/// but in the token only when it's renewed): a fresh token asked for once a minute at most when one is missing.
pub async fn token_carries(app: &App, keys: &[String]) -> bool {
    let missing = || {
        let given = app.store.signed.granted();
        keys.iter()
            .any(|key| !kinds::may_channel(Some(key), given.as_deref()))
    };
    if !missing() {
        return true;
    }
    let ask = {
        let mut kept = app.channels.kept.lock();
        let ask = now_ms().saturating_sub(kept.renewed_at) > 60_000;
        if ask {
            kept.renewed_at = now_ms();
        }
        ask
    };
    if ask {
        app.accounts.renew().await;
    }
    !missing()
}

/// Dec 18: The port stopped offering the forms set by the channel's Shorts add-on.
pub fn with_made(mut channel: Value) -> Value {
    let forms = crate::addons::forms_of(key_of(&channel));
    if let Some(fields) = channel.as_object_mut().filter(|_| forms != ["long"]) {
        fields.insert("forms".to_owned(), json!(forms));
    }
    channel
}

/// Dec 18: The port ignored the Shorts add-on when choosing the frame of a new edit.
pub fn frame_of(channel: &Value, form: Option<&str>, given: Settings) -> ApiResult<Settings> {
    let forms = crate::addons::forms_of(key_of(channel));
    match form {
        Some("short") if !forms.contains(&"short") => {
            return Err(bad(format!(
                "{} doesn't make Shorts: its edits are long form.",
                title_of(channel)
            )))
        }
        Some("long") if !forms.contains(&"long") => {
            return Err(bad(format!("{} makes Shorts only.", title_of(channel))));
        }
        None | Some("long" | "short") => {}
        Some(_) => return Err(bad("form is \"long\" or \"short\"")),
    }
    if forms == ["long"] {
        return Ok(given);
    }
    let (width, height) = if form == Some("short") || forms == ["short"] {
        (1080, 1920)
    } else {
        let wide = Settings::default();
        (wide.width, wide.height)
    };
    Ok(Settings {
        width,
        height,
        ..given
    })
}

/// `POST /api/projects` with a channel: made with no channel, then given it in a save held to the kinds rule on
/// both sides (`kinds::starting_on`); refused on its channel, nothing is left behind.
pub async fn create_channel_project(
    app: &Arc<App>,
    body: &Body,
    name: &str,
    key: &str,
    settings: Settings,
    person: bool,
) -> ApiResult<Response> {
    let channel = if key.is_empty() {
        None
    } else {
        Some(active_channel(app, key).await?)
    };
    let Some(channel) = channel else {
        return Err(bad("channel is a channel's key"));
    };
    let style = style_of(&channel);
    let channel_key = key_of(&channel).to_owned();
    if !token_carries(app, std::slice::from_ref(&channel_key)).await {
        return Err(ApiError::new(StatusCode::FORBIDDEN, NOT_GIVEN));
    }
    let compilation = body.boolean("compilation")?;
    let form = body.string("form")?;
    tokio::join!(refresh(app), crate::skills::refresh(app));
    let frame = frame_of(&channel, form.as_deref(), settings)?;
    let channel_compilation = channel
        .get("compilation")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let app = Arc::clone(app);
    let name = name.to_owned();
    let live = blocking(move || {
        let made = app
            .store
            .create_as(&name, style, frame, !person)
            .map_err(bad)?;
        let id = made.project.id.clone();
        let given = kinds::starting_on(&channel_key, || {
            app.store.update(&id, "channel", |project| {
                project.channel = Some(channel_key.clone());
                if let Some(compilation) = compilation.filter(|asked| *asked != channel_compilation)
                {
                    project.compilation = Some(compilation);
                }
                Ok(())
            })
        });
        match given {
            Ok((live, ())) => {
                app.store.set_active(&live.project.id);
                Ok(live)
            }
            Err(why) => {
                // Refused on its channel: no untitled project left behind with none.
                app.store.delete(&id);
                Err(bad(why))
            }
        }
    })
    .await??;
    Ok(live_json(&live))
}

/// What one taught thing is, on a channel's page.
fn taught_item(item: &Value) -> Value {
    json!({
        "kind": item.get("kind").cloned().unwrap_or(Value::Null),
        "key": item.get("key").cloned().unwrap_or(Value::Null),
        "name": item.get("name").cloned().unwrap_or(Value::Null),
        "note": item.get("note").cloned().unwrap_or(Value::Null),
        "category": item.get("category").cloned().unwrap_or(Value::Null),
    })
}

/// What each of a channel's (or a group's) lanes has been taught: its own lessons, effects and sounds (never its
/// add-ons).
pub async fn taught_of(app: &App, channel: &str) -> ApiResult<Value> {
    let (skills, templates, sounds) = tokio::join!(
        query(
            app,
            "edit:listLibrary",
            json!({ "kind": "skill", "owned": true })
        ),
        query(
            app,
            "edit:listLibrary",
            json!({ "kind": "template", "owned": true })
        ),
        query(
            app,
            "edit:listLibrary",
            json!({ "kind": "sound", "owned": true })
        ),
    );
    let mut out: serde_json::Map<String, Value> = LANES
        .iter()
        .map(|lane| ((*lane).to_owned(), Value::Array(Vec::new())))
        .collect();
    for item in [skills?, templates?, sounds?].into_iter().flat_map(as_list) {
        let kind = text(&item, "kind").unwrap_or_default();
        if kind == "skill" && text(&item, "name").is_some_and(|name| name.starts_with(ADDON_PREFIX))
        {
            continue;
        }
        let place = text(&item, "key")
            .and_then(own_place_of)
            .unwrap_or_default();
        let Some((owner, lane)) = lane_of(&place) else {
            continue;
        };
        if owner != channel {
            continue;
        }
        if let Some(Value::Array(items)) = out.get_mut(&lane) {
            items.push(taught_item(&item));
        }
    }
    Ok(Value::Object(out))
}

/// Who narrates for whom: each style with a narrator of its own, then each channel's voice.
pub fn used_voices(given: &[Value]) -> Vec<Value> {
    let mut used: Vec<Value> = STYLES
        .iter()
        .filter_map(|(_, label, voice)| {
            voice.map(|voice| json!({ "voice": voice, "label": label }))
        })
        .collect();
    for channel in given {
        let narration = channel.get("narration");
        if narration.and_then(|narration| text(narration, "kind")) == Some("voice") {
            if let Some(voice) = narration.and_then(|narration| text(narration, "id")) {
                used.push(json!({ "voice": voice, "label": title_of(channel), "channel": key_of(channel) }));
            }
        }
    }
    used
}

/// The voices that could narrate (the relay's `/v1/voices`), kept ten minutes.
pub async fn voices(app: &App) -> ApiResult<Value> {
    if let Some((at, listing)) = app.channels.kept.lock().voices.clone() {
        if now_ms().saturating_sub(at) < VOICES_FRESH_MS {
            return Ok(listing);
        }
    }
    let listing = app
        .relay
        .json(
            reqwest::Method::GET,
            "/v1/voices",
            None,
            "voices",
            Duration::from_secs(300),
        )
        .await
        .map_err(|error| asked(error.message()))?;
    app.channels.kept.lock().voices = Some((now_ms(), listing.clone()));
    Ok(listing)
}

/// What YouTube says of the channel a link is to, as the relay reads it.
pub async fn resolve(app: &App, url: &str) -> ApiResult<Value> {
    let mut route = reqwest::Url::parse("http://relay/v1/channels/resolve")
        .map_err(|error| bad(error.to_string()))?;
    route.query_pairs_mut().append_pair("url", url);
    let found = relay_get(app, &relative(&route), "YouTube's channels").await?;
    Ok(found.get("channel").cloned().unwrap_or(Value::Null))
}

/// A URL's path and query, as a relay route.
fn relative(url: &reqwest::Url) -> String {
    match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    }
}

/// A channel's most viewed or newest videos (`count` of them, 50 at most), read at most every six hours (YouTube's quota is a day's).
pub async fn videos_of(app: &App, link: &str, order: &str, count: usize) -> ApiResult<Value> {
    let key = format!("{order} {count} {}", link.trim());
    if let Some((at, found)) = app.channels.kept.lock().videos.get(&key).cloned() {
        if now_ms().saturating_sub(at) < VIDEOS_FRESH_MS {
            return Ok(found);
        }
    }
    let mut route = reqwest::Url::parse("http://relay/v1/channels/videos")
        .map_err(|error| bad(error.to_string()))?;
    route
        .query_pairs_mut()
        .append_pair("url", link.trim())
        .append_pair("order", order)
        .append_pair("count", &count.to_string());
    let found = relay_get(app, &relative(&route), "YouTube's channels").await?;
    app.channels
        .kept
        .lock()
        .videos
        .insert(key, (now_ms(), found.clone()));
    Ok(found)
}

/// The Trello board's ids: 24 hex digits.
fn trello_id(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|id| {
        id.len() == 24
            && id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

/// A board as the page sends it back to be kept, or null for none.
pub fn trello_of(given: &Value) -> ApiResult<Value> {
    if given.is_null() {
        return Ok(Value::Null);
    }
    let refused = || {
        bad("trello is the board read from its link ({boardId, name, url, lanes}), or null for none")
    };
    let lanes = given
        .get("lanes")
        .and_then(Value::as_array)
        .ok_or_else(refused)?;
    let fine = trello_id(given.get("boardId"))
        && given.get("name").is_some_and(Value::is_string)
        && given.get("url").is_some_and(Value::is_string)
        && lanes.iter().all(|lane| {
            trello_id(lane.get("id")) && lane.get("name").is_some_and(Value::is_string)
        });
    if !fine {
        return Err(refused());
    }
    Ok(json!({
        "boardId": given["boardId"],
        "name": given["name"],
        "url": given["url"],
        "lanes": lanes.iter().map(|lane| json!({ "id": lane["id"], "name": lane["name"] })).collect::<Vec<_>>(),
    }))
}

/// Who narrates, as the page sends it.
pub fn narration_of(given: &Value) -> ApiResult<Value> {
    match text(given, "kind") {
        Some("recorded") => Ok(json!({ "kind": "recorded" })),
        Some("voice") => {
            let id = text(given, "id").map(str::trim).filter(|id| !id.is_empty());
            match id {
                Some(id) => Ok(json!({
                    "kind": "voice",
                    "id": id,
                    "name": text(given, "name").unwrap_or(id),
                })),
                None => Err(bad(
                    "narration is {kind: \"voice\", id, name} or {kind: \"recorded\"}",
                )),
            }
        }
        _ => Err(bad(
            "narration is {kind: \"voice\", id, name} or {kind: \"recorded\"}",
        )),
    }
}

/// Whether a style is one of Edit's.
pub fn known_style(given: &str) -> bool {
    STYLES.iter().any(|(value, _, _)| *value == given)
}

pub fn style_values() -> String {
    STYLES
        .iter()
        .map(|(value, _, _)| *value)
        .collect::<Vec<_>>()
        .join(", ")
}

// ── An older edit onto a channel (channel_move.ts, prepare_channel.ts) ──

/// The work on edit `id` that holds a move, in words (busy.ts `workFor`): jobs in the table and a running export.
pub fn work_for(app: &App, id: &str) -> Vec<String> {
    let mut said: Vec<String> = Vec::new();
    for job in app.jobs.list() {
        if job.project == id && job.live() {
            let words = match job.kind.as_str() {
                "export" => "an export",
                "archive" => "an export going up to the cloud",
                "drive" => "an upload to Drive",
                "smooth" => "smoothing",
                "watch" => "a watch",
                "upload" => "an upload",
                "map" => "a map shot",
                "case" | "footage" | "media" => "a footage import",
                "full" => "a share's full-quality file",
                "share" => "a share",
                "fix" => "a feedback fix",
                "turn" => "an agent turn",
                "idea" => "Claude on an idea",
                "thumbnail" => "Claude on a thumbnail",
                "playback" => "a smooth playback render",
                "clean" => "cleaning overlays",
                "script" | "missing" => "a script's import",
                "hunt" => "a script's footage search",
                _ => "work",
            };
            said.push(words.to_owned());
        }
    }
    if app.exports.running().iter().any(|running| running == id) {
        said.push("an export".to_owned());
    }
    let mut seen = std::collections::HashSet::new();
    said.retain(|one| seen.insert(one.clone()));
    said
}

fn listed(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn capital(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default()
}

/// Prepares an unassigned project `id` for `channel`, in one revision (its channel and `removal_held`); refused in
/// words that say what to do. `{id, channel, rev}`.
pub async fn convert(app: &Arc<App>, id: &str, channel: &Value) -> ApiResult<Value> {
    let key = key_of(channel).to_owned();
    let title = title_of(channel).to_owned();
    let app = Arc::clone(app);
    let id = id.to_owned();
    blocking(move || {
        if app.store.get(&id).is_none() {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                "This edit isn't on this computer: open it here once, then move it.",
            ));
        }
        // The cloud's lock first (taking a newer version from the cloud as it does), so what's checked below is what's
        // moved (cloud_projects.rs).
        app.cloud_projects
            .may_write_blocking(&id, false, false)
            .map_err(|why| ApiError::new(StatusCode::CONFLICT, why))?;
        let Some(before) = app.store.get(&id) else {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                "This edit isn't on this computer: open it here once, then move it.",
            ));
        };
        if let Some(has) = before
            .project
            .channel
            .as_deref()
            .filter(|has| !has.is_empty())
        {
            if has == key {
                return Ok(json!({ "id": id, "channel": key, "rev": before.rev }));
            }
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "This project already has a channel. Open it again.",
            ));
        }
        let mut after = (*before.project).clone();
        after.channel = Some(key.clone());
        let given = app.store.signed.granted();
        if let Some(refused) = given.as_deref().and_then(|given| {
            kinds::refusal_of(
                &crate::store::shape_of(&before.project),
                &crate::store::shape_of(&after),
                Some(given),
            )
        }) {
            return Err(ApiError::new(StatusCode::FORBIDDEN, refused));
        }
        let running = work_for(&app, &id);
        if !running.is_empty() {
            let (verb, it) = if running.len() == 1 {
                ("is", "it's")
            } else {
                ("are", "they're")
            };
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                format!(
                    "{} {verb} under way on this edit: move it once {it} done.",
                    capital(&listed(&running))
                ),
            ));
        }
        let moved = app.store.update(&id, MOVE_ORIGIN, |project| {
            match project.channel.as_deref().filter(|has| !has.is_empty()) {
                Some(has) if has == key => Ok(false),
                Some(_) => Err("This project already has a channel. Open it again.".to_owned()),
                None => {
                    project.channel = Some(key.clone());
                    project.removal_held = true;
                    Ok(true)
                }
            }
        });
        let (live, changed) = moved.map_err(|why| ApiError::new(StatusCode::CONFLICT, why))?;
        if changed {
            diag::info(
                "channels",
                &format!(
                    "{} moved onto {title} at rev {}",
                    live.project.name, live.rev
                ),
            );
        }
        Ok(json!({ "id": id, "channel": key, "rev": live.rev }))
    })
    .await?
}

/// The channel a Convex row links an edit to, when it says one (403 and 404 read as none).
pub(crate) async fn linked_channel(
    app: &App,
    path: &str,
    args: Value,
) -> ApiResult<Option<String>> {
    match app.cloud.query(path, &args).await {
        Ok(row) => Ok(row
            .get("summary")
            .and_then(|summary| text(summary, "channel"))
            .map(str::to_owned)),
        Err(failure) if matches!(failure.status, Some(403 | 404)) => Ok(None),
        Err(failure) => Err(convex_asked(&failure)),
    }
}

/// An explicit choice or an existing link names the destination; a video's kind alone cannot.
pub(crate) async fn destination(
    app: &App,
    choice: Option<&Value>,
    linked: Option<&str>,
) -> ApiResult<Option<Value>> {
    let Some(choice) = choice else {
        let Some(linked) = linked.filter(|linked| !linked.is_empty()) else {
            return Ok(None);
        };
        let found = get(app, linked).await?;
        let Some(found) = found.filter(|found| !archived_of(found)) else {
            return Ok(None);
        };
        if !token_carries(app, &[key_of(&found).to_owned()]).await {
            return Ok(None);
        }
        return Ok(Some(found));
    };
    let Some(choice) = choice.as_str().filter(|choice| !choice.is_empty()) else {
        return Err(bad("Choose a channel for this project."));
    };
    let found = active_channel(app, choice).await?;
    if !token_carries(app, &[key_of(&found).to_owned()]).await {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Ask an admin to give you this channel, or choose another.",
        ));
    }
    Ok(Some(found))
}

/// `/api/projects/{id}/prepare`: an edit made before projects belonged to channels, prepared at its first open.
/// `{state: "ready"}`, `{state: "ready", moved: true}` or `{state: "choose-channel"}`.
pub async fn prepare_edit(app: &Arc<App>, id: &str, choice: Option<Value>) -> ApiResult<Value> {
    let ready = json!({ "state": "ready" });
    let live = {
        let (app, id) = (Arc::clone(app), id.to_owned());
        blocking(move || crate::routes::live_or_404(&app, &id)).await??
    };
    let project = &live.project;
    let has_channel = project
        .channel
        .as_deref()
        .is_some_and(|channel| !channel.is_empty());
    if has_channel || project.origin.as_deref() == Some("dev") || !app.cloud.enabled() {
        return Ok(ready);
    }
    let script = project
        .script
        .as_ref()
        .and_then(|script| script.source.as_deref())
        .and_then(crate::project_script::script_of_source)
        .map(str::to_owned);
    let mut linked = project
        .channel
        .clone()
        .filter(|channel| !channel.is_empty());
    if linked.is_none() && choice.is_none() {
        if let Some(script) = script {
            linked =
                linked_channel(app, "scripts:getScript", json!({ "scriptId": script })).await?;
        }
    }
    let Some(channel) = destination(app, choice.as_ref(), linked.as_deref()).await? else {
        return Ok(json!({ "state": "choose-channel" }));
    };
    convert(app, id, &channel).await?;
    Ok(json!({ "state": "ready", "moved": true }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn new_edit_follows_channel_forms() {
        let key = "frame-of-test";
        let channel = json!({"key": key, "title": "Test"});
        let given = Settings {
            width: 100,
            height: 100,
            fps: 24,
            ntsc: true,
        };
        assert!(with_made(channel.clone()).get("forms").is_none());
        assert_eq!(frame_of(&channel, None, given).unwrap().width, 100);
        assert!(frame_of(&channel, Some("short"), given).is_err());

        let place = crate::addons::lane_key(key, "edit");
        for (setting, forms) in [
            ("short", json!(["short"])),
            ("both", json!(["long", "short"])),
        ] {
            crate::addons::index()
                .write()
                .at
                .entry(place.clone())
                .or_default()
                .insert(
                    "short-form".into(),
                    crate::addons::Item {
                        on: true,
                        settings: json!({"forms": setting}).as_object().unwrap().clone(),
                        from: "channel",
                        key: place.clone(),
                        latest: None,
                    },
                );
            assert_eq!(with_made(channel.clone())["forms"], forms);
            let short = frame_of(&channel, Some("short"), given).unwrap();
            assert_eq!(
                (short.width, short.height, short.fps, short.ntsc),
                (1080, 1920, 24, true)
            );
            let default = frame_of(&channel, None, given).unwrap();
            assert_eq!(default.width, if setting == "short" { 1080 } else { 1920 });
            assert_eq!(
                frame_of(&channel, Some("long"), given).is_ok(),
                setting == "both"
            );
        }
        crate::addons::index().write().at.remove(&place);
    }

    use super::*;

    #[test]
    fn lanes_and_places() {
        assert_eq!(lane_key("drin", "edit"), "drin--edit");
        assert_eq!(
            lane_of("drin--edit"),
            Some(("drin".to_owned(), "edit".to_owned()))
        );
        assert_eq!(lane_of("drin"), None);
        assert_eq!(lane_of("drin--other"), None);
        assert_eq!(
            own_place_of("skill:@drin--edit/pace"),
            Some("drin--edit".to_owned())
        );
        assert_eq!(own_place_of("skill:pace"), None);
    }

    #[test]
    fn styles_come_from_the_page_then_the_narration() {
        assert_eq!(style_of(&json!({ "style": "courtroom" })), Style::Courtroom);
        assert_eq!(
            style_of(&json!({ "narration": { "kind": "recorded" } })),
            Style::Interrogation
        );
        assert_eq!(
            style_of(&json!({ "style": null, "narration": null })),
            Style::Bodycam
        );
    }

    #[test]
    fn offline_failures_are_said_plainly() {
        assert_eq!(
            asked("could not reach Edit's relay: dns").status,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            asked("Uncaught Error: only a teacher may").status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(asked("no such channel").status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn used_voices_lists_the_styles_then_channels() {
        let used = used_voices(&[
            json!({ "key": "a", "title": "A", "narration": { "kind": "voice", "id": "v1" } }),
        ]);
        assert_eq!(used[0]["label"], "Bodycam");
        assert_eq!(used.last().unwrap()["channel"], "a");
    }
}
