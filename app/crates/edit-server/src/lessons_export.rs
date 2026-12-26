//! Everything the team has taught Edit, in one zip to hand to a coding agent outside it (Sphe, Dec 25: "the
//! skills/codebase get exported to a zip you can just give to a claude or codex and have all the lessons and
//! everything needed to continue on an outside agent"):
//!
//!   POST /api/lessons/export {channels?: [key]} → {path, name, bytes, channels, lessons, effects, asked, missing, code}
//!
//! Saved into this computer's Downloads (a teacher's only; every channel when none is named). `edit lessons export`
//! and Channels' "Export lessons" ask for it. Unzipped, the folder is ready for Claude Code or Codex to be opened in:
//!
//!   AGENTS.md, CLAUDE.md                  what this is, where things are, how to work with Edit or without it
//!   .agents/skills/<channel>-<lane>/      a skill a lane: SKILL.md (its short lessons whole, and what else to read),
//!                                         parts/<name>.md, reasons.md (whose words each came from), asked-for.md
//!                                         (asks on single videos, drafted and never kept); .claude/skills/ the same
//!   library/<effects|sounds>/<owner>/…    the channels' effects and sounds as their versions in use, library/fonts/
//!   codebase/                             Edit's own code, of the build that made this (GitHub's copy of its tag)
//!
//! Lessons put away or replaced by the channel's own are left out, as the in-app agent never sees them. The code comes
//! from the public repository, so nothing of this machine (its secrets, its projects) can be in it. Anything that
//! can't be fetched just now fails the export: half the lessons would read as all of them. An effect whose files the
//! cloud has lost is left out and named (`missing`), where it's listed too. Its waits end by themselves: the
//! cloud's downloads by their own limits, GitHub's by `CODE_WAIT`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use futures_util::{stream, StreamExt, TryStreamExt};
use serde_json::{json, Value};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::agent_library as library;
use crate::config::current_build;
use crate::http::error::{bad, failed, ApiError, ApiResult};
use crate::routes::blocking;
use crate::script::styles;
use crate::teaching_read::{self, day};
use crate::App;

/// A lesson up to this long is in SKILL.md itself; a longer one is a file it says to read first.
const INLINE_MOST: usize = 1_200;
/// Drafts and effects read from the cloud at once.
const AT_ONCE: usize = 8;
/// The most GitHub's copy of the code may take.
const CODE_WAIT: Duration = Duration::from_secs(600);
const CODE: &str = "https://codeload.github.com/spheceo/edit/zip";

/// Each lane: its name, what an agent does in it, and where the codebase keeps how the in-app agent works there.
const LANES: [(&str, &str, &str); 4] = [
    ("ideas", "finding and writing video ideas", "ideas/run.rs"),
    ("thumbnails", "making thumbnails", "thumbnails/run.rs"),
    ("script", "writing and revising scripts", "script/plan.rs"),
    ("edit", "editing videos", "agent/video.txt"),
];
const SERVER: &str = "codebase/app/crates/edit-server/src";

pub fn routes() -> Router<Arc<App>> {
    Router::new().route("/api/lessons/export", post(export_route))
}

async fn export_route(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let given = teaching_read::loose(request).await;
    let keys = match given.get("channels") {
        None | Some(Value::Null) => None,
        Some(Value::Array(keys)) if !keys.is_empty() && keys.iter().all(Value::is_string) => Some(
            keys.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>(),
        ),
        Some(_) => return Err(bad("channels is a list of channel keys")),
    };
    crate::channels::need_cloud(&app)?;
    if !crate::channels::teacher(&app) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Exporting the lessons is a teacher's: an admin can make you one at accounts.spheceo.com.",
        ));
    }
    Ok(Json(export(&app, keys).await?).into_response())
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// A name as a folder's: lower-case letters and digits joined by hyphens.
fn slug(name: &str) -> String {
    let mut out = String::new();
    for char in name.to_lowercase().chars() {
        if char.is_ascii_alphanumeric() {
            out.push(char);
        } else if char != '\'' && char != '’' && !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let cut: String = out.chars().take(40).collect();
    let cut = cut.trim_end_matches('-');
    if cut.is_empty() { "channel" } else { cut }.to_owned()
}

/// A file that couldn't be written here, as a route says it.
fn broken(error: std::io::Error) -> ApiError {
    failed(format!("the export couldn't be written: {error}"))
}

/// Lessons and effects the in-app agent has: not put away, nor the group's where the channel has its own.
fn in_use(taught: &Value, field: &str) -> Vec<Value> {
    taught
        .get(field)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|one| {
            one.get("archived") != Some(&Value::Bool(true))
                && one.get("shadowed") != Some(&Value::Bool(true))
        })
        .cloned()
        .collect()
}

/// Something asked for on one video and drafted as a lesson, never kept.
struct Asked {
    lane: String,
    name: String,
    text: String,
    said: String,
    video: String,
    at: u64,
}

struct Channel {
    slug: String,
    title: String,
    /// The channel as its page has it.
    page: Value,
    group: Option<Value>,
    lessons: Vec<Value>,
    effects: Vec<Value>,
    addons: Vec<String>,
    asked: Vec<Asked>,
}

/// Where an effect's or a sound's files are in the zip. A group's are kept once, under its first channel's name.
fn library_path(effect: &Value, owner: &str) -> String {
    let kind = if text(effect, "kind") == "sound" {
        "sounds"
    } else {
        "effects"
    };
    format!("library/{kind}/{owner}/{}", text(effect, "name"))
}

fn quoted(words: &str) -> String {
    words
        .trim()
        .lines()
        .map(|line| format!("> {line}").trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

/// One lane's skill: its files by their path in the skill's folder. None when the lane is taught nothing.
fn skill(
    channel: &Channel,
    lane: &str,
    does: &str,
    homes: &HashMap<String, String>,
) -> Option<BTreeMap<String, String>> {
    let of_lane = |all: &[Value]| -> Vec<Value> {
        all.iter()
            .filter(|one| text(one, "lane") == lane)
            .cloned()
            .collect()
    };
    let (lessons, effects) = (of_lane(&channel.lessons), of_lane(&channel.effects));
    let asked: Vec<&Asked> = channel
        .asked
        .iter()
        .filter(|one| one.lane == lane)
        .collect();
    let words = |one: Option<&Value>| {
        one.and_then(|one| one.pointer(&format!("/lanes/{lane}")))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    let (own, shared) = (words(Some(&channel.page)), words(channel.group.as_ref()));
    if lessons.is_empty()
        && effects.is_empty()
        && asked.is_empty()
        && own.is_empty()
        && shared.is_empty()
    {
        return None;
    }
    let title = &channel.title;
    let alone = |one: &Value| {
        if channel.group.is_some() && text(one, "scope") == "channel" {
            " (this channel's own: it wins over the group's)"
        } else {
            ""
        }
    };
    let mut files = BTreeMap::new();
    let (mut always, mut first, mut when) = (Vec::new(), Vec::new(), Vec::new());
    for one in &lessons {
        let (name, body, note) = (
            text(one, "name"),
            text(one, "text").trim(),
            text(one, "note"),
        );
        if name == styles::DEFAULT {
            always.push(format!(
                "- Written in the style `{body}` unless the person names another.{}",
                alone(one)
            ));
        } else if note.is_empty() && body.chars().count() <= INLINE_MOST {
            always.push(format!("- **{name}**{}: {body}", alone(one)));
        } else {
            files.insert(format!("parts/{name}.md"), format!("{body}\n"));
            let row = format!("- [{name}](parts/{name}.md){}", alone(one));
            if note.is_empty() {
                first.push(row);
            } else {
                when.push(format!("{row}: {note}"));
            }
        }
    }
    let mut out = vec![format!(
        "---\nname: {}-{lane}\ndescription: {}\n---\n\n# {title}: {does}\n\nHow the team wants {title}'s videos done, taught to Edit's own agent by the people who review them. Follow it as written; what the person asks for now wins over it.",
        channel.slug,
        json!(format!("The team's lessons for {does} for the YouTube channel {title}. Read it before any such work for {title}."))
    )];
    let mut facts: Vec<String> = Vec::new();
    if !shared.is_empty() {
        facts.push(format!("- The style, as the team puts it: {shared}"));
    }
    if !own.is_empty() {
        facts.push(format!("- For this channel alone: {own}"));
    }
    if let Some(voice) = channel
        .page
        .pointer("/narration/name")
        .and_then(Value::as_str)
    {
        facts.push(format!("- Narrated by the voice {voice}."));
    }
    if lane == "edit" && !channel.addons.is_empty() {
        facts.push(format!(
            "- Edit's add-ons on for it: {} (what each does: `{SERVER}/addons.rs`).",
            channel.addons.join(", ")
        ));
    }
    if !facts.is_empty() {
        out.push(format!("## The channel\n\n{}", facts.join("\n")));
    }
    if !always.is_empty() {
        out.push(format!("## Always\n\n{}", always.join("\n")));
    }
    if !first.is_empty() {
        out.push(format!(
            "## Read these whole before you start\n\n{}",
            first.join("\n")
        ));
    }
    if !when.is_empty() {
        out.push(format!(
            "## Read one when it fits the part you're on\n\n{}",
            when.join("\n")
        ));
    }
    if !effects.is_empty() {
        let rows: Vec<String> = effects
            .iter()
            .map(|one| {
                let place = homes.get(text(one, "key")).map_or_else(
                    || "not here (its files are gone from Edit's cloud)".to_owned(),
                    |place| format!("`{place}/`"),
                );
                let about = [text(one, "note"), text(one, "brief")]
                    .into_iter()
                    .filter(|words| !words.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                format!(
                    "- **{}** ({}), {place}: {about}",
                    text(one, "name"),
                    text(one, "kind")
                )
            })
            .collect();
        out.push(format!(
            "## Effects and sounds\n\nThe team's own, to use before making anything new. Paths are from the top of the export.\n\n{}",
            rows.join("\n")
        ));
    }
    if !asked.is_empty() {
        out.push("## Asked for before\n\n[asked-for.md](asked-for.md) holds what the team asked for on single videos and nobody has made a rule. The same ask on several videos is what they'll ask for on the next one: read it before you start, and do those.".to_owned());
        let rows: Vec<String> = asked
            .iter()
            .map(|one| {
                format!(
                    "## {} ({}, {})\n\n{}\n\n{}",
                    one.name,
                    one.video,
                    day(one.at),
                    one.text.trim(),
                    quoted(&one.said)
                )
            })
            .collect();
        files.insert(
            "asked-for.md".to_owned(),
            format!(
                "# Asked for on one video, newest first\n\nEach is what Edit's agent wrote down from the team's words (quoted under it) on that video. None is a rule of the channel: where one clashes with a lesson in SKILL.md, the lesson wins unless the ask is newer and repeated.\n\n{}\n",
                rows.join("\n\n")
            ),
        );
    }
    let reasons: Vec<String> = lessons
        .iter()
        .filter(|one| !text(one, "reason").trim().is_empty())
        .map(|one| {
            let who = text(one, "changed_by");
            let at = one.get("changed_ms").and_then(Value::as_f64).unwrap_or(0.0);
            format!(
                "## {} ({}{})\n\n{}",
                text(one, "name"),
                if who.is_empty() {
                    String::new()
                } else {
                    format!("{who}, ")
                },
                day(at.max(0.0) as u64),
                quoted(text(one, "reason"))
            )
        })
        .collect();
    if !reasons.is_empty() {
        out.push("Whose words each lesson came from is in [reasons.md](reasons.md), for when one is unclear or two seem to clash.".to_owned());
        files.insert(
            "reasons.md".to_owned(),
            format!(
                "# Where each lesson came from\n\n{}\n",
                reasons.join("\n\n")
            ),
        );
    }
    files.insert("SKILL.md".to_owned(), format!("{}\n", out.join("\n\n")));
    Some(files)
}

/// The folder's own instructions: what an agent opened in it reads first.
fn agents_md(skills: &[(String, String)], code: &str, made: &str) -> String {
    let rows: Vec<String> = skills
        .iter()
        .map(|(name, does)| format!("- `{name}`: {does}"))
        .collect();
    let lanes: Vec<String> = LANES
        .iter()
        .map(|(lane, does, file)| format!("- {lane}, {does}: `{SERVER}/{file}`"))
        .collect();
    format!(
        "# The team's lessons, and Edit

This folder was exported from Edit, the app a YouTube team makes its videos in (ideas, thumbnails, scripts, edits). It holds what the team has taught Edit's agent, the effects and sounds it uses, and Edit's own code, so you can carry on that work outside the app. It was exported {made}. It's a copy: changes here don't go back into Edit, and lessons Edit was taught since aren't here. The lessons, pictures and names in it are the team's own: never publish this folder.

## Start here

1. Find which channel the work is for and which kind of work it is. Ask when it isn't said.
2. Read that skill whole, with every file it says to read first. They're in `.agents/skills/` (the same in `.claude/skills/`):

{skills}

3. Work to it. A lesson is the team's word on how it's done, usually kept because an agent got it wrong: check your result against each one before you show it.

## Working with Edit (best, when it's on this computer)

Edit runs a local server that takes agents from outside. With Edit open (or `edit serve`), connect once:

    claude mcp add --transport http edit http://127.0.0.1:7700/mcp
    codex mcp add edit --url http://127.0.0.1:7700/mcp

Then start with `get_project_brief` and end with `finish_edit`. Its lessons are read live there, so where they differ from this folder, Edit's are newer. `edit --help` lists what the `edit` command does from a shell.

## Working without Edit

Lessons name Edit's tools. Without them, do the same thing by hand:

- `read_skill X` is `parts/X.md` of the skill you're in.
- `use_from_library X` is the folder of that name under `library/`. An effect is a web page, `scene.html`: 1920x1080 unless it says otherwise, `window.duration` seconds long, drawn at any second with `await window.ready; await window.seek(t)`. Serve its folder, step `seek` through each frame in a headless browser, take a transparent screenshot of each and put them together with ffmpeg. Its settings are the `SETTINGS` at its top, or `values.json`. The typefaces it names are in `library/fonts/` or `codebase/app/crates/edit-render/fonts/`. Pages that load `edit-map/map.js` need Edit.
- `remember` keeps a lesson. Write what you're taught into the skill's SKILL.md and tell the person, so they can teach Edit the same.
- What every other tool does is in `{SERVER}/mcp/tools.json`.

The team's music and sound effect folders are on its Google Drive, not here: ask for what a lesson names.

## Edit's code

`codebase/` is Edit's source (`{code}`). `codebase/AGENTS.md` says how to run and change it. How the in-app agent is told to do each kind of work, whatever the channel:

{lanes}
- every agent that edits through Edit's tools: `{SERVER}/mcp/instructions.txt`
",
        skills = rows.join("\n"),
        lanes = lanes.join("\n"),
    )
}

/// What's drafted on these channels' videos and never kept, by channel key, newest first.
async fn asked_for(
    app: &Arc<App>,
    channels: &HashSet<String>,
) -> ApiResult<HashMap<String, Vec<Asked>>> {
    let listed = crate::cloud_projects::list(app).await;
    if let Some(error) = listed.get("error").and_then(Value::as_str) {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            format!("the projects couldn't be listed: {error}"),
        ));
    }
    let there: HashSet<String> = app
        .cloud
        .list("edit/drafts/")
        .await
        .map_err(|error| failed(error.message()))?
        .into_iter()
        .map(|one| one.key)
        .collect();
    let videos: Vec<(String, String, String)> = listed
        .get("projects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let id = text(row, "id").to_owned();
            let channel = row.pointer("/summary/channel").and_then(Value::as_str)?;
            let drafted = there.contains(&format!("edit/drafts/{id}.json"))
                || crate::teaching::draft_path(app.store.home(), &id).is_file();
            (channels.contains(channel) && drafted)
                .then(|| (id, channel.to_owned(), text(row, "name").to_owned()))
        })
        .collect();
    let read: Vec<(String, Vec<Asked>)> = stream::iter(videos)
        .map(|(id, channel, video)| async move {
            let draft = teaching_read::try_read_draft(app, &id).await?;
            let asked = draft
                .lessons
                .into_iter()
                .map(|one| Asked {
                    lane: one.lane,
                    name: one.name,
                    text: one.text,
                    said: one.said,
                    video: video.clone(),
                    at: one.at,
                })
                .collect();
            Ok::<_, ApiError>((channel, asked))
        })
        .buffer_unordered(AT_ONCE)
        .try_collect()
        .await?;
    let mut out: HashMap<String, Vec<Asked>> = HashMap::new();
    for (channel, asked) in read {
        out.entry(channel).or_default().extend(asked);
    }
    for all in out.values_mut() {
        all.sort_by_key(|one| std::cmp::Reverse(one.at));
    }
    Ok(out)
}

/// Edit's code as GitHub has it: this build's tag, or `main` for a build that has none. Which it was.
async fn fetch_code(base: &str, build: &str, to: &Path) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .user_agent("edit")
        .connect_timeout(Duration::from_secs(15))
        .timeout(CODE_WAIT)
        .build()
        .map_err(|error| error.to_string())?;
    let mut refs = vec!["refs/heads/main".to_owned()];
    // `v0.0.0` is a build from source (and an old tag).
    if build != "v0.0.0" {
        refs.insert(0, format!("refs/tags/{build}"));
    }
    let words = |error: &reqwest::Error| {
        format!(
            "Edit's code couldn't be downloaded from GitHub: {}",
            crate::service::words(error)
        )
    };
    for one in &refs {
        let answer = client
            .get(format!("{base}/{one}"))
            .send()
            .await
            .map_err(|error| words(&error))?;
        if answer.status() == reqwest::StatusCode::NOT_FOUND {
            continue;
        }
        let answer = answer.error_for_status().map_err(|error| words(&error))?;
        let mut file = tokio::fs::File::create(to)
            .await
            .map_err(|error| error.to_string())?;
        let mut body = answer.bytes_stream();
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|error| words(&error))?;
            tokio::io::AsyncWriteExt::write_all(&mut file, &chunk)
                .await
                .map_err(|error| error.to_string())?;
        }
        tokio::io::AsyncWriteExt::flush(&mut file)
            .await
            .map_err(|error| error.to_string())?;
        return Ok(one.rsplit('/').next().unwrap_or(one).to_owned());
    }
    Err("Edit's code isn't on GitHub where it's expected".to_owned())
}

/// The zip: `texts` by path, the files under `library` as `library/…`, and `code`'s as `codebase/…`, all inside
/// `folder`.
fn write_zip(
    to: &Path,
    folder: &str,
    texts: &BTreeMap<String, String>,
    library: &Path,
    code: &Path,
) -> Result<(), String> {
    let said = |error: zip::result::ZipError| error.to_string();
    let io = |error: std::io::Error| error.to_string();
    let mut zip = ZipWriter::new(BufWriter::new(File::create(to).map_err(io)?));
    let packed = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(0o644);
    for (path, words) in texts {
        zip.start_file(format!("{folder}/{path}"), packed)
            .map_err(said)?;
        zip.write_all(words.as_bytes()).map_err(io)?;
    }
    for path in library::walk(library) {
        let ext = path.rsplit('.').next().unwrap_or_default().to_lowercase();
        // Already as small as they get.
        let kept = [
            "mp4", "webm", "mov", "mp3", "m4a", "png", "jpg", "jpeg", "webp", "avif", "woff2",
        ]
        .contains(&ext.as_str());
        let options = if kept {
            packed.compression_method(CompressionMethod::Stored)
        } else {
            packed
        };
        zip.start_file(format!("{folder}/library/{path}"), options)
            .map_err(said)?;
        std::io::copy(&mut File::open(library.join(&path)).map_err(io)?, &mut zip).map_err(io)?;
    }
    let mut source = ZipArchive::new(File::open(code).map_err(io)?).map_err(said)?;
    for index in 0..source.len() {
        let file = source.by_index_raw(index).map_err(said)?;
        // GitHub puts everything in one folder named for the commit.
        let name = file.name().map_err(said)?.into_owned();
        let Some((_, path)) = name.split_once('/') else {
            continue;
        };
        if path.is_empty() || file.is_dir() {
            continue;
        }
        if file.is_symlink() {
            let mut target = String::new();
            drop(file);
            let mut link = source.by_index(index).map_err(said)?;
            std::io::Read::read_to_string(&mut link, &mut target).map_err(io)?;
            zip.add_symlink(
                format!("{folder}/codebase/{path}"),
                target,
                SimpleFileOptions::default(),
            )
            .map_err(said)?;
            continue;
        }
        zip.raw_copy_file_rename(file, format!("{folder}/codebase/{path}"))
            .map_err(said)?;
    }
    zip.finish().map_err(said)?.flush().map_err(io)
}

/// Whether an item's version in use names a file the cloud no longer has: nothing asking again would bring.
async fn gone(app: &Arc<App>, key: &str) -> bool {
    let Ok(Some(found)) = library::version(app, key, None).await else {
        return false;
    };
    for file in found.version.files.unwrap_or_default() {
        if matches!(
            app.cloud.has(&library::file_key(&file.sha256)).await,
            Ok(false)
        ) {
            return true;
        }
    }
    false
}

/// Makes the zip and says where it is.
async fn export(app: &Arc<App>, keys: Option<Vec<String>>) -> ApiResult<Value> {
    let every = keys.is_none();
    let keys = match keys {
        Some(keys) => keys,
        None => crate::channels::list(app, false)
            .await?
            .iter()
            .map(|one| crate::channels::key_of(one).to_owned())
            .collect(),
    };
    let mut channels: Vec<Channel> = Vec::new();
    // Each effect's place in the zip by its library key, so a group's is there once.
    let mut homes: HashMap<String, String> = HashMap::new();
    for key in &keys {
        let taught = teaching_read::taught_to(app, key).await?;
        let page = crate::channels::read(app, key).await?;
        let key = text(&page, "key").to_owned();
        if channels.iter().any(|one| text(&one.page, "key") == key) {
            continue;
        }
        let title = crate::channels::title_of(&page).to_owned();
        let mut name = slug(&title);
        while channels.iter().any(|one| one.slug == name) {
            name.push_str("-2");
        }
        let (lessons, effects) = (in_use(&taught, "lessons"), in_use(&taught, "effects"));
        for one in &effects {
            homes
                .entry(text(one, "key").to_owned())
                .or_insert_with(|| library_path(one, &name));
        }
        let addons = crate::addons::names_on(&key);
        channels.push(Channel {
            slug: name,
            title,
            group: app.channels.group_of(&key),
            page,
            lessons,
            effects,
            addons: ["edit", "script"]
                .iter()
                .filter_map(|lane| addons.get(*lane).and_then(Value::as_array))
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            asked: Vec::new(),
        });
    }
    if channels.is_empty() {
        return Err(bad("there are no channels to export"));
    }
    let wanted = channels
        .iter()
        .map(|one| text(&one.page, "key").to_owned())
        .collect();
    let mut asked = asked_for(app, &wanted).await?;
    for one in &mut channels {
        one.asked = asked.remove(text(&one.page, "key")).unwrap_or_default();
    }

    let cache = app.store.cache_dir();
    std::fs::create_dir_all(&cache).map_err(broken)?;
    let work = tempfile::Builder::new()
        .prefix("lessons-export-")
        .tempdir_in(&cache)
        .map_err(broken)?;
    let (pieces, code) = (work.path().join("pieces"), work.path().join("code.zip"));
    std::fs::create_dir_all(pieces.join("library")).map_err(broken)?;
    let mut wanted: Vec<(String, String)> = homes.clone().into_iter().collect();
    for font in library::list(app, "font", false).await.map_err(failed)? {
        wanted.push((font.key, format!("library/fonts/{}", font.name)));
    }
    let fetched = stream::iter(wanted)
        .map(|(key, place)| {
            let to: PathBuf = pieces.join(&place);
            async move {
                match library::fetch_into(app, &key, None, &to).await {
                    Ok(Some(_)) => Ok(None),
                    Ok(None) => Ok(Some((key, place))),
                    Err(_) if gone(app, &key).await => Ok(Some((key, place))),
                    Err(error) => Err(format!("{place} couldn't be downloaded: {error}")),
                }
            }
        })
        .buffer_unordered(AT_ONCE)
        .try_collect::<Vec<Option<(String, String)>>>();
    let (fetched, coded) = tokio::join!(fetched, fetch_code(CODE, current_build(), &code));
    let mut missing: Vec<String> = Vec::new();
    for (key, place) in fetched.map_err(failed)?.into_iter().flatten() {
        homes.remove(&key);
        missing.push(place.trim_start_matches("library/").to_owned());
    }
    missing.sort();
    let code_of = coded.map_err(|error| ApiError::new(StatusCode::BAD_GATEWAY, error))?;

    let now = day(crate::files::now_ms());
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    let mut listed: Vec<(String, String)> = Vec::new();
    for channel in &channels {
        for (lane, does, _) in LANES {
            let Some(files) = skill(channel, lane, does, &homes) else {
                continue;
            };
            let name = format!("{}-{lane}", channel.slug);
            for (path, words) in files {
                for home in [".agents", ".claude"] {
                    texts.insert(format!("{home}/skills/{name}/{path}"), words.clone());
                }
            }
            listed.push((name, format!("{does} for {}", channel.title)));
        }
    }
    texts.insert("AGENTS.md".to_owned(), agents_md(&listed, &code_of, &now));
    texts.insert("CLAUDE.md".to_owned(), "@AGENTS.md\n".to_owned());

    let who = match channels.as_slice() {
        [one] => one.title.clone(),
        _ if every => "Every channel".to_owned(),
        [first, rest @ ..] => format!("{} and {} more", first.title, rest.len()),
        [] => String::new(),
    };
    let name = format!("{who} lessons {}", now.get(..10).unwrap_or(&now));
    let made = work.path().join("export.zip");
    let (folder, to, shelf) = (slug(&name), made.clone(), pieces.join("library"));
    blocking(move || write_zip(&to, &folder, &texts, &shelf, &code))
        .await?
        .map_err(failed)?;
    let saved =
        blocking(move || crate::local_files::keep_in_downloads(&format!("{name}.zip"), &made))
            .await?
            .map_err(broken)?;
    let bytes = std::fs::metadata(&saved).map_or(0, |file| file.len());
    Ok(json!({
        "path": saved.to_string_lossy(),
        "name": saved.file_name().map(|name| name.to_string_lossy().into_owned()),
        "bytes": bytes,
        "channels": channels.iter().map(|one| one.title.clone()).collect::<Vec<_>>(),
        "lessons": channels.iter().flat_map(|one| &one.lessons).map(|one| text(one, "key")).collect::<HashSet<_>>().len(),
        "effects": homes.len(),
        "asked": channels.iter().map(|one| one.asked.len()).sum::<usize>(),
        "missing": missing,
        "code": code_of,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel() -> Channel {
        Channel {
            slug: slug("Sam's Bodycam"),
            title: "Sam's Bodycam".to_owned(),
            page: json!({ "key": "ch-1", "title": "Sam's Bodycam", "lanes": { "edit": "Calm and factual." }, "narration": { "kind": "voice", "id": "v", "name": "Brittany" } }),
            group: Some(json!({ "key": "gr-1", "lanes": {} })),
            lessons: in_use(
                &json!({ "lessons": [
                    { "lane": "edit", "name": "zooms", "scope": "group", "note": null, "text": "Zoom slowly.", "reason": "Always zoom slowly\nplease", "changed_by": "Jo", "changed_ms": 1_766_000_000_000_u64 },
                    { "lane": "edit", "name": "maps", "scope": "channel", "note": "before any map", "text": "Dates go on the map." },
                    { "lane": "edit", "name": "guide", "scope": "group", "note": null, "text": "long ".repeat(600) },
                    { "lane": "edit", "name": "old", "scope": "group", "text": "Never this.", "archived": true },
                    { "lane": "edit", "name": "theirs", "scope": "group", "text": "Nor this.", "shadowed": true },
                    { "lane": "script", "name": "style-default", "scope": "group", "text": "style-dr" },
                ] }),
                "lessons",
            ),
            effects: vec![
                json!({ "lane": "edit", "kind": "effect", "name": "board", "key": "template:board", "note": "Photos on paper.", "brief": "Set PHOTOS." }),
            ],
            addons: vec!["Held B-roll".to_owned()],
            asked: vec![Asked {
                lane: "edit".to_owned(),
                name: "riser".to_owned(),
                text: "A riser before each cut-in.".to_owned(),
                said: "add risers".to_owned(),
                video: "Case 9".to_owned(),
                at: 1_766_000_000_000,
            }],
        }
    }

    #[test]
    fn a_lane_is_a_skill_an_agent_can_follow() {
        let homes = HashMap::from([(
            "template:board".to_owned(),
            "library/effects/sams-bodycam/board".to_owned(),
        )]);
        let files = skill(&channel(), "edit", "editing videos", &homes).unwrap();
        let main = &files["SKILL.md"];
        assert!(
            main.starts_with("---\nname: sams-bodycam-edit\ndescription: \"The team's lessons"),
            "{main}"
        );
        for words in [
            "- **zooms**: Zoom slowly.",
            "- [guide](parts/guide.md)\n",
            "- [maps](parts/maps.md) (this channel's own: it wins over the group's): before any map",
            "- **board** (effect), `library/effects/sams-bodycam/board/`: Photos on paper. Set PHOTOS.",
            "For this channel alone: Calm and factual.",
            "the voice Brittany",
            "Held B-roll",
        ] {
            assert!(main.contains(words), "{words} isn't in {main}");
        }
        assert!(!main.contains("Never this") && !main.contains("Nor this"));
        assert_eq!(files["parts/maps.md"], "Dates go on the map.\n");
        assert!(files["reasons.md"].contains("> Always zoom slowly\n> please"));
        assert!(files["asked-for.md"].contains("## riser (Case 9, 2025-12-17"));
        let script = skill(&channel(), "script", "writing scripts", &homes).unwrap();
        assert!(script["SKILL.md"].contains("in the style `style-dr` unless"));
        assert!(skill(&channel(), "ideas", "finding ideas", &homes).is_none());
        let without = skill(&channel(), "edit", "editing videos", &HashMap::new()).unwrap();
        assert!(without["SKILL.md"].contains("- **board** (effect), not here"));
    }

    #[test]
    fn names_are_folders() {
        assert_eq!(slug("Sam's Bodycam"), "sams-bodycam");
        assert_eq!(slug("  GTA 6 — Channel! "), "gta-6-channel");
        assert_eq!(slug("日本"), "channel");
        assert!(slug(&"word ".repeat(30)).len() + "-thumbnails".len() <= 64);
    }

    /// The instructions send an agent to these files of the codebase: they have to be there.
    #[test]
    fn what_the_instructions_name_is_in_the_code() {
        let words = agents_md(
            &[("a-edit".to_owned(), "editing videos for A".to_owned())],
            "nightly-1",
            "2026-01-01 10:00",
        );
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let mut seen = 0;
        for piece in words
            .split('`')
            .filter(|piece| piece.starts_with("codebase/") && *piece != "codebase/")
        {
            let path = root.join(piece.trim_start_matches("codebase/"));
            assert!(path.exists(), "{piece}");
            seen += 1;
        }
        assert!(seen >= 7, "{seen}");
        assert!(root.join("app/crates/edit-server/src/addons.rs").exists());
        assert!(words.contains("- `a-edit`: editing videos for A"));
    }

    #[test]
    fn the_zip_opens_with_its_code_and_links() {
        let dir = tempfile::tempdir().unwrap();
        let (code, shelf, out) = (
            dir.path().join("code.zip"),
            dir.path().join("library"),
            dir.path().join("out.zip"),
        );
        let mut zip = ZipWriter::new(File::create(&code).unwrap());
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zip.add_directory("edit-abc/", options).unwrap();
        zip.start_file("edit-abc/AGENTS.md", options).unwrap();
        zip.write_all(b"# Edit\n").unwrap();
        zip.add_symlink("edit-abc/.claude/skills", "../.agents/skills", options)
            .unwrap();
        zip.finish().unwrap();
        std::fs::create_dir_all(shelf.join("effects/a/board")).unwrap();
        std::fs::write(shelf.join("effects/a/board/scene.html"), "<html>").unwrap();
        let texts = BTreeMap::from([("AGENTS.md".to_owned(), "hello".to_owned())]);
        write_zip(&out, "a-lessons", &texts, &shelf, &code).unwrap();

        let mut made = ZipArchive::new(File::open(&out).unwrap()).unwrap();
        let mut names: Vec<String> = made
            .file_names()
            .map(|name| name.unwrap().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "a-lessons/AGENTS.md",
                "a-lessons/codebase/.claude/skills",
                "a-lessons/codebase/AGENTS.md",
                "a-lessons/library/effects/a/board/scene.html",
            ]
        );
        assert!(made
            .by_name("a-lessons/codebase/.claude/skills")
            .unwrap()
            .is_symlink());
        let mut words = String::new();
        std::io::Read::read_to_string(
            &mut made.by_name("a-lessons/codebase/AGENTS.md").unwrap(),
            &mut words,
        )
        .unwrap();
        assert_eq!(words, "# Edit\n");
    }
}
