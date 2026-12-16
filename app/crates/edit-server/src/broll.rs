//! B-roll research and evidence (commentary_sources.ts, youtube_research.ts): YouTube searched and read without
//! downloading its footage, chosen ranges brought in, and real page captures. Every source the agent brings in is kept
//! in `<home>/research/<project>/broll.json` with the beat and the source's clock, so later edits reuse them.
//!
//! - `search_broll`: up to eight searches, two at a time; with none, what's been gathered so far.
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
//! - `capture_evidence`: real page pixels (browser/evidence.rs: an article's paragraph, a post, a channel, a court
//!   paper's page; walls taken off, a login or parked domain refused), imported as a picture with the phrase's lines
//!   for highlight_evidence.
//!
//! The Bun server's commentary and horror parts (the brand kit, `youtube_reference`, `tweet_reference`, the
//! competitor rule) went with those styles and aren't here.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Map, Value};

use crate::coming::{self, Kind};
use crate::mcp::registry::{text, Answer, ToolCall};
use crate::mcp::stable_stringify;
use crate::mcp::tools::common::{blocking, live};
use crate::App;

type Fields = Map<String, Value>;

fn research_dir(app: &App, project: &str) -> PathBuf {
    app.store.home().join("research").join(project)
}

fn broll_file(app: &App, project: &str) -> PathBuf {
    research_dir(app, project).join("broll.json")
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
        return Ok(text(stable_stringify(&json!({
            "inventory": Value::Object(kept(app, project)),
        }))));
    }
    let limit = call
        .number("per_query")
        .filter(|limit| *limit >= 1.0)
        .map_or(5, |limit| limit.min(8.0) as u64);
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
        .and_then(crate::script::sources::video_id)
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
        && crate::script::sources::video_id(url).is_none()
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
            if crate::script::sources::video_id(url).is_some()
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
        if let Some(id) = crate::script::sources::video_id(&range.url) {
            if !sources.contains(&id) {
                sources.push(id);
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
                    crate::script::sources::video_id(&range.url).as_deref() == Some(id.as_str())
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
        around: false,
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
            "Real page capture, not reconstructed content. Inspect it before use: a site may show a consent/login page or irrelevant UI. Place it, then highlight_evidence on its photo clip{}.",
            if lines.is_empty() { "" } else { " with rects: phrase_rects (the phrase's lines, exact)" }
        ),
    });
    if let Some(fields) = out.as_object_mut().filter(|_| !lines.is_empty()) {
        fields.insert("phrase_rects".to_owned(), json!(lines));
    }
    Ok(text(stable_stringify(&out)))
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::script_import::Excerpt;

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
    fn caption_lines_keep_their_seconds() {
        let track = json!({"events": [{"tStartMs": 1500, "segs": [{"utf8": "hello "}, {"utf8": "there"}]}, {"tStartMs": 3000, "segs": [{"utf8": "\n"}]}]});
        assert_eq!(
            caption_lines(&track),
            vec![json!({"at": 1.5, "text": "hello there"})]
        );
    }
}
