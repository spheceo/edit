//! Commentary's visual research (commentary_sources.ts, youtube_research.ts): YouTube searched and read without
//! downloading its footage, chosen ranges brought in, and the details a commentary graphic shows of a video, a channel
//! or an X post. Every source the agent brings in is kept in `<home>/research/<project>/broll.json` with the beat and
//! the source's clock, so later edits reuse them.
//!
//! - `search_broll`: up to eight searches, two at a time; with none, what's been gathered so far and the commentary
//!   brand kit (assets/commentary: the Internet Janitor wallpaper with every case marking removed, the avatar, the
//!   subscribe button, a light leak and the moving background), imported into the project.
//! - `read_broll_source`: a video's details, English captions (each line at its second) and top comments, read once
//!   into `research/<project>/youtube/<id>/source.json`.
//! - `import_broll`: 1–12 ranges. A YouTube video is downloaded whole once (where a script's import and refetch.rs
//!   keep it, `<home>/media/drive/youtube/<id>/`), the ranges cut from it as a script's footage is (script_import.rs
//!   `excerpts`: at a keyframe before each, nearby ones merged, a video mostly used kept whole), each excerpt imported
//!   with its origin (`youtube:<id>#from-to`) so the footage sweep can fetch it again. The Bun server cut ranges from
//!   YouTube straight into the cloud and needed cloud storage; here any project can, and a cloud project's excerpts go
//!   up as any import's do. A post (an Instagram reel, an X or TikTok video, a Reddit clip) or a Drive file is brought
//!   in whole (links.rs `fetch`), a picture placed as one. Two videos and three posts at a time; `wait {for:
//!   ["import"]}` says what's coming meanwhile (coming.rs).
//! - `record_broll_observations`: what the agent saw in an imported range, kept beside it.
//! - `youtube_reference`, `tweet_reference` (the `post-details` add-on): a video's or channel's details, thumbnail and
//!   avatar, or an X post's words, date and avatar, for commentary_youtube, commentary_channel and the post card.
//!
//! - `capture_evidence`: real page pixels (browser/evidence.rs: an article's paragraph, a post, a channel, a court
//!   paper's page; walls taken off, a login or parked domain refused), imported as a picture with the phrase's lines
//!   for highlight_evidence. Horror (`horror-look`) shows a page whole and close, never a line of it.
//!
//! Horror never uses another channel's coverage of the story (`no-competitor-footage`): left out of searches and
//! refused at import (`competitor`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::coming::{self, Kind};
use crate::mcp::registry::{text, Answer, ToolCall};
use crate::mcp::stable_stringify;
use crate::mcp::tools::common::{blocking, live};
use crate::App;

type Fields = Map<String, Value>;

/// The commentary brand kit, as the Bun server embedded it.
const BRAND: [(&str, &[u8], &str); 5] = [
    (
        "background",
        include_bytes!("../../../assets/commentary/background.png"),
        "png",
    ),
    (
        "avatar",
        include_bytes!("../../../assets/commentary/avatar.png"),
        "png",
    ),
    (
        "subscribe",
        include_bytes!("../../../assets/commentary/subscribe.png"),
        "png",
    ),
    (
        "light-leak",
        include_bytes!("../../../assets/commentary/light-leak.mp4"),
        "mp4",
    ),
    (
        "background-motion",
        include_bytes!("../../../assets/commentary/background-motion.mp4"),
        "mp4",
    ),
];

fn research_dir(app: &App, project: &str) -> PathBuf {
    app.store.home().join("research").join(project)
}

fn broll_file(app: &App, project: &str) -> PathBuf {
    research_dir(app, project).join("broll.json")
}

fn hex(bytes: &[u8]) -> String {
    crate::tunnel::hex(&Sha256::digest(bytes))
}

/// What's kept in broll.json (an empty object before the first search).
fn kept(app: &App, project: &str) -> Fields {
    std::fs::read(broll_file(app, project))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

/// A source the agent brought in, kept in research/<project>/broll.json (blocking: a small file).
pub fn keep(app: &App, project: &str, key: &str, value: Value) -> Result<(), String> {
    static WRITING: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _held = WRITING.lock();
    let path = broll_file(app, project);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    }
    let mut saved = kept(app, project);
    saved.insert(key.to_owned(), value);
    let body =
        serde_json::to_vec_pretty(&Value::Object(saved)).map_err(|error| error.to_string())?;
    crate::files::write_atomic(&path, &body).map_err(|error| error.to_string())
}

async fn keep_off(app: &Arc<App>, project: &str, key: String, value: Value) -> Result<(), String> {
    let (app, project) = (Arc::clone(app), project.to_owned());
    blocking(move || keep(&app, &project, &key, value)).await
}

/// Imports `path` into the project as the agent's (blocking work off the async thread): its media id, or why not.
async fn import_one(
    app: &Arc<App>,
    project: &str,
    path: PathBuf,
    origin: Option<String>,
) -> Result<String, String> {
    let (app, project) = (Arc::clone(app), project.to_owned());
    blocking(move || {
        let given = [(path.to_string_lossy().into_owned(), origin)];
        let imported =
            crate::import::import_from(&app, &project, &given, false, crate::mcp::ORIGIN)?;
        imported
            .added
            .first()
            .cloned()
            .ok_or_else(|| imported.errors.join("; "))
    })
    .await
}

/// A media of the project, as it is now.
fn media_of(app: &App, project: &str, id: &str) -> Option<edit_core::Media> {
    app.store.get(project)?.project.media(id).cloned()
}

fn has_addon(app: &App, project: &str, name: &str) -> bool {
    app.store
        .get(project)
        .is_some_and(|live| crate::addons::has(&live.project, name))
}

// ---------------------------------------------------------------------------
// Asking YouTube

/// A research question for YouTube (a search, a video's details or captions, a channel), `args` then the target.
/// Other channels' videos, so asked as an idea's are (ideas/youtube.rs `ask`): through the proxy first, each try from
/// an address of its own, this computer's only when that's refused. Each try ends after two minutes.
pub async fn run(app: &App, args: &[&str], target: &str) -> Result<String, String> {
    let mut given: Vec<String> = ["--no-warnings", "--socket-timeout", "20"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    given.extend(args.iter().map(|arg| (*arg).to_owned()));
    // An 11-character target is read as a video id by `ask`.
    let target = if target.len() == 11 && target.starts_with("ytsearch") {
        format!("{target} ")
    } else {
        target.to_owned()
    };
    match crate::ideas::youtube::ask(app, &target, &given, |asked| asked.code == 0, None).await {
        Ok(asked) => Ok(asked.stdout),
        Err(unanswered) if !unanswered.gone => Err(
            "YouTube turned Edit away just now; try again in a few minutes, or use an already supplied source".to_owned(),
        ),
        Err(_) => Err("YouTube research failed or timed out; try another query or use an already supplied source".to_owned()),
    }
}

async fn run_json(app: &App, args: &[&str], target: &str) -> Result<Value, String> {
    let said = run(app, args, target).await?;
    serde_json::from_str(&said).map_err(|_| "YouTube's answer didn't read; try again".to_owned())
}

fn field<'a>(value: &'a Value, name: &str) -> &'a Value {
    value.get(name).unwrap_or(&Value::Null)
}

fn or_value(value: &Value, first: &str, then: &str) -> Value {
    let one = field(value, first);
    if one.is_null() {
        field(value, then).clone()
    } else {
        one.clone()
    }
}

/// The videos YouTube finds for `query`, at most `limit`, live streams left out.
pub async fn search(app: &App, query: &str, limit: u64) -> Result<Vec<Value>, String> {
    let data = run_json(
        app,
        &["--flat-playlist", "--dump-single-json"],
        &format!("ytsearch{limit}:{query}"),
    )
    .await?;
    Ok(field(&data, "entries")
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter(|entry| {
                    entry.get("id").is_some_and(Value::is_string)
                        && !matches!(
                            entry.get("live_status").and_then(Value::as_str),
                            Some("is_live" | "is_upcoming")
                        )
                })
                .map(|entry| {
                    let id = entry.get("id").and_then(Value::as_str).unwrap_or_default();
                    json!({
                        "id": id,
                        "url": format!("https://www.youtube.com/watch?v={id}"),
                        "title": field(entry, "title"),
                        "channel": or_value(entry, "channel", "uploader"),
                        "duration": field(entry, "duration"),
                        "views": field(entry, "view_count"),
                        "thumbnail": format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"),
                    })
                })
                .collect()
        })
        .unwrap_or_default())
}

/// A json3 caption track's lines, each at its second.
fn caption_lines(track: &Value) -> Vec<Value> {
    field(track, "events")
        .as_array()
        .map(|events| {
            events
                .iter()
                .filter_map(|event| {
                    let said: String = field(event, "segs")
                        .as_array()?
                        .iter()
                        .filter_map(|seg| seg.get("utf8").and_then(Value::as_str))
                        .collect();
                    let said = said.trim();
                    let at = event.get("tStartMs").and_then(Value::as_f64).unwrap_or(0.0) / 1000.0;
                    (!said.is_empty()).then(|| json!({ "at": at, "text": said }))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A video's details, English captions and top comments, read once into `dir` (source.json) and from there after;
/// whether it was read now.
pub async fn source(app: &App, id: &str, dir: &Path) -> Result<(Value, bool), String> {
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|error| error.to_string())?;
    let cached = dir.join("source.json");
    if let Some(kept) = tokio::fs::read(&cached)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    {
        // None kept: read again. A copy from before comments were read is read once more.
        let lines = field(&kept, "lines")
            .as_array()
            .is_some_and(|lines| !lines.is_empty());
        if lines && kept.get("comments").is_some_and(Value::is_array) {
            return Ok((kept, false));
        }
    }
    let template = dir.join("captions.%(ext)s").to_string_lossy().into_owned();
    // --no-simulate: --dump-single-json alone simulates, and writes no captions.
    let info = run_json(
        app,
        &[
            "--skip-download",
            "--no-simulate",
            "--write-subs",
            "--write-auto-subs",
            "--sub-langs",
            "en,en-orig",
            "--sub-format",
            "json3",
            "--write-comments",
            "--extractor-args",
            "youtube:comment_sort=top;max_comments=20,20,0,0",
            "--dump-single-json",
            "-o",
            &template,
        ],
        &format!("https://www.youtube.com/watch?v={id}"),
    )
    .await?;
    let mut track = Value::Null;
    if let Ok(mut entries) = tokio::fs::read_dir(dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            if entry.file_name().to_string_lossy().ends_with(".json3") {
                track = tokio::fs::read(entry.path())
                    .await
                    .ok()
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                    .unwrap_or(Value::Null);
                break;
            }
        }
    }
    let comments: Vec<Value> = field(&info, "comments")
        .as_array()
        .map(|all| {
            all.iter()
                .take(20)
                .map(|one| {
                    json!({
                        "author": field(one, "author"),
                        "text": field(one, "text"),
                        "likes": field(one, "like_count"),
                        "at": field(one, "timestamp"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let out = json!({
        "url": format!("https://www.youtube.com/watch?v={id}"),
        "title": field(&info, "title"),
        "channel": or_value(&info, "channel", "uploader"),
        "date": field(&info, "upload_date"),
        "duration": field(&info, "duration"),
        "description": field(&info, "description"),
        "lines": caption_lines(&track),
        "comments": comments,
    });
    let body = serde_json::to_vec(&out).map_err(|error| error.to_string())?;
    let (path, write) = (cached.clone(), body);
    blocking(move || crate::files::write_atomic(&path, &write).map_err(|error| error.to_string()))
        .await?;
    Ok((out, true))
}

// ---------------------------------------------------------------------------
// Horror's rule: never a competitor's footage

/// Whether a channel (or an upload's title) is one that makes videos about such stories (horror's guide: "Never use
/// footage from competitor channels … If you're unsure whether a channel is a competitor, don't use it").
pub fn competitor(channel: &str, title: &str) -> bool {
    let name = channel.to_lowercase();
    let matches =
        |pattern: &str, text: &str| regex::Regex::new(pattern).is_ok_and(|re| re.is_match(text));
    if matches(
        r"abyssal detective|threadbare|\bsirius\b|\bnbody\b|nightmare movies|\bstyks\b",
        &name,
    ) {
        return true;
    }
    if matches(
        r"iceberg|lost media|analog horror|internet myster|disturbing|creepy|unsolved|scary|horror|myster(y|ies)\b|explained\b",
        &name,
    ) {
        return true;
    }
    matches(
        r"\biceberg\b|lost media|analog horror|most disturbing|internet myster",
        &title.to_lowercase(),
    )
}

fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// The channel and title of a YouTube video, as research saw it (search_broll or read_broll_source).
fn known_channel(saved: &Fields, id: &str) -> Option<(String, String)> {
    if let Some(source) = saved.get(&format!("source:{id}")) {
        return Some((
            plain(field(source, "channel")),
            plain(field(source, "title")),
        ));
    }
    saved.values().find_map(|value| {
        field(value, "videos")
            .as_array()?
            .iter()
            .find(|video| video.get("id").and_then(Value::as_str) == Some(id))
            .map(|video| (plain(field(video, "channel")), plain(field(video, "title"))))
    })
}

// ---------------------------------------------------------------------------
// The tools

pub async fn search_broll(call: ToolCall) -> Answer {
    let queries: Vec<String> = match call.arg("queries").and_then(Value::as_array) {
        Some(list)
            if list.len() <= 8
                && list
                    .iter()
                    .all(|one| one.as_str().is_some_and(|query| !query.trim().is_empty())) =>
        {
            list.iter().filter_map(Value::as_str).map(str::to_owned).collect()
        }
        _ => {
            return Err(
                "queries must contain 0–8 specific visual searches (empty lists saved sources and observations)".into(),
            )
        }
    };
    let (app, project) = (&call.app, call.project.as_str());
    live(app, project)?;
    if queries.is_empty() {
        let inventory = Value::Object(kept(app, project));
        // Decorative artwork, never evidence; one at a time, so a file that fails never shifts the others' ids.
        let mut ids = Vec::new();
        let mut errors = Vec::new();
        for (name, bytes, ext) in BRAND {
            let path = app
                .store
                .home()
                .join("graphics")
                .join("commentary")
                .join(format!(
                    "{name}-{}.{ext}",
                    hex(bytes).get(..12).unwrap_or_default()
                ));
            let written = path.clone();
            let made = blocking(move || {
                if !written.is_file() {
                    if let Some(dir) = written.parent() {
                        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
                    }
                    crate::files::write_atomic(&written, bytes)
                        .map_err(|error| error.to_string())?;
                }
                Ok(())
            })
            .await;
            let got = match made {
                Ok(()) => import_one(app, project, path, None).await,
                Err(error) => Err(error),
            };
            match got {
                Ok(id) => ids.push(Value::String(id)),
                Err(error) => {
                    ids.push(Value::Null);
                    errors.push(Value::String(error));
                }
            }
        }
        let id = |at: usize| ids.get(at).cloned().unwrap_or(Value::Null);
        return Ok(text(stable_stringify(&json!({
            "inventory": inventory,
            "brand_background": id(0),
            "brand_avatar": id(1),
            "brand_subscribe": id(2),
            "brand_light_leak": id(3),
            "brand_background_motion": id(4),
            "errors": errors,
        }))));
    }
    let limit = call
        .number("per_query")
        .filter(|limit| *limit >= 1.0)
        .map_or(5, |limit| limit.min(8.0) as u64);
    let no_competitors = has_addon(app, project, "no-competitor-footage");
    let mut results = Vec::new();
    // Two searches at a time, not one round trip for each beat.
    for pair in queries.chunks(2) {
        let found = futures_util::future::join_all(pair.iter().map(|query| async move {
            match search(app, query, limit).await {
                Ok(videos) => {
                    let _ = keep_off(
                        app,
                        project,
                        format!("query:{query}"),
                        json!({ "at": crate::files::now_ms(), "videos": videos }),
                    )
                    .await;
                    if no_competitors {
                        let (theirs, ours): (Vec<Value>, Vec<Value>) = videos.into_iter().partition(|video| {
                            competitor(&plain(field(video, "channel")), &plain(field(video, "title")))
                        });
                        if !theirs.is_empty() {
                            let left_out: Vec<String> = theirs
                                .iter()
                                .map(|video| format!(
                                    "{}: {} (a channel covering such stories; find the original upload, the person, the news or an archive)",
                                    plain(field(video, "channel")),
                                    plain(field(video, "title"))
                                ))
                                .collect();
                            return json!({ "query": query, "videos": ours, "left_out": left_out });
                        }
                        return json!({ "query": query, "videos": ours });
                    }
                    json!({ "query": query, "videos": videos })
                }
                Err(error) => json!({ "query": query, "error": error }),
            }
        }))
        .await;
        results.extend(found);
    }
    Ok(text(stable_stringify(&json!({
        "results": results,
        "next": "Titles are leads, not visual verification. Read likely sources, import chosen ranges, then inspect their frames before placing. Prefer primary uploads and distinct scenes matching the narration.",
    }))))
}

pub async fn read_broll_source(call: ToolCall) -> Answer {
    let Some(id) = call
        .string("url")
        .and_then(crate::writer::sources::video_id)
    else {
        return Err("url must be a YouTube video".into());
    };
    let (app, project) = (&call.app, call.project.as_str());
    let dir = research_dir(app, project).join("youtube").join(&id);
    let (mut read, fresh) = source(app, &id, &dir).await?;
    if let Some(fields) = read.as_object_mut() {
        fields.remove("description");
    }
    if fresh {
        keep_off(
            app,
            project,
            format!("source:{id}"),
            json!({
                "url": field(&read, "url"),
                "title": field(&read, "title"),
                "channel": field(&read, "channel"),
                "date": field(&read, "date"),
            }),
        )
        .await?;
    }
    let from = call.number("start").unwrap_or(0.0);
    let until = call.number("end").unwrap_or(f64::INFINITY);
    let words: Vec<String> = call
        .string("phrase")
        .map(|phrase| {
            phrase
                .to_lowercase()
                .split_whitespace()
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let lines: Vec<Value> = field(&read, "lines")
        .as_array()
        .map(|lines| {
            lines
                .iter()
                .filter(|line| {
                    let at = line.get("at").and_then(Value::as_f64).unwrap_or(0.0);
                    let said = line
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_lowercase();
                    at >= from
                        && at <= until
                        && (words.is_empty() || words.iter().any(|word| said.contains(word)))
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let omitted = lines.len().saturating_sub(140);
    if let Some(fields) = read.as_object_mut() {
        fields.insert(
            "lines".to_owned(),
            Value::Array(lines.into_iter().take(140).collect()),
        );
        fields.insert("omitted".to_owned(), json!(omitted));
        fields.insert(
            "note".to_owned(),
            json!("Automatic captions guide the search; they do not prove what is visible. Narrow by phrase/start/end, then inspect an imported range."),
        );
    }
    Ok(text(stable_stringify(&read)))
}

/// One B-roll range asked for.
#[derive(Clone, Debug, PartialEq)]
pub struct Range {
    pub url: String,
    pub start: f64,
    /// Seconds; infinite for a post's whole video.
    pub end: f64,
    pub purpose: String,
}

/// A post on another site (an Instagram reel, an X or TikTok video, a Reddit clip, a Drive file): the story's own
/// content, which horror's guide puts first. Any https link that isn't YouTube.
pub fn is_post(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|parsed| parsed.scheme() == "https")
        && crate::writer::sources::video_id(url).is_none()
}

/// A range as asked, checked: a post's whole video unless a range is given; a YouTube range at most 240 s.
pub fn range_of(value: &Value) -> Result<Range, String> {
    let url = value.get("url").and_then(Value::as_str).unwrap_or_default();
    let purpose = value
        .get("purpose")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let start = value.get("start").and_then(Value::as_f64);
    let end = value.get("end").and_then(Value::as_f64);
    if is_post(url) {
        let start = start
            .filter(|start| start.is_finite() && *start >= 0.0)
            .unwrap_or(0.0);
        let end = end
            .filter(|end| end.is_finite() && *end > start)
            .unwrap_or(f64::INFINITY);
        if purpose.is_empty() {
            return Err("each B-roll range needs its narration purpose".to_owned());
        }
        return Ok(Range {
            url: url.to_owned(),
            start,
            end,
            purpose: purpose.to_owned(),
        });
    }
    match (start, end) {
        (Some(start), Some(end))
            if crate::writer::sources::video_id(url).is_some()
                && start.is_finite()
                && start >= 0.0
                && end.is_finite()
                && end > start
                && end - start <= 240.0
                && !purpose.is_empty() =>
        {
            Ok(Range {
                url: url.to_owned(),
                start,
                end,
                purpose: purpose.to_owned(),
            })
        }
        _ => Err("each B-roll range needs a YouTube url, start/end in source seconds (at most 240 s), and its narration purpose".to_owned()),
    }
}

/// The excerpt holding a range's start that reaches furthest, else `None` (one a little short of the asked end still
/// serves).
pub fn excerpt_for(cut: &[crate::script_import::Excerpt], start: f64) -> Option<usize> {
    let mut best: Option<usize> = None;
    for (at, one) in cut.iter().enumerate() {
        let holds = one.from <= start + 0.05 && one.to > start + 0.5;
        if holds
            && best
                .and_then(|best| cut.get(best))
                .is_none_or(|best| one.to > best.to)
        {
            best = Some(at);
        }
    }
    best
}

fn number(value: f64) -> Value {
    serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
}

fn range_json(pick: &Range) -> Fields {
    let mut out = Fields::new();
    out.insert("url".to_owned(), json!(pick.url));
    out.insert("start".to_owned(), number(pick.start));
    out.insert("end".to_owned(), number(pick.end));
    out.insert("purpose".to_owned(), json!(pick.purpose));
    out
}

/// A post's video (or a Drive file, a picture or a video) brought in whole, then the range asked of it.
async fn import_post(app: &Arc<App>, project: &str, pick: &Range) -> Value {
    let got = async {
        let link = crate::links::link_of(&pick.url)?;
        let fetched = crate::links::fetch(app, &link, None).await?;
        let media = import_one(app, project, fetched.path, fetched.origin).await?;
        let item = media_of(app, project, &media).ok_or_else(|| "the post's video didn't import".to_owned())?;
        let found = if item.kind == edit_core::MediaKind::Image {
            // A picture (a Drive screenshot): no range, placed as a card or a photo.
            json!({ "url": pick.url, "purpose": pick.purpose, "media": media, "kind": "image", "width": item.width, "height": item.height, "verified": false })
        } else {
            let seconds = item.duration;
            let end = pick.end.min(if seconds > 0.0 { seconds } else { pick.end });
            let mut found = range_json(pick);
            found.insert("end".to_owned(), number(end));
            found.insert("media".to_owned(), json!(media));
            found.insert("source_in".to_owned(), number(pick.start));
            found.insert("source_offset".to_owned(), json!(0));
            found.insert("duration".to_owned(), number((end - pick.start).max(0.0)));
            found.insert("verified".to_owned(), json!(false));
            Value::Object(found)
        };
        keep_off(app, project, format!("post:{}:{}", pick.url, pick.start), found.clone()).await?;
        Ok::<Value, String>(found)
    }
    .await;
    got.unwrap_or_else(|error| json!({ "url": pick.url, "error": error }))
}

/// A YouTube video's ranges: the video downloaded whole once, each range cut and imported with its origin.
async fn import_video(app: &Arc<App>, project: &str, id: &str, picks: &[Range]) -> Vec<Value> {
    let url = format!("https://www.youtube.com/watch?v={id}");
    let got = async {
        let link = crate::links::Link::YouTube {
            id: id.to_owned(),
            url: url.clone(),
        };
        let fetched = crate::links::fetch(app, &link, None).await?;
        let ranges: Vec<(f64, f64)> = picks.iter().map(|pick| (pick.start, pick.end)).collect();
        let cut = crate::script_import::excerpts(&fetched.path, &ranges).await?;
        let mut ids = Vec::new();
        for excerpt in &cut {
            let origin = crate::script_import::excerpt_origin(&format!("youtube:{id}"), excerpt, &fetched.path);
            ids.push(import_one(app, project, excerpt.path.clone(), Some(origin)).await?);
        }
        let mut out = Vec::new();
        for pick in picks {
            let index = excerpt_for(&cut, pick.start);
            let (Some(excerpt), Some(media)) = (index.and_then(|at| cut.get(at)), index.and_then(|at| ids.get(at)))
            else {
                return Err(format!(
                    "nothing of {}–{} s came down (the video may be shorter): read_broll_source for its length",
                    pick.start, pick.end
                ));
            };
            let end = pick.end.min(excerpt.to);
            let from = pick.start.max(excerpt.from);
            let mut found = range_json(pick);
            found.insert("end".to_owned(), number(end));
            found.insert("media".to_owned(), json!(media));
            found.insert("source_in".to_owned(), number(from - excerpt.from));
            found.insert("source_offset".to_owned(), number(excerpt.from));
            found.insert("duration".to_owned(), number(end - from));
            found.insert("verified".to_owned(), json!(false));
            if end < pick.end - 0.05 {
                found.insert("short".to_owned(), json!(format!("it ends at {end:.2} s, not {} s", pick.end)));
            }
            let found = Value::Object(found);
            keep_off(app, project, format!("range:{id}:{}:{}", pick.start, pick.end), found.clone()).await?;
            out.push(found);
        }
        Ok::<Vec<Value>, String>(out)
    }
    .await;
    got.unwrap_or_else(|error| vec![json!({ "url": url, "error": error })])
}

pub async fn import_broll(call: ToolCall) -> Answer {
    let ranges = match call.arg("ranges").and_then(Value::as_array) {
        Some(list) if !list.is_empty() && list.len() <= 12 => list,
        _ => return Err("ranges must contain 1–12 source ranges".into()),
    };
    // The whole batch checked before anything downloads.
    let ranges: Vec<Range> = ranges.iter().map(range_of).collect::<Result<_, _>>()?;
    let (app, project) = (&call.app, call.project.as_str());
    live(app, project)?;
    let (posts, videos): (Vec<Range>, Vec<Range>) =
        ranges.into_iter().partition(|range| is_post(&range.url));
    let mut sources: Vec<String> = Vec::new();
    for range in &videos {
        if let Some(id) = crate::writer::sources::video_id(&range.url) {
            if !sources.contains(&id) {
                sources.push(id);
            }
        }
    }
    if has_addon(app, project, "no-competitor-footage") {
        let saved = kept(app, project);
        for id in &sources {
            if let Some((channel, title)) = known_channel(&saved, id) {
                if competitor(&channel, &title) {
                    return Err(format!("{channel} makes videos about such stories: never their footage (the guide). Find the original upload, the person involved, the news station or an archive; nothing imported").into());
                }
            }
        }
    }
    // In flight for `wait {for: ["import"]}`: YouTube takes one to four minutes a video.
    let coming = coming::begin(
        app,
        Kind::Import,
        project,
        &format!("broll:{}", crate::files::now_ms()),
    );
    let mut results = Vec::new();
    for three in posts.chunks(3) {
        coming.say(format!(
            "a B-roll import downloading {} post{}",
            three.len(),
            if three.len() == 1 { "" } else { "s" }
        ));
        results.extend(
            futures_util::future::join_all(
                three.iter().map(|pick| import_post(app, project, pick)),
            )
            .await,
        );
    }
    for two in sources.chunks(2) {
        coming.say(format!(
            "a B-roll import downloading {} YouTube video{}",
            two.len(),
            if two.len() == 1 { "" } else { "s" }
        ));
        let done = futures_util::future::join_all(two.iter().map(|id| {
            let picks: Vec<Range> = videos
                .iter()
                .filter(|range| {
                    crate::writer::sources::video_id(&range.url).as_deref() == Some(id.as_str())
                })
                .cloned()
                .collect();
            async move { import_video(app, project, id, &picks).await }
        }))
        .await;
        results.extend(done.into_iter().flatten());
    }
    drop(coming);
    Ok(text(stable_stringify(&json!({
        "results": results,
        "next": "Inspect each selected scene with look_at_media, then place its returned media/source_in. Source audio stays off under narration. Save actual frame observations with record_broll_observations.",
    }))))
}

pub async fn record_broll_observations(call: ToolCall) -> Answer {
    let Some(observations) = call.arg("observations").and_then(Value::as_array).cloned() else {
        return Err("observations must be a list".into());
    };
    let (app, project) = (Arc::clone(&call.app), call.project.clone());
    let found = live(&app, &project)?;
    for one in &observations {
        let media = one.get("media").and_then(Value::as_str);
        let ok = media.is_some_and(|media| found.project.media(media).is_some())
            && one
                .get("seen")
                .and_then(Value::as_str)
                .is_some_and(|seen| !seen.trim().is_empty())
            && one.get("purpose").is_some_and(Value::is_string);
        if !ok {
            return Err("each observation needs a project media id, what its inspected frames show, and the narration purpose".into());
        }
    }
    blocking(move || {
        for one in observations {
            let media = one
                .get("media")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let mut kept = one.as_object().cloned().unwrap_or_default();
            kept.insert("at".to_owned(), json!(crate::files::now_ms()));
            keep(
                &app,
                &project,
                &format!("observation:{media}"),
                Value::Object(kept),
            )?;
        }
        Ok(())
    })
    .await?;
    Ok(text("Saved frame observations and their narration purposes. These are the editor's observations, not an automatic claim of verification."))
}

pub async fn capture_evidence(call: ToolCall) -> Answer {
    let Some(url) = call.string("url").map(str::to_owned) else {
        return Err("url is required".into());
    };
    let (app, project) = (&call.app, call.project.as_str());
    // Edit's maps are edit-map's 3D city, not a map site's picture.
    crate::links::map_allowed(app, project, &url, call.arg("asked"))?;
    let dir = research_dir(app, project).join("captures");
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|error| error.to_string())?;
    let path = dir.join(format!("source-{}.png", crate::files::now_ms()));
    let asked = crate::browser::evidence::Asked {
        phrase: call.string("phrase").unwrap_or_default().to_owned(),
        selector: call.string("selector").unwrap_or_default().to_owned(),
        full_page: call.flag("full_page") == Some(true),
        page: call.int("page").and_then(|page| u32::try_from(page).ok()),
        // Horror shows a page whole and close, never a line of it: a phrase comes with the page round it.
        around: has_addon(app, project, "horror-look"),
    };
    let result =
        crate::browser::evidence::capture(&app.effects.browsers, &url, &path, &asked).await?;
    let media = import_one(app, project, path, None).await?;
    let mut kept = serde_json::to_value(&result).unwrap_or_default();
    if let Some(fields) = kept.as_object_mut() {
        fields.insert("asked".to_owned(), json!(url));
        fields.insert("media".to_owned(), json!(media));
        fields.insert("captured".to_owned(), json!(crate::files::now_ms()));
    }
    keep_off(app, project, format!("capture:{media}"), kept).await?;
    let lines = result.lines.clone().unwrap_or_default();
    let mut out = json!({
        "media": media,
        "url": result.url,
        "title": result.title,
        "width": result.width,
        "height": result.height,
        "note": format!(
            "Real page capture, not reconstructed content. Inspect it before use: a site may show a consent/login page or irrelevant UI. Add a commentary_card, then highlight_evidence on its returned photo clip{}.",
            if lines.is_empty() { "" } else { " with rects: phrase_rects (the phrase's lines, exact), and the card's focus on them" }
        ),
    });
    if let (Some(first), Some(fields)) = (lines.first(), out.as_object_mut()) {
        fields.insert("phrase_rects".to_owned(), json!(lines));
        fields.insert(
            "focus".to_owned(),
            json!([
                (first.x + first.width / 2.0).round() as i64,
                (first.y + first.height / 2.0).round() as i64
            ]),
        );
    }
    Ok(text(stable_stringify(&out)))
}

/// A count as YouTube writes it: 181K, 1.8M.
pub fn compact_count(n: f64) -> String {
    let (unit, suffix) = if n >= 1e9 {
        (1e9, "B")
    } else if n >= 1e6 {
        (1e6, "M")
    } else if n >= 1e3 {
        (1e3, "K")
    } else {
        (1.0, "")
    };
    let value = n / unit;
    let shown = if value >= 10.0 || suffix.is_empty() {
        value.floor()
    } else {
        (value * 10.0).floor() / 10.0
    };
    format!("{shown}{suffix}")
}

/// Fetches `url` into `path`; whether it came (20 s at most).
async fn fetch_to(app: &App, url: &str, path: &Path) -> bool {
    let Ok(answer) = app
        .relay
        .http()
        .get(url)
        .timeout(Duration::from_secs(20))
        .send()
        .await
    else {
        return false;
    };
    if !answer.status().is_success() {
        return false;
    }
    let Ok(bytes) = answer.bytes().await else {
        return false;
    };
    if let Some(dir) = path.parent() {
        let _ = tokio::fs::create_dir_all(dir).await;
    }
    tokio::fs::write(path, &bytes).await.is_ok()
}

fn avatar_of(info: &Value) -> Option<String> {
    field(info, "thumbnails")
        .as_array()?
        .iter()
        .find(|thumb| thumb.get("id").and_then(Value::as_str) == Some("avatar_uncropped"))?
        .get("url")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// A channel's header details for commentary_channel: its name, handle, subscribers, description and avatar.
async fn channel_reference(app: &Arc<App>, project: &str, url: &str) -> Result<Value, String> {
    let info = run_json(
        app,
        &[
            "--flat-playlist",
            "--playlist-items",
            "0",
            "--dump-single-json",
        ],
        url,
    )
    .await?;
    let handle = field(&info, "uploader_id")
        .as_str()
        .and_then(|id| id.strip_prefix('@'))
        .map(str::to_owned);
    let channel_id = [field(&info, "channel_id"), field(&info, "id")]
        .into_iter()
        .find_map(Value::as_str)
        .unwrap_or("x")
        .to_owned();
    let dir = research_dir(app, project)
        .join("youtube")
        .join(format!("channel-{channel_id}"));
    let mut avatar = Value::Null;
    if let Some(picture) = avatar_of(&info) {
        let path = dir.join("avatar.jpg");
        if fetch_to(app, &picture, &path).await {
            avatar = import_one(app, project, path, None)
                .await
                .map_or(Value::Null, Value::String);
        }
    }
    let name = or_value(&info, "channel", "title");
    let found = json!({
        "url": url,
        "name": name,
        "handle": handle,
        "subscribers": field(&info, "channel_follower_count").as_f64().map(|count| compact_count(count).to_lowercase()),
        "verified": field(&info, "channel_is_verified").as_bool() == Some(true),
        "description": field(&info, "description").as_str().map(|text| text.split('\n').next().unwrap_or_default().to_owned()),
        "avatar": avatar,
    });
    keep_off(app, project, format!("reference:{url}"), found.clone()).await?;
    let mut out = found;
    if let Some(fields) = out.as_object_mut() {
        fields.insert(
            "note".to_owned(),
            json!("For commentary_channel: name, handle, subscribers, description, avatar, the brand kit's subscribe button, and caption (the editorial line under it)."),
        );
    }
    Ok(out)
}

pub async fn youtube_reference(call: ToolCall) -> Answer {
    let (app, project) = (&call.app, call.project.as_str());
    let url = call.string("url").unwrap_or_default();
    if regex::Regex::new(r"youtube\.com/(@|channel/|c/)").is_ok_and(|re| re.is_match(url)) {
        return Ok(text(stable_stringify(
            &channel_reference(app, project, url).await?,
        )));
    }
    let Some(id) = crate::writer::sources::video_id(url) else {
        return Err("url must be a YouTube video or channel".into());
    };
    let dir = research_dir(app, project).join("youtube").join(&id);
    let info = run_json(
        app,
        &["--skip-download", "--dump-single-json"],
        &format!("https://www.youtube.com/watch?v={id}"),
    )
    .await?;
    let thumb = dir.join("thumbnail.jpg");
    let got = fetch_to(
        app,
        &format!("https://i.ytimg.com/vi/{id}/maxresdefault.jpg"),
        &thumb,
    )
    .await
        || fetch_to(
            app,
            &format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"),
            &thumb,
        )
        .await;
    let mut avatar: Option<PathBuf> = None;
    if let Some(channel) = field(&info, "channel_id").as_str() {
        // No avatar: the card shows the channel's name alone.
        if let Ok(about) = run_json(
            app,
            &[
                "--flat-playlist",
                "--playlist-items",
                "0",
                "--dump-single-json",
            ],
            &format!("https://www.youtube.com/channel/{channel}"),
        )
        .await
        {
            if let Some(picture) = avatar_of(&about) {
                let path = dir.join("avatar.jpg");
                if fetch_to(app, &picture, &path).await {
                    avatar = Some(path);
                }
            }
        }
    }
    let thumbnail = if got {
        import_one(app, project, thumb, None).await.ok()
    } else {
        None
    };
    let avatar = match avatar {
        Some(path) => import_one(app, project, path, None).await.ok(),
        None => None,
    };
    let views = field(&info, "view_count")
        .as_f64()
        .map(|count| format!("{} views", compact_count(count)));
    let uploaded = field(&info, "upload_date")
        .as_str()
        .filter(|date| date.len() == 8 && date.is_ascii())
        .map(|date| {
            format!(
                "{}-{}-{}",
                date.get(..4).unwrap_or_default(),
                date.get(4..6).unwrap_or_default(),
                date.get(6..8).unwrap_or_default()
            )
        });
    let found = json!({
        "url": format!("https://www.youtube.com/watch?v={id}"),
        "title": field(&info, "title"),
        "channel": or_value(&info, "channel", "uploader"),
        "verified": field(&info, "channel_is_verified").as_bool() == Some(true),
        "views": views,
        "uploaded": uploaded,
        "duration": field(&info, "duration_string"),
        "thumbnail": thumbnail,
        "avatar": avatar,
    });
    keep_off(app, project, format!("reference:{id}"), found.clone()).await?;
    let mut out = found;
    if let Some(fields) = out.as_object_mut() {
        fields.insert(
            "note".to_owned(),
            json!("For commentary_youtube: media is the thumbnail or, better, an imported frame of the moment you're talking about (a video excerpt and its source_in); meta is what the card says under the title, e.g. \"1.8M views • 6 days ago\" as it stood at that point in the story (uploaded is the date), never invented numbers."),
        );
    }
    Ok(text(stable_stringify(&out)))
}

/// Plain text of an oEmbed post's paragraph.
pub fn post_text(html: &str) -> String {
    let paragraph = regex::Regex::new(r"(?s)<p[^>]*>(.*?)</p>")
        .ok()
        .and_then(|re| re.captures(html))
        .and_then(|found| found.get(1))
        .map_or("", |found| found.as_str());
    let replace = |text: &str, pattern: &str, with: &str| {
        regex::Regex::new(pattern).map_or_else(
            |_| text.to_owned(),
            |re| re.replace_all(text, with).into_owned(),
        )
    };
    let text = replace(paragraph, r"<br\s*/?>", "\n");
    let text = replace(&text, r"<a[^>]*>(pic\.twitter\.com[^<]*)</a>", "");
    let text = replace(&text, r"<[^>]+>", "");
    text.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&mdash;", "—")
        .trim()
        .to_owned()
}

pub async fn tweet_reference(call: ToolCall) -> Answer {
    let url = call.string("url").unwrap_or_default().to_owned();
    if !regex::Regex::new(r"^https://(x|twitter)\.com/[^/]+/status/\d+")
        .is_ok_and(|re| re.is_match(&url))
    {
        return Err("url must be a post on x.com or twitter.com".into());
    }
    let (app, project) = (&call.app, call.project.as_str());
    let encoded: String = form::encoded(&url);
    let answer = app
        .relay
        .http()
        .get(format!(
            "https://publish.twitter.com/oembed?omit_script=1&url={encoded}"
        ))
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|error| format!("X didn't answer: {}", crate::service::words(&error)))?;
    if !answer.status().is_success() {
        return Err(format!(
            "X wouldn't show that post ({}): it may be deleted or private; read its details off a screenshot instead",
            answer.status().as_u16()
        )
        .into());
    }
    let post: Value = answer
        .text()
        .await
        .ok()
        .and_then(|body| serde_json::from_str(&body).ok())
        .unwrap_or(Value::Null);
    let html = field(&post, "html").as_str().unwrap_or_default();
    let handle = field(&post, "author_url")
        .as_str()
        .and_then(|author| author.split('/').next_back())
        .map(str::to_owned);
    let date = regex::Regex::new(r"<a [^>]*>([A-Z][a-z]+ \d{1,2}, \d{4})</a>\s*</blockquote>")
        .ok()
        .and_then(|re| re.captures(html))
        .and_then(|found| found.get(1))
        .map(|found| found.as_str().to_owned());
    let mut avatar = Value::Null;
    if let Some(handle) = &handle {
        // The post shows without its avatar when there's none.
        let path = research_dir(app, project)
            .join("posts")
            .join(format!("avatar-{handle}.jpg"));
        if fetch_to(
            app,
            &format!("https://unavatar.io/x/{handle}?fallback=false"),
            &path,
        )
        .await
        {
            avatar = import_one(app, project, path, None)
                .await
                .map_or(Value::Null, Value::String);
        }
    }
    let words = post_text(html);
    keep_off(
        app,
        project,
        format!("tweet:{url}"),
        json!({ "url": url, "avatar": avatar, "text": words }),
    )
    .await?;
    Ok(text(stable_stringify(&json!({
        "url": url,
        "name": field(&post, "author_name"),
        "handle": handle,
        "date": date,
        "text": words,
        "avatar": avatar,
    }))))
}

/// A query value percent-encoded as a form encodes it.
mod form {
    pub fn encoded(text: &str) -> String {
        let mut out = String::new();
        for byte in text.bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'*' => {
                    out.push(char::from(byte))
                }
                b' ' => out.push('+'),
                other => out.push_str(&format!("%{other:02X}")),
            }
        }
        out
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::script_import::Excerpt;

    #[test]
    fn counts_are_written_as_youtube_writes_them() {
        assert_eq!(compact_count(181_234.0), "181K");
        assert_eq!(compact_count(1_834_000.0), "1.8M");
        assert_eq!(compact_count(1_000_000.0), "1M");
        assert_eq!(compact_count(950.0), "950");
        assert_eq!(compact_count(2_100_000_000.0), "2.1B");
    }

    #[test]
    fn competitors_are_known_by_name_and_kind() {
        assert!(competitor("Nightmare Movies", ""));
        assert!(competitor("The Unsolved Files", ""));
        assert!(competitor("Local News 4", "The most disturbing videos"));
        assert!(!competitor("KTLA 5", "Police chase ends on freeway"));
    }

    #[test]
    fn ranges_are_checked_before_anything_downloads() {
        let youtube = range_of(
            &json!({"url": "https://youtu.be/dQw4w9WgXcQ", "start": 10, "end": 20, "purpose": "the arrest"}),
        );
        assert_eq!(youtube.map(|range| range.end).ok(), Some(20.0));
        assert!(range_of(
            &json!({"url": "https://youtu.be/dQw4w9WgXcQ", "start": 0, "end": 300, "purpose": "x"})
        )
        .is_err());
        assert!(
            range_of(&json!({"url": "https://youtu.be/dQw4w9WgXcQ", "start": 0, "end": 10}))
                .is_err()
        );
        let post =
            range_of(&json!({"url": "https://www.instagram.com/reel/abc/", "purpose": "the clip"}));
        assert_eq!(post.as_ref().map(|range| range.start).ok(), Some(0.0));
        assert!(post.is_ok_and(|range| range.end.is_infinite()));
        assert!(!is_post("http://example.com/a"));
        assert!(!is_post("https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
    }

    #[test]
    fn a_range_is_read_from_the_excerpt_reaching_furthest() {
        let cut = |from: f64, to: f64| Excerpt {
            path: PathBuf::from("x"),
            from,
            to,
        };
        let excerpts = vec![cut(0.0, 30.0), cut(5.0, 60.0), cut(100.0, 120.0)];
        assert_eq!(excerpt_for(&excerpts, 10.0), Some(1));
        assert_eq!(excerpt_for(&excerpts, 110.0), Some(2));
        assert_eq!(excerpt_for(&excerpts, 80.0), None);
    }

    #[test]
    fn a_posts_words_are_read_plainly() {
        let html = r#"<blockquote class="twitter-tweet"><p lang="en" dir="ltr">Breaking: it&#39;s here &amp; now<br>more <a href="https://t.co/x">pic.twitter.com/abc</a></p>&mdash; Someone (@someone) <a href="https://twitter.com/someone/status/1">March 3, 2024</a></blockquote>"#;
        assert_eq!(post_text(html), "Breaking: it's here & now\nmore");
        assert_eq!(
            form::encoded("https://x.com/a b"),
            "https%3A%2F%2Fx.com%2Fa+b"
        );
    }

    #[test]
    fn caption_lines_keep_their_seconds() {
        let track = json!({"events": [{"tStartMs": 1500, "segs": [{"utf8": "hello "}, {"utf8": "there"}]}, {"tStartMs": 3000, "segs": [{"utf8": "\n"}]}]});
        assert_eq!(
            caption_lines(&track),
            vec![json!({"at": 1.5, "text": "hello there"})]
        );
    }
}
