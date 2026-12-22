//! A script's import (script/imports.ts): made at once and answered, shown importing, then its footage brought in as
//! it goes. A YouTube video goes to Edit's originals (streamed.rs) and its 480p preview is made here from the copy; a
//! Drive file or folder of recordings, or a compilation's videos (YouTube and Drive, in the order given), come down
//! three at a time, each made into its piece of the preview (one frame size, so the pieces join without encoding
//! again), and the case's words are heard recording by recording (speech.rs: Apple's on device, else Scribe) on the
//! joined clock. The script is ready with one clip across the whole of it. What only the person can decide (no sound
//! to hear, no words heard) pauses it with a question (`resume` answers it); a recording that won't come in is left
//! out (`missing`) when the rest can go on without it.
//!
//! Each import is a row in the job table from its start to "ready" (`script:<id>`, kind `script`): `edit jobs` lists
//! it, a restart carries it on from what it kept (`resumers`), and trouble that passes waits there and is tried again
//! by itself. Each step says what it's doing in the progress list (`GET /api/script/progress`, `{id, title, stage,
//! percent, detail, startedAt, movedAt}`), a waiting one from its row.
//!
//! Three imports run at once (#200): a fourth is made and answered all the same, `{…, stage: "queued", queued: true}`,
//! its script saying so on disk and its row queued, and it starts by itself, first come first served, the moment one
//! of the three ends however it ends (ready, failed, stopped or deleted). Stopping (`stop`: the script page's and
//! Home's Stop, `POST …/stop`, `edit jobs cancel script:<id>`) takes it off the line or ends its work at once (its
//! task dropped, so its yt-dlp, FFmpeg and transfers end with it), stops Claude on it too, and marks the script
//! stopped on disk (`error: "Stopped."`, `stoppedAt`, no first build): it never finishes into a build and nothing
//! carries it on after a restart until the person retries it. Deleting stops it the same way first.
//!
//! Sources are read once however their links are written (#201, `sources::canonical`): a compilation's lines (a
//! Trello card's links with the same video or folder pasted beside it) keep the first of each, and the response says
//! which were dropped (`duplicatesDropped`).
//!
//! A script made with a first build (`firstBuild`: New project's first message, or "" to start the script workflow)
//! is built once its import is ready, the Build button's way (`start_first_build`). It's taken off the script once
//! the build has started, so it starts once, and Edit closing before then starts it after the restart. It starts
//! before the import's row is crossed off, so a restart in between finds the row and starts it (`resumers`), and only
//! on the computer that imported it: another Mac has no row for it. A stopped import has none (`mark_stopped`). What
//! holds a build holds this one too (script_agent.rs `start_build`): footage still on its way keeps it on the script
//! until it comes or is gone without (missing.rs), a channel's script taught nothing and told nothing keeps why
//! (`buildWaits`) and lets it go, and one whose lessons can't be read yet keeps it, its row waiting to try again.
//!
//! The producer’s article is kept as research before import. Each recording is checked for truncation.
//!
//! Room is checked against the recordings' sizes before anything downloads (`room`, #214: a 25 GB folder filled a
//! disk with 20 GB free). With room for all of them and their pieces, they're kept as they came. With less, each Drive
//! recording is made into its piece as it comes and let go (`piece_now`; `pieces/NN.json` says what it held), so only
//! `DOWNLOADS` of them are here at a time; it's fetched again from its link when something needs it (storage.rs). With
//! no room even for that, the import waits, saying how much it needs, and carries on by itself once there is.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use futures_util::StreamExt;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};

use super::{can, media, speech, store, streamed, style_learn};
use crate::failure::{Failure, Kind};
use crate::files::{now_ms, write_atomic};
use crate::http::error::{bad, ApiError, ApiResult};
use crate::jobs::{Resume, Resumers, State};
use crate::{diag, App};

/// Imports that run side by side, each on its own script; the rest wait their turn.
pub const MOST_AT_ONCE: usize = 3;
/// The job table's kind for a script's import.
pub const KIND: &str = "script";
/// What a stopped import says on its script.
pub const STOPPED: &str = "Stopped.";
/// Recordings (or a compilation's videos) brought in at once.
const DOWNLOADS: usize = 3;
const DRIVE_DEFAULT: &str = "Google Drive footage";
const YOUTUBE_DEFAULT: &str = "YouTube video";

struct Running {
    stop: Arc<AtomicBool>,
    work: Option<tokio::task::AbortHandle>,
}

#[derive(Default)]
struct Slots {
    running: HashMap<String, Running>,
    queue: VecDeque<String>,
}

/// The imports here: those running, those waiting for a slot, and how each is going.
#[derive(Default)]
pub struct Imports {
    slots: Mutex<Slots>,
    progress: Mutex<BTreeMap<String, Value>>,
}

fn ordinal(place: usize) -> String {
    let suffix = match (place % 10, place % 100) {
        (1, 11) | (2, 12) | (3, 13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{place}{suffix}")
}

fn queued_line(place: usize) -> String {
    format!(
        "Waiting for one of the {MOST_AT_ONCE} imports running to finish: {} in line. It starts by itself.",
        ordinal(place)
    )
}

impl Imports {
    /// Every import here as the page follows it: those running, then those waiting their turn, in line.
    pub fn list(&self) -> Vec<Value> {
        let queue: Vec<String> = self.slots.lock().queue.iter().cloned().collect();
        let progress = self.progress.lock();
        let mut out: Vec<Value> = progress
            .iter()
            .filter(|(id, _)| !queue.contains(id))
            .map(|(_, one)| one.clone())
            .collect();
        for (at, id) in queue.iter().enumerate() {
            let Some(mut one) = progress.get(id).cloned() else {
                continue;
            };
            let fields = store::object(&mut one);
            fields.insert("place".to_owned(), json!(at + 1));
            fields.insert("detail".to_owned(), json!(queued_line(at + 1)));
            out.push(one);
        }
        out
    }

    /// Its import runs here now.
    pub fn running(&self, id: &str) -> bool {
        self.slots.lock().running.contains_key(id)
    }

    /// Its import waits for a slot.
    pub fn queued(&self, id: &str) -> bool {
        self.slots.lock().queue.iter().any(|one| one == id)
    }

    /// Running or waiting its turn: the script isn't ready to change.
    pub fn importing(&self, id: &str) -> bool {
        let slots = self.slots.lock();
        slots.running.contains_key(id) || slots.queue.iter().any(|one| one == id)
    }

    /// How many run now.
    pub fn running_count(&self) -> usize {
        self.slots.lock().running.len()
    }

    /// Takes script `id`'s import off the line and ends its work, if it has any: false when there was none.
    pub fn stop(&self, id: &str) -> bool {
        let (queued, running) = {
            let mut slots = self.slots.lock();
            let before = slots.queue.len();
            slots.queue.retain(|one| one != id);
            let queued = slots.queue.len() != before;
            let running = slots.running.get(id).map(|one| {
                one.stop.store(true, Ordering::Release);
                one.work.clone()
            });
            (queued, running)
        };
        self.progress.lock().remove(id);
        if let Some(Some(work)) = &running {
            // Its task dropped: its downloads end, and its FFmpeg and yt-dlp go with their process groups.
            work.abort();
        }
        queued || running.is_some()
    }

    fn stage(&self, id: &str, stage: &str, percent: u32) {
        if let Some(one) = self.progress.lock().get_mut(id) {
            let fields = store::object(one);
            fields.insert("stage".to_owned(), json!(stage));
            fields.insert("percent".to_owned(), json!(percent.min(100)));
            fields.insert("movedAt".to_owned(), json!(now_ms()));
        }
    }

    fn follow(&self, id: &str, title: &str, queued: bool) {
        let now = now_ms();
        let mut one = json!({"id": id, "title": title, "stage": if queued { "Queued" } else { "Starting" }, "percent": if queued { 0 } else { 5 }, "detail": "", "startedAt": now, "movedAt": now});
        if queued {
            store::object(&mut one).insert("queued".to_owned(), json!(true));
        }
        self.progress.lock().insert(id.to_owned(), one);
    }
}

impl super::ScriptMode {
    /// Every import here, as the page follows it.
    pub fn progress(&self) -> Vec<Value> {
        self.imports.list()
    }

    /// Takes script `id`'s import off the line or ends it, if it has one (a delete: nothing is marked).
    pub fn imports_stop(&self, id: &str) -> bool {
        self.imports.stop(id)
    }
}

/// The key of script `id`'s row in the job table.
pub fn key_of(id: &str) -> String {
    crate::jobs::key_of(KIND, id, "")
}

/// Every import running or waiting here as the page follows it, and every one waiting in the job table to go on by
/// itself, read from its row (a restart during a wait keeps it).
pub fn progress(app: &App) -> Vec<Value> {
    let mut out = app.script.progress();
    let now = now_ms();
    for job in app.jobs.list_kind(KIND) {
        // A ready script's first build waiting for the channel's lessons isn't an import (`wait_for_lessons`).
        if job.state != State::Waiting
            || out.iter().any(|one| store::text(one, "id") == job.project)
            || job.why.as_deref() == Some(crate::script_agent::UNREAD)
        {
            continue;
        }
        let text = |field: &str| {
            job.args
                .get(field)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let when = job.retry_at.map_or_else(String::new, |at| {
            if at <= now {
                " now".to_owned()
            } else {
                format!(" at {}", clock_of(at))
            }
        });
        let mut one = json!({
            "id": job.project,
            "title": text("title"),
            "stage": text("stage"),
            "percent": job.args.get("percent").and_then(Value::as_u64).unwrap_or(0),
            "detail": format!("{}: Edit tries again by itself{when}.", job.why.clone().unwrap_or_else(|| "Waiting for the connection".to_owned()).trim_end_matches('.')),
        });
        let fields = store::object(&mut one);
        if let Some(moved) = job.args.get("moved_ms") {
            fields.insert("movedAt".to_owned(), moved.clone());
        }
        if let Some(at) = job.retry_at {
            fields.insert("retryAt".to_owned(), json!(at));
        }
        out.push(one);
    }
    out
}

/// A time of day as the line says it (local "HH:MM").
fn clock_of(ms: u64) -> String {
    let time = crate::events::clock(ms);
    time.rsplit_once(':')
        .map_or(time.clone(), |(minutes, _)| minutes.to_owned())
}

// ---------------------------------------------------------------- links

/// `youtube.checkUrl`: one https YouTube video link.
pub fn check_url(raw: &str) -> Result<(), String> {
    let url = raw.trim();
    if url.is_empty()
        || url
            .chars()
            .any(|char| char.is_control() || char.is_whitespace())
    {
        return Err("Paste one YouTube link.".to_owned());
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return Err("Use an https YouTube link.".to_owned());
    };
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.split(':').next().unwrap_or("");
    let path = path.split('?').next().unwrap_or("");
    let ok = if ["www.youtube.com", "youtube.com", "m.youtube.com"].contains(&host) {
        path.starts_with("watch") || path.starts_with("shorts/")
    } else {
        host == "youtu.be" && !path.is_empty() && !path.contains('/')
    };
    if ok {
        Ok(())
    } else {
        Err("That is not a YouTube video link.".to_owned())
    }
}

/// `drive.parse`: a Drive folder or file link's id (`(true, id)` for a folder).
pub fn drive_of(url: &str) -> Result<(bool, String), String> {
    let url = url.trim();
    if let Some(found) = super::trello::drive_link(url) {
        return Ok(found);
    }
    if let Some(file) = crate::drive_import::file_id(url) {
        return Ok((false, file));
    }
    Err("That is not a Google Drive file or folder link.".to_owned())
}

fn given_title(body: &Value) -> Option<String> {
    let given: String = body
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .chars()
        .take(180)
        .collect();
    (!given.is_empty()).then_some(given)
}

/// `youtube.secure`: plain-http YouTube links made https, as YouTube itself serves them.
pub fn secure(text: &str) -> String {
    static HTTP: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)\bhttp://((?:www\.|m\.)?youtube\.com|youtu\.be)([/?#\s]|$)").ok()
    });
    match HTTP.as_ref() {
        Some(http) => http.replace_all(text, "https://$1$2").into_owned(),
        None => text.to_owned(),
    }
}

/// A compilation's line as it's kept: a video, or a case the channel already covered.
#[derive(Clone, Debug, PartialEq)]
pub struct Lines {
    pub urls: Vec<String>,
    /// `{url, title, after, earlier?}`, as Script keeps `reuses`.
    pub reuses: Vec<Value>,
    pub dropped: Vec<super::sources::Dropped>,
}

/// The links in `text` Edit can't bring in: not one YouTube video, Drive footage, a Doc or a Trello card.
fn unsupported(text: &str) -> Vec<String> {
    super::trello::urls(text)
        .iter()
        .map(|url| super::trello::unwrap_redirect(url))
        .filter(|url| {
            !super::trello::is_doc(url)
                && super::trello::drive_link(url).is_none()
                && super::sources::video_id(url).is_none()
                && super::trello::card_id(url).is_none()
        })
        .collect()
}

/// The lines' videos and reused cases, however many, each source once (#201): what New project checks, one video or
/// twenty. A malformed source among them is refused, never dropped.
pub fn lines_in(given: &[String]) -> Result<Lines, String> {
    let text = secure(&given.join("\n"));
    if let Some(url) = unsupported(&text).first() {
        return Err(format!("Unsupported compilation source: {url}"));
    }
    Ok(parse(&text))
}

/// `text`'s videos and reused cases, a link Edit can't bring in passed over.
fn parse(text: &str) -> Lines {
    let (links, dropped) =
        super::sources::dedupe(super::trello::links_in(text), |link| link.url.as_str());
    let mut urls: Vec<String> = Vec::new();
    let mut reuses: Vec<Value> = Vec::new();
    for link in links {
        if link.reuse {
            let mut reuse = json!({"url": link.url, "title": "", "after": urls.len()});
            if let Some(earlier) = &link.earlier {
                store::object(&mut reuse).insert("earlier".to_owned(), json!(earlier));
            }
            reuses.push(reuse);
        } else {
            urls.push(link.url);
        }
    }
    Lines {
        urls,
        reuses,
        dropped,
    }
}

/// The same lines for a compilation, or (`one_case`) one Courtroom case across several videos.
pub fn lines_for(given: &[String], one_case: bool, unlinked: usize) -> Result<Lines, String> {
    let lines = lines_in(given)?;
    if one_case && !lines.reuses.is_empty() {
        return Err("A reused case belongs in a compilation, not one Courtroom case.".to_owned());
    }
    let (new, reused) = (lines.urls.len(), lines.reuses.len());
    if new == 0 || new > 20 || new + reused + unlinked < 2 {
        return Err(if one_case {
            "One case across videos takes 2 to 20 links; for one video, use YouTube."
        } else {
            "A compilation takes at least two cases, including at least one new footage source (up to 20 new and 20 reused)."
        }
        .to_owned());
    }
    if reused > 20 {
        return Err("A compilation takes at most 20 reused cases.".to_owned());
    }
    Ok(lines)
}

// ---------------------------------------------------------------- who it's for

/// `addons.courtScripts`: a footage script made on the channel now is a courtroom case.
fn court_scripts(channel: &str) -> bool {
    crate::addons::of_channel(channel, "script")
        .iter()
        .any(|one| one.name == "court-script" && one.on)
}

/// Who a new script is by and for (routes.ts `madeOf`): a test one unless a person started it, the channel it's for
/// when one's picked, and the Trello card it came from.
struct Made {
    test: bool,
    channel: Option<String>,
    trello: Option<String>,
}

async fn made_of(app: &App, body: &Value) -> ApiResult<Made> {
    let test = body.get("person") != Some(&json!(true));
    let trello = body
        .get("trello")
        .and_then(Value::as_str)
        .filter(|card| !card.is_empty())
        .map(str::to_owned);
    let channel = match body.get("channel") {
        None | Some(Value::Null) => None,
        Some(Value::String(key)) if key.is_empty() => None,
        Some(Value::String(key)) => Some(crate::channels::active_channel(app, key).await?),
        Some(_) => return Err(bad("channel is a channel's key")),
    };
    let Some(found) = channel else {
        if !test {
            return Err(bad("Choose a channel for this script."));
        }
        return Ok(Made {
            test,
            channel: None,
            trello,
        });
    };
    let key = crate::channels::key_of(&found).to_owned();
    if !crate::channels::token_carries(app, std::slice::from_ref(&key)).await {
        return Err(ApiError::new(
            axum::http::StatusCode::FORBIDDEN,
            crate::channels::NOT_GIVEN,
        ));
    }
    Ok(Made {
        test,
        channel: Some(key),
        trello,
    })
}

fn new_script(app: &App, title: &str, source_kind: &str, source_url: &str) -> Value {
    let now = now_ms();
    let mut script = json!({
        "id": crate::transcribe::uuid(),
        "title": title,
        "sourceKind": source_kind,
        "sourceUrl": source_url,
        "originalPath": "",
        "status": "processing",
        "stage": "reading",
        "progress": 5,
        "error": null,
        "durationMs": 0,
        "words": [],
        "clips": [],
        "overview": [],
        "parts": [],
        "notes": [],
        "kind": "interrogation",
        "revision": 1,
        "createdAt": now,
        "updatedAt": now,
        "proxyPath": null,
    });
    if let Some(who) = app
        .accounts
        .creator()
        .and_then(|who| serde_json::to_value(who).ok())
    {
        store::object(&mut script).insert("createdBy".to_owned(), who);
    }
    script
}

/// A first message: a note of up to 4,000 characters, or a style's references with a script pasted in, of up to
/// 100,000 (refused when over, rather than cut).
fn first_build(body: &Value) -> Result<Option<Value>, String> {
    let Some(note) = body.get("build").and_then(Value::as_str).map(str::trim) else {
        return Ok(None);
    };
    if !style_learn::may_ask(note) {
        let note: String = note.chars().take(4_000).collect();
        return Ok(Some(json!({ "note": note })));
    }
    match style_learn::too_long(note) {
        Some(said) => Err(said.to_owned()),
        None => Ok(Some(json!({ "note": note }))),
    }
}

/// Makes `script` (its first build, channel, card and kind set as routes.ts `start` sets them), saves it, and starts
/// its import, or queues it behind the three running. The script as made, `queued` when it waits its turn.
async fn start(app: &Arc<App>, mut script: Value, body: &Value, made: Made) -> ApiResult<Value> {
    let who = app.store.signed.snapshot();
    let given = &who.granted;
    {
        let fields = store::object(&mut script);
        if let Some(note) = first_build(body).map_err(bad)? {
            fields.insert("firstBuild".to_owned(), note);
        }
        if let Some(trello) = &made.trello {
            fields.insert("trello".to_owned(), json!(trello));
        }
    }
    let compilation = script.get("compilation").and_then(Value::as_bool);
    if let Some(channel) = &made.channel {
        // A channel's script has no kind, unless its add-on makes its scripts courtroom cases.
        let fields = store::object(&mut script);
        fields.insert("channel".to_owned(), json!(channel));
        if court_scripts(channel) {
            fields.insert("kind".to_owned(), json!("courtroom"));
        } else {
            fields.remove("kind");
        }
    } else if store::text(&script, "sourceKind") == "compilation" && compilation != Some(true) {
        let asked = body.get("kind").and_then(Value::as_str);
        if asked.is_some_and(|kind| kind != "courtroom") {
            return Err(bad(
                "Videos of one Courtroom case must use the Courtroom format.",
            ));
        }
        store::object(&mut script).insert("kind".to_owned(), json!("courtroom"));
        can::require_kind(&script, "courtroom", &who).map_err(bad)?;
    } else {
        let kind = match body.get("kind").and_then(Value::as_str) {
            Some(kind) => kind.to_owned(),
            None if compilation == Some(true) => can::first_compilation_kind(given.as_deref())
                .map_err(bad)?
                .to_owned(),
            None => can::first_single_kind(given.as_deref())
                .map_err(bad)?
                .to_owned(),
        };
        can::require_kind(&script, &kind, &who).map_err(bad)?;
        store::object(&mut script).insert("kind".to_owned(), json!(kind));
    }
    let id = store::text(&script, "id").to_owned();
    let data = super::data_of(app);
    let dir = store::script_dir(&data, &id)?;
    std::fs::create_dir_all(&dir).map_err(|error| bad(error.to_string()))?;
    if let Some(link) = body
        .get("article")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let article = super::research::provided(link).await.map_err(bad)?;
        write_atomic(
            &dir.join("research.json"),
            store::pretty(&article).as_bytes(),
        )
        .map_err(|e| bad(e.to_string()))?;
    }
    app.script.write(&dir, &script)?;
    if made.test {
        store::write_test(&dir, true, false)?;
    }
    diag::info(
        "script",
        &format!(
            "{}: importing from {}",
            super::cloud::named(&id, store::text(&script, "title")),
            from_words(&script)
        ),
    );
    if !admit(app, &id)? {
        let fields = store::object(&mut script);
        fields.insert("stage".to_owned(), json!("queued"));
        fields.insert("progress".to_owned(), json!(0));
        fields.insert("queued".to_owned(), json!(true));
        let place = app
            .script
            .imports
            .slots
            .lock()
            .queue
            .iter()
            .position(|one| *one == id)
            .map_or(0, |at| at + 1);
        fields.insert("place".to_owned(), json!(place));
    }
    Ok(script)
}

fn from_words(script: &Value) -> String {
    let url = store::text(script, "sourceUrl");
    match store::text(script, "sourceKind") {
        "compilation" => format!("{} videos", url.split('\n').count()),
        "file" => format!("the file {url}"),
        kind => format!("{kind} {}", url.split('\n').next().unwrap_or("")),
    }
}

/// A script from the YouTube video `body.url`: made and answered at once, imported in the background.
pub async fn from_youtube(app: &Arc<App>, body: &Value) -> ApiResult<Value> {
    let made = made_of(app, body).await?;
    let url = secure(body.get("url").and_then(Value::as_str).unwrap_or("").trim());
    check_url(&url).map_err(bad)?;
    let title = given_title(body).unwrap_or_else(|| YOUTUBE_DEFAULT.to_owned());
    let script = new_script(app, &title, "youtube", &url);
    start(app, script, body, made).await
}

/// A Drive file, or a folder of recordings joined in name order; a title given is kept in place of the folder's
/// name.
pub async fn from_drive(app: &Arc<App>, body: &Value) -> ApiResult<Value> {
    let made = made_of(app, body).await?;
    let url = body
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    drive_of(&url).map_err(bad)?;
    let title = given_title(body).unwrap_or_else(|| DRIVE_DEFAULT.to_owned());
    let script = new_script(app, &title, "drive", &url);
    start(app, script, body, made).await
}

/// Several videos joined in order: a compilation, one case each, or (`case`) one Courtroom case whose hearing runs
/// across them. Each source is kept once however its link is written; the dropped are said (#201).
pub async fn from_compilation(app: &Arc<App>, body: &Value) -> ApiResult<Value> {
    let made = made_of(app, body).await?;
    let title = body
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    if title.is_empty() || title.chars().count() > 180 {
        return Err(bad("Give it a title (up to 180 characters)."));
    }
    let given: Vec<String> = body
        .get("urls")
        .and_then(Value::as_array)
        .map(|all| {
            all.iter()
                .map(|one| one.as_str().map_or_else(|| one.to_string(), str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let one_case = body.get("case") == Some(&json!(true));
    // The cases it names without a link (one case has none of its own).
    let unlinked: Vec<String> = body
        .get("unlinked")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|_| !one_case)
        .filter_map(Value::as_str)
        .map(|one| crate::diag::gist(one, 180))
        .filter(|one| !one.is_empty())
        .take(20)
        .collect();
    let lines = lines_for(&given, one_case, unlinked.len()).map_err(bad)?;
    let mut script = new_script(app, &title, "compilation", &lines.urls.join("\n"));
    {
        let fields = store::object(&mut script);
        fields.insert("compilation".to_owned(), json!(!one_case));
        // What it's asked to cover, kept before anything downloads (ready.rs).
        fields.insert(
            "brief".to_owned(),
            super::ready::asked(&lines.urls, &unlinked),
        );
        if one_case {
            fields.insert("kind".to_owned(), json!("courtroom"));
        }
        fields.insert("reuses".to_owned(), json!(lines.reuses));
        fields.insert("labels".to_owned(), json!([]));
        if !lines.dropped.is_empty() {
            let said: Vec<String> = lines
                .dropped
                .iter()
                .map(|one| format!("{} (the same as {})", one.url, one.kept))
                .collect();
            fields.insert(
                "notes".to_owned(),
                json!([format!("Left out as already listed: {}.", said.join("; "))]),
            );
        }
    }
    let mut made_script = start(app, script, body, made).await?;
    if !lines.dropped.is_empty() {
        diag::info(
            "script",
            &format!(
                "{}: {} duplicate link{} dropped: {}",
                super::cloud::named(store::text(&made_script, "id"), &title),
                lines.dropped.len(),
                if lines.dropped.len() == 1 { "" } else { "s" },
                lines
                    .dropped
                    .iter()
                    .map(|one| one.url.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
        store::object(&mut made_script).insert(
            "duplicatesDropped".to_owned(),
            json!(lines
                .dropped
                .iter()
                .map(super::sources::Dropped::json)
                .collect::<Vec<_>>()),
        );
    }
    Ok(made_script)
}

// ---------------------------------------------------------------- the line

/// Starts script `id`'s import now when a slot is free, else puts it in line: true when it started.
pub fn admit(app: &Arc<App>, id: &str) -> ApiResult<bool> {
    let stop = Arc::new(AtomicBool::new(false));
    let now = {
        let mut slots = app.script.imports.slots.lock();
        if slots.running.contains_key(id) {
            return Err(bad("This import is already running."));
        }
        if slots.queue.iter().any(|one| one == id) {
            return Ok(false);
        }
        if slots.running.len() < MOST_AT_ONCE {
            slots.running.insert(
                id.to_owned(),
                Running {
                    stop: Arc::clone(&stop),
                    work: None,
                },
            );
            true
        } else {
            slots.queue.push_back(id.to_owned());
            false
        }
    };
    if now {
        launch(app, id, stop);
    } else {
        hold(app, id);
    }
    Ok(now)
}

/// Its script, row and line say it waits its turn.
fn hold(app: &Arc<App>, id: &str) {
    let data = super::data_of(app);
    let title = store::script_dir(&data, id)
        .ok()
        .and_then(|dir| {
            let _ = app.script.update(
                &dir,
                |script| {
                    let fields = store::object(script);
                    fields.insert("stage".to_owned(), json!("queued"));
                },
                true,
            );
            store::read(&dir).ok()
        })
        .map(|script| store::text(&script, "title").to_owned())
        .unwrap_or_default();
    app.script.imports.follow(id, &title, true);
    let key = key_of(id);
    let mut args = Map::new();
    args.insert("waiting_on".to_owned(), json!("import"));
    args.insert("title".to_owned(), json!(title));
    if app.jobs.get(&key).is_none_or(|job| !job.live()) {
        app.jobs.begin(KIND, id, args.clone(), "", Some("queued"));
    }
    app.jobs.queued(&key, "queued", args);
    diag::info(
        "script",
        &format!(
            "{}: waits its turn: {MOST_AT_ONCE} imports are running",
            super::cloud::named(id, &title)
        ),
    );
}

/// The next import in line started, while slots are free; one whose script is gone, stopped or no longer importing is
/// passed over.
fn next(app: &Arc<App>) {
    loop {
        let stop = Arc::new(AtomicBool::new(false));
        let id = {
            let mut slots = app.script.imports.slots.lock();
            if slots.running.len() >= MOST_AT_ONCE {
                return;
            }
            let Some(id) = slots.queue.pop_front() else {
                return;
            };
            slots.running.insert(
                id.clone(),
                Running {
                    stop: Arc::clone(&stop),
                    work: None,
                },
            );
            id
        };
        let data = super::data_of(app);
        let goes = store::script_dir(&data, &id)
            .ok()
            .and_then(|dir| store::read(&dir).ok())
            .is_some_and(|script| {
                store::text(&script, "status") == "processing"
                    && !store::truthy(script.get("stoppedAt"))
            });
        if goes {
            diag::info(
                "script",
                &format!(
                    "{}: its turn: the import starts",
                    super::cloud::named(&id, "")
                ),
            );
            launch(app, &id, stop);
            return;
        }
        app.script.imports.slots.lock().running.remove(&id);
        app.script.imports.progress.lock().remove(&id);
    }
}

/// Runs script `id`'s import in a slot it holds: its row begun, its work a task of its own (what `stop` drops), and
/// a watcher that lets the slot go however the work ends, then starts the next in line.
fn launch(app: &Arc<App>, id: &str, stop: Arc<AtomicBool>) {
    let data = super::data_of(app);
    let dir = store::script_dir(&data, id).ok();
    let title = dir
        .as_ref()
        .and_then(|dir| store::read(dir).ok())
        .map(|script| store::text(&script, "title").to_owned())
        .unwrap_or_default();
    app.script.imports.follow(id, &title, false);
    let mut args = Map::new();
    args.insert("waiting_on".to_owned(), json!("import"));
    args.insert("title".to_owned(), json!(title));
    app.jobs.begin(KIND, id, args, "", Some("importing"));
    let work = {
        let (app, id, stop) = (Arc::clone(app), id.to_owned(), Arc::clone(&stop));
        tokio::spawn(async move {
            let Some(dir) = dir else {
                return Err(Failure::of(Kind::Person, "Unknown script."));
            };
            pipeline(&app, &dir, &id, &stop).await
        })
    };
    if let Some(running) = app.script.imports.slots.lock().running.get_mut(id) {
        running.work = Some(work.abort_handle());
    }
    let (app, id) = (Arc::clone(app), id.to_owned());
    tokio::spawn(async move {
        let ended = work.await;
        app.script.imports.progress.lock().remove(&id);
        let freed = app
            .script
            .imports
            .slots
            .lock()
            .running
            .remove(&id)
            .is_some();
        if freed {
            next(&app);
        }
        // Stopped: `stop` has said so on the script and crossed its row off.
        if stop.load(Ordering::Acquire) {
            return;
        }
        match ended {
            Ok(Ok(Outcome::Ready)) => {
                // Footage still missing is tried again by itself while it holds the build (missing.rs); the first
                // build starts before the row is crossed off, so a restart in between finds the row, the channel's
                // teaching read fresh for it.
                crate::skills::refresh(&app).await;
                let (starting, which) = (Arc::clone(&app), id.clone());
                let first = tokio::task::spawn_blocking(move || {
                    if let Some(script) = store::script_dir(&super::data_of(&starting), &which)
                        .ok()
                        .and_then(|dir| store::read(&dir).ok())
                    {
                        if script.get("firstBuild").is_none() {
                            tell_import(&starting, &script, "Ready to script", "");
                        }
                        super::missing::schedule(&starting, &which, &script);
                    }
                    start_first_build(&starting, &which)
                })
                .await;
                // A build waiting for the channel's lessons keeps the row, waiting (`wait_for_lessons`).
                if !matches!(first, Ok(FirstBuild::WaitsForLessons)) {
                    app.jobs.end(&key_of(&id));
                }
            }
            Ok(Ok(Outcome::Paused)) => {
                if let Some(script) = store::script_dir(&super::data_of(&app), &id)
                    .ok()
                    .and_then(|dir| store::read(&dir).ok())
                {
                    let summary = script
                        .pointer("/decision/summary")
                        .and_then(Value::as_str)
                        .unwrap_or("a choice to make");
                    tell_import(&app, &script, "The import needs you", summary);
                }
                app.jobs.end(&key_of(&id))
            }
            Ok(Err(failure)) => failed(&app, &id, &failure),
            Err(error) => failed(
                &app,
                &id,
                &Failure::of(
                    Kind::Broken,
                    format!("its import ended unexpectedly ({error}); this is a bug in Edit"),
                ),
            ),
        }
    });
}

/// An import that failed: trouble that passes waits in its row and is tried again by itself, the script still
/// importing; the person's (or the same failure over and over) stops it, said on the script.
fn failed(app: &Arc<App>, id: &str, failure: &Failure) {
    let key = key_of(id);
    let kind = crate::failure::kind_of(failure);
    let data = super::data_of(app);
    let Ok(dir) = store::script_dir(&data, id) else {
        app.jobs.end(&key);
        return;
    };
    if crate::failure::waits_by_itself(kind) {
        app.jobs.wait(&key, failure, None);
        if app
            .jobs
            .get(&key)
            .is_some_and(|job| job.state != State::Failed)
        {
            diag::warn(
                "script",
                &format!(
                    "{}: its import waits by itself ({}): {}",
                    super::cloud::named(id, ""),
                    kind.name(),
                    failure.message
                ),
            );
            let _ = app.script.update(
                &dir,
                |script| {
                    let fields = store::object(script);
                    fields.insert("status".to_owned(), json!("processing"));
                    fields.insert("error".to_owned(), Value::Null);
                },
                true,
            );
            return;
        }
    }
    app.jobs.end(&key);
    diag::error(
        "script",
        &format!(
            "{}: its import stopped ({}): {}",
            super::cloud::named(id, ""),
            kind.name(),
            failure.message
        ),
    );
    let message = failure.message.clone();
    let saved = app.script.update(
        &dir,
        |script| {
            let fields = store::object(script);
            fields.insert("status".to_owned(), json!("error"));
            fields.insert("error".to_owned(), json!(message));
            fields.remove("stage");
            if kind == Kind::Broken {
                fields.insert("stuckOn".to_owned(), json!(crate::config::current_build()));
            }
        },
        true,
    );
    if let Ok(script) = saved {
        tell_import(app, &script, "The import stopped", &message);
    }
}

fn tell_import(app: &App, script: &Value, title: &str, detail: &str) {
    let id = store::text(script, "id");
    let name = store::text(script, "title");
    let name = if name.is_empty() {
        "Untitled script"
    } else {
        name
    };
    let body = if detail.trim().is_empty() {
        name.to_owned()
    } else {
        format!("{name}: {}", crate::window::notices::line(detail))
    };
    app.platform.window.notify(crate::window::Notice {
        key: format!("import:{id}:{}", now_ms()),
        title: title.into(),
        body,
        path: format!("/scripts/{id}"),
    });
}

// ---------------------------------------------------------------- stopping

/// Stops whatever runs on script `id` (its import, running or in line, and Claude) without deleting it: the import's
/// work ends at once, the script is marked stopped on disk (so it never finishes into a build, and nothing carries it
/// on after a restart), and its row is crossed off as cancelled. `{stopped, import, claude}`.
pub fn stop(app: &App, data: &Path, id: &str, why: &str) -> ApiResult<Value> {
    let dir = store::script_dir(data, id)?;
    let in_flight = app.script.imports.stop(id);
    let claude = super::recovery::stop(app, id).unwrap_or_else(|_| app.script.jobs.running(id));
    let key = key_of(id);
    let row = app.jobs.get(&key).filter(crate::jobs::Job::live);
    let script = store::read(&dir).ok();
    let status = script
        .as_ref()
        .map(|script| store::text(script, "status").to_owned())
        .unwrap_or_default();
    let import = in_flight || row.is_some() || status == "processing";
    if import {
        mark_stopped(app, &dir);
    }
    if row.is_some() {
        app.jobs.cancelled(&key);
        app.jobs.end(&key);
    }
    if import || claude {
        diag::info(
            "script",
            &format!(
                "{}: stopped ({why}){}{}",
                super::cloud::named(
                    id,
                    script
                        .as_ref()
                        .map_or("", |script| store::text(script, "title"))
                ),
                if import { ": its import" } else { "" },
                if claude { ": Claude's work on it" } else { "" },
            ),
        );
    }
    Ok(json!({"stopped": true, "import": import, "claude": claude}))
}

/// The script says it was stopped: not importing any more, no first build, retried only by the person.
fn mark_stopped(app: &App, dir: &Path) {
    let change = |script: &mut Value| {
        let importing = matches!(store::text(script, "status"), "processing" | "needs_choice");
        let fields = store::object(script);
        if importing {
            fields.insert("status".to_owned(), json!("error"));
            fields.insert("error".to_owned(), json!(STOPPED));
        }
        // Where it stopped stays said (Home: "Stopped · Downloading"); nothing waits on a choice or a build.
        fields.remove("decision");
        fields.remove("firstBuild");
        fields.insert("stoppedAt".to_owned(), json!(now_ms()));
    };
    if app.script.update(dir, change, true).is_ok() {
        return;
    }
    // Saved here even under another computer's lock: the import was this one's, and it must not be carried on.
    if let Ok(mut script) = store::read(dir) {
        change(&mut script);
        store::object(&mut script).insert("updatedAt".to_owned(), json!(now_ms()));
        let _ = write_atomic(
            &dir.join("script.json"),
            store::pretty(&store::body(&script)).as_bytes(),
        );
    }
}

// ---------------------------------------------------------------- carrying on

/// An import a restart cut off (its row still live) or one waiting by itself that's due: started again from what it
/// kept, or put in line. One stopped, deleted or no longer importing is crossed off.
pub fn resumers(app: &Arc<App>) -> Resumers {
    let mut out: Resumers = HashMap::new();
    let weak = Arc::downgrade(app);
    out.insert(
        "writer".to_owned(),
        Arc::new(move |job| {
            let weak = weak.clone();
            Box::pin(async move {
                let app = weak
                    .upgrade()
                    .ok_or_else(|| Resume::Gone("Edit is stopping".into()))?;
                super::recovery::legacy(&app, job).map_err(Resume::Gone)
            })
        }),
    );
    let weak = Arc::downgrade(app);
    out.insert(
        KIND.to_owned(),
        Arc::new(move |job: crate::jobs::Job| {
            let weak = weak.clone();
            Box::pin(async move {
                let Some(app) = weak.upgrade() else {
                    return Err(Resume::Gone("Edit is stopping".to_owned()));
                };
                if job.key == crate::jobs::key_of(KIND, &job.project, "exact") {
                    let dir = store::script_dir(&super::data_of(&app), &job.project)
                        .map_err(|e| Resume::Gone(e.message))?;
                    if app.script.working(&job.project) {
                        return Err(Resume::from("The script is busy.".to_owned()));
                    }
                    return match super::exact::refine(&app, &dir).await {
                        Ok(()) => Ok(()),
                        Err(error)
                            if crate::failure::kind_of(&Failure::new(error.as_str()))
                                == Kind::Quota =>
                        {
                            Ok(())
                        }
                        Err(error) => Err(Resume::from(error)),
                    };
                }
                // Ready before the restart, its first build not started yet: started now, and its row crossed off.
                crate::skills::refresh(&app).await;
                let (starting, which) = (Arc::clone(&app), job.project.clone());
                let first =
                    tokio::task::spawn_blocking(move || start_first_build(&starting, &which))
                        .await
                        .unwrap_or(FirstBuild::No);
                match first {
                    FirstBuild::Started => Err(Resume::Gone(
                        "its import was ready: its first build started".to_owned(),
                    )),
                    // Its row waits again (`wait_for_lessons`).
                    FirstBuild::WaitsForLessons => Ok(()),
                    FirstBuild::No => carry_on(&app, &job.project).map_err(Resume::Gone),
                }
            })
        }),
    );
    out
}

/// Starts script `id`'s import again (or puts it in line) when it's still importing and wasn't stopped.
pub fn carry_on(app: &Arc<App>, id: &str) -> Result<(), String> {
    let data = super::data_of(app);
    let dir = store::script_dir(&data, id).map_err(|error| error.message)?;
    let script = store::read(&dir).map_err(|_| "the script is gone".to_owned())?;
    if store::truthy(script.get("stoppedAt")) && store::text(&script, "status") != "processing" {
        return Err("it was stopped".to_owned());
    }
    if store::text(&script, "status") != "processing" {
        return Err("it isn't importing".to_owned());
    }
    if app.script.imports.importing(id) {
        return Ok(());
    }
    admit(app, id).map(|_| ()).map_err(|error| error.message)
}

/// What became of a script's first build (`start_first_build`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirstBuild {
    /// It started (or the footage search it asked for, which builds after).
    Started,
    /// It waits for the channel's lessons to be read: kept on the script, its import's row waiting to try again.
    WaitsForLessons,
    /// Nothing started: there was none, it waits on footage still coming, or it was let go (said why).
    No,
}

/// First builds start one at a time here, so two callers (the import ending, its missing footage's tries, a restart)
/// never both start one.
static STARTING: Mutex<()> = Mutex::new(());

/// Starts the first build script `id` was made with (imports.ts `buildWhenReady`), as the Build button starts one
/// (script_agent.rs `start_build`): its note the producer's request. It stays on the script until the build has
/// started (`start_build` takes it off then), so Edit closing in between starts it after the restart (`resumers`),
/// and never twice. One not ready, stopped, or on a script another computer holds starts nothing and keeps it; one
/// already written or with Claude already on it lets it go. With no note, a channel's script whose lessons can't be
/// read yet keeps it, and its import's row waits and tries again by itself (`wait_for_lessons`) until they're read;
/// one taught nothing lets it go (`buildWaits` says why). A build that won't start says why in the chat. Reads and
/// writes the script's JSON: its callers run it off the server's thread.
pub fn start_first_build(app: &Arc<App>, id: &str) -> FirstBuild {
    let _one = STARTING.lock();
    let data = super::data_of(app);
    let Ok(dir) = store::script_dir(&data, id) else {
        return FirstBuild::No;
    };
    let Ok(script) = store::read(&dir) else {
        return FirstBuild::No;
    };
    let Some(kept) = script.get("firstBuild").filter(|kept| !kept.is_null()) else {
        return FirstBuild::No;
    };
    if store::text(&script, "status") != "ready" || store::truthy(script.get("stoppedAt")) {
        return FirstBuild::No;
    }
    let name = super::cloud::named(id, store::text(&script, "title"));
    if let Err(error) = app.script.locks.may_write(id, &app.script.timing()) {
        diag::warn(
            "script",
            &format!(
                "{name}: its import is ready, but its first build wasn't started: {}",
                error.message
            ),
        );
        return FirstBuild::No;
    }
    let note = store::text(kept, "note").to_owned();
    let let_go = || {
        let _ = app.script.update(
            &dir,
            |script| {
                store::object(script).remove("firstBuild");
            },
            true,
        );
    };
    if store::written(&script) {
        let_go();
        diag::info(
            "script",
            &format!("{name}: its import is ready; it's written already, so no first build"),
        );
        return FirstBuild::No;
    }
    // Claude on it, or the footage search a first build asked for carrying on after a restart (`hunt:<id>`).
    let hunting = app
        .jobs
        .get(&crate::jobs::key_of(super::finder::KIND, id, ""))
        .is_some_and(|job| job.live());
    if app.script.jobs.running(id) || hunting {
        let_go();
        diag::info(
            "script",
            &format!("{name}: its import is ready; Claude is on it already, so no first build"),
        );
        return FirstBuild::No;
    }
    let missing: Vec<String> = script
        .get("missing")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|one| store::text(one, "title").to_owned())
        .collect();
    if !missing.is_empty() {
        diag::info(
            "script",
            &format!(
                "{name}: writing starts without {}, missing",
                missing.join(", ")
            ),
        );
    }
    let asked = super::scripting::Message {
        files: crate::script_agent::files_of(kept),
        ..super::scripting::Message::new(&note)
    };
    match crate::script_agent::start_build(app, id, &asked) {
        Ok(_) => {
            diag::info(
                "script",
                &format!(
                    "{name}: its import is ready, so its build started{}",
                    if note.trim().is_empty() {
                        ""
                    } else {
                        " with the note given"
                    }
                ),
            );
            FirstBuild::Started
        }
        // Lessons not read yet: kept, and tried again by itself.
        Err(crate::script_agent::NotStarted::Waits(why)) if why == crate::script_agent::UNREAD => {
            wait_for_lessons(app, id, store::text(&script, "title"));
            diag::info(
                "script",
                &format!("{name}: its import is ready; its build waits: {why}"),
            );
            FirstBuild::WaitsForLessons
        }
        // Footage on its way keeps it on the script (`start_build` kept it again), and an untaught channel's script
        // with no note keeps why (`buildWaits`) and lets it go: neither is a failure to say in the chat.
        Err(crate::script_agent::NotStarted::Waits(why)) => {
            if why == crate::script_agent::UNTAUGHT {
                let_go();
            }
            diag::info(
                "script",
                &format!("{name}: its import is ready; its build waits: {why}"),
            );
            FirstBuild::No
        }
        Err(crate::script_agent::NotStarted::Refused(error)) => {
            let_go();
            diag::warn(
                "script",
                &format!("{name}: starting its build after the import: {error}"),
            );
            if !note.trim().is_empty() {
                super::chat::add(&dir, super::chat::turn("producer", &note, None, false, &[]));
            }
            super::chat::add(
                &dir,
                super::chat::turn(
                    "editor",
                    &format!("The first build didn't start: {error}"),
                    None,
                    true,
                    &[],
                ),
            );
            FirstBuild::No
        }
    }
}

/// A first build waiting for the channel's lessons: script `id`'s import row (begun again when it was crossed off)
/// waits as a passing failure does, so it's tried again by itself (`resumers`), sooner once Edit is signed in again,
/// and a restart keeps it. Only the computer that imported the script has the row. Not shown as an import (`progress`).
fn wait_for_lessons(app: &App, id: &str, title: &str) {
    let key = key_of(id);
    if !app.jobs.get(&key).is_some_and(|job| job.live()) {
        let mut args = Map::new();
        args.insert("title".to_owned(), json!(title));
        app.jobs.begin(KIND, id, args, "", None);
    }
    app.jobs.wait(
        &key,
        &Failure::of(Kind::Passing, crate::script_agent::UNREAD),
        None,
    );
}

/// Imports a restart cut off before they had rows of their own: given one, so the runner carries them on.
pub fn adopt_cut(app: &Arc<App>, data: &Path) {
    for id in store::ids(data) {
        let Ok(dir) = store::script_dir(data, &id) else {
            continue;
        };
        let Ok(script) = store::read(&dir) else {
            continue;
        };
        if store::text(&script, "status") != "processing" || store::truthy(script.get("stoppedAt"))
        {
            continue;
        }
        if app.jobs.get(&key_of(&id)).is_some_and(|job| job.live()) {
            continue;
        }
        diag::info(
            "script",
            &format!("{id}: an import a restart cut off, carried on"),
        );
        let _ = carry_on(app, &id);
    }
}

/// Answers a paused import, or retries one that failed or was stopped, then carries on.
pub async fn resume(app: &Arc<App>, id: &str, choice: &Value) -> ApiResult<Value> {
    let data = super::data_of(app);
    let dir = store::script_dir(&data, id)?;
    let kind = choice
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if app.script.jobs.running(id) {
        return Err(bad(
            "Wait for this project's current job to finish before retrying its import.",
        ));
    }
    if app.script.imports.importing(id) {
        return Err(bad("This import is already running."));
    }
    let mut script = store::read(&dir)?;
    let status = store::text(&script, "status").to_owned();
    let missing: Vec<Value> = script
        .get("missing")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if kind == "retry_missing" || kind == "skip_missing" {
        if missing.is_empty() {
            return Err(bad("No footage is missing from this script."));
        }
        if kind == "skip_missing" {
            let which = choice.get("id").and_then(Value::as_str).unwrap_or("");
            let left = skip_missing(&dir, &script, which)?;
            let gone = missing
                .iter()
                .find(|one| store::text(one, "id") == which)
                .cloned()
                .unwrap_or_default();
            let title = store::text(&gone, "title");
            let saved = app.script.update(
                &dir,
                |script| {
                    store::object(script).insert("missing".to_owned(), json!(left));
                    super::missing::add_note(script, &super::missing::left_out_note(title));
                    if let Some(source) = gone.get("source").and_then(Value::as_u64) {
                        super::ready::leave(script, source);
                    }
                },
                true,
            )?;
            // Gone without: a build it held starts once nothing else is still on its way (missing.rs).
            super::missing::schedule(app, id, &saved);
            if status == "ready" && super::missing::holding(&saved).is_empty() {
                let (app, id) = (Arc::clone(app), id.to_owned());
                tokio::spawn(async move {
                    super::missing::build_if_waiting(&app, &id).await;
                });
            }
            return Ok(saved);
        }
    }
    let words_missing = status == "ready"
        && store::words(&script).is_empty()
        && !store::truthy(script.get("noSpeech"));
    let cut = status == "processing";
    let retrying_missing = kind == "retry_missing" && status == "ready";
    if !(status == "error" || status == "needs_choice" || words_missing || cut || retrying_missing)
    {
        return Err(bad("This import isn't waiting on anything."));
    }
    let decision = script.get("decision").cloned().unwrap_or(Value::Null);
    match kind.as_str() {
        "dismiss" => {
            return app.script.update(
                &dir,
                |script| {
                    store::object(script).insert("dismissedAt".to_owned(), json!(now_ms()));
                },
                true,
            );
        }
        "cancel" => {
            return app.script.update(
                &dir,
                |script| {
                    let fields = store::object(script);
                    fields.remove("decision");
                    fields.insert("status".to_owned(), json!("error"));
                    fields.insert(
                        "error".to_owned(),
                        json!("Import cancelled. Retry starts it again from what it kept."),
                    );
                },
                true,
            );
        }
        "no_transcript" if store::text(&decision, "kind") == "no_speech" => {
            store::object(&mut script).insert("noSpeech".to_owned(), json!(true));
        }
        "replace" => {
            let url = choice
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            let which = choice.get("id").and_then(Value::as_str);
            replace_source(&dir, &mut script, which, &url).map_err(bad)?;
        }
        "retry" | "retry_missing" => {}
        _ => return Err(bad("That answer doesn't fit what this import asked.")),
    }
    {
        let fields = store::object(&mut script);
        fields.remove("decision");
        fields.remove("dismissedAt");
        fields.remove("stuckOn");
        fields.remove("stoppedAt");
        fields.insert("status".to_owned(), json!("processing"));
        fields.insert("stage".to_owned(), json!("reading"));
        fields.insert("error".to_owned(), Value::Null);
        fields.insert("updatedAt".to_owned(), json!(now_ms()));
    }
    app.script.write(&dir, &script)?;
    if !admit(app, id)? {
        let fields = store::object(&mut script);
        fields.insert("stage".to_owned(), json!("queued"));
        fields.insert("queued".to_owned(), json!(true));
    }
    Ok(script)
}

/// A recording that didn't come in, gone without: left out of the case for good.
pub(super) fn skip_missing(dir: &Path, script: &Value, which: &str) -> ApiResult<Vec<Value>> {
    let missing: Vec<Value> = script
        .get("missing")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !missing.iter().any(|one| store::text(one, "id") == which) {
        return Err(bad("That recording isn't missing from this script."));
    }
    let (file, field) = match store::text(script, "sourceKind") {
        "compilation" => (dir.join("compilation").join("videos.json"), "skipped"),
        _ => (dir.join("drive").join("manifest.json"), "skipped"),
    };
    if let Some(mut kept) = read_json(&file) {
        let fields = store::object(&mut kept);
        let mut skipped: Vec<Value> = fields
            .get(field)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        skipped.push(json!(which));
        fields.insert(field.to_owned(), json!(skipped));
        let _ = write_atomic(&file, store::pretty(&kept).as_bytes());
    }
    Ok(missing
        .into_iter()
        .filter(|one| store::text(one, "id") != which)
        .collect())
}

/// A video that failed, given another link: a compilation's video `id` (its index), or the script's own video.
fn replace_source(
    dir: &Path,
    script: &mut Value,
    id: Option<&str>,
    url: &str,
) -> Result<(), String> {
    let kind = if drive_of(url).is_ok() {
        "drive"
    } else if super::sources::video_id(url).is_some() {
        check_url(url)?;
        "youtube"
    } else {
        return Err("Give a YouTube or Google Drive link to the video.".to_owned());
    };
    let note = |script: &mut Value, text: String| super::missing::add_note(script, &text);
    if store::text(script, "sourceKind") == "compilation" {
        let path = dir.join("compilation").join("videos.json");
        let mut videos = read_json(&path)
            .ok_or_else(|| "That video isn't one of this compilation's.".to_owned())?;
        let index: usize = id
            .and_then(|id| id.parse().ok())
            .ok_or_else(|| "That video isn't one of this compilation's.".to_owned())?;
        let before = {
            let video = store::object(&mut videos)
                .get_mut("videos")
                .and_then(Value::as_array_mut)
                .and_then(|all| all.get_mut(index))
                .ok_or_else(|| "That video isn't one of this compilation's.".to_owned())?;
            let named = match store::text(video, "title") {
                "" => store::text(video, "url").to_owned(),
                title => title.to_owned(),
            };
            let fields = store::object(video);
            fields.insert("url".to_owned(), json!(url));
            // The old one's: this one's isn't known yet.
            fields.remove("size");
            named
        };
        let fields = store::object(&mut videos);
        let skipped: Vec<Value> = fields
            .get("skipped")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|one| one.as_str() != Some(&index.to_string()))
            .collect();
        fields.insert("skipped".to_owned(), json!(skipped));
        let _ = write_atomic(&path, store::pretty(&videos).as_bytes());
        // The old video's file goes, so the new one comes down in its place.
        let _ = std::fs::remove_file(dir.join("compilation").join(format!("{index:02}.mp4")));
        let _ = std::fs::remove_dir_all(dir.join("pieces"));
        let _ = std::fs::remove_file(store::proxy_path(dir));
        note(script, format!("{before} replaced by {url}"));
        return Ok(());
    }
    let own = store::text(script, "sourceKind");
    if own != "youtube" && own != "drive" {
        return Err("Only a video link can be replaced.".to_owned());
    }
    let before = store::text(script, "sourceUrl").to_owned();
    note(script, format!("{before} replaced by {url}"));
    let fields = store::object(script);
    fields.insert("sourceKind".to_owned(), json!(kind));
    fields.insert("sourceUrl".to_owned(), json!(url));
    let _ = std::fs::remove_dir_all(dir.join("drive"));
    let _ = std::fs::remove_dir_all(dir.join("pieces"));
    let _ = std::fs::remove_file(store::proxy_path(dir));
    Ok(())
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

// ---------------------------------------------------------------- checking videos

/// One line checked: what the video is, or why it can't be imported.
async fn check_one(app: &App, url: &str, reuse: bool, earlier: Option<&str>) -> Value {
    let (title, channel, duration, problem, warning): (
        String,
        String,
        Option<f64>,
        Option<String>,
        Option<String>,
    ) = if super::trello::is_doc(url) {
        match super::reuse::read_doc(app, url).await {
            Ok(doc) => (
                doc.title,
                "Google Doc".to_owned(),
                None,
                doc.narration
                    .trim()
                    .is_empty()
                    .then(|| "That Doc holds no script to reuse.".to_owned()),
                doc.footage.is_none().then(|| {
                    "Lists no footage, so its video can't be brought in for intro clips.".to_owned()
                }),
            ),
            Err(error) => (String::new(), String::new(), None, Some(error), None),
        }
    } else if url.contains("drive.google.com") {
        match drive_recordings(app, url).await {
            Ok((title, recordings)) => {
                let problem = recordings
                    .is_empty()
                    .then(|| "That Drive link has no recordings.".to_owned());
                (title, "Google Drive".to_owned(), None, problem, None)
            }
            Err(error) => (String::new(), String::new(), None, Some(error), None),
        }
    } else {
        match super::sources::probe(app, url).await {
            Ok(v) => (v.title, v.channel, v.duration, v.problem, None),
            Err(error) => {
                let (problem, warning) = super::sources::trouble(error);
                (String::new(), String::new(), None, problem, warning)
            }
        }
    };
    let mut check = json!({
        "url": url,
        "reuse": reuse,
        "title": title,
        "channel": channel,
        "durationMs": duration,
        "problem": problem,
        "warning": warning,
    });
    if let Some(earlier) = earlier {
        let found = super::reuse::earlier_found(app, earlier, url).await;
        let fields = store::object(&mut check);
        fields.insert("earlier".to_owned(), json!(earlier));
        fields.insert("earlierFound".to_owned(), json!(found));
    }
    check
}

/// Each line checked before anything downloads, four at a time: one video as well as a compilation's twenty. Each
/// source is checked once however its link is written. A link Edit can't bring in is its own row's problem, after the
/// rest: refusing them all for it told JJ only "Couldn't start the script. Something unexpected got in the way"
/// (Dec 22), not which link.
pub async fn check_videos(app: &App, given: &[String]) -> Vec<Value> {
    let text = secure(&given.join("\n"));
    let refused = unsupported(&text).into_iter().map(|url| {
        json!({
            "url": url,
            "reuse": false,
            "title": "",
            "channel": "",
            "durationMs": null,
            "problem": "Edit can't use this link. It takes a YouTube video, a Google Drive link or a script's Google Doc.",
            "warning": null,
        })
    });
    let lines = parse(&text);
    let mut wanted: Vec<(String, bool, Option<String>)> = Vec::new();
    let mut next_reuse = 0;
    let after = |reuse: &Value| reuse.get("after").and_then(Value::as_u64).unwrap_or(0) as usize;
    for (index, url) in lines.urls.iter().enumerate() {
        while let Some(reuse) = lines
            .reuses
            .get(next_reuse)
            .filter(|one| after(one) == index)
        {
            wanted.push((
                store::text(reuse, "url").to_owned(),
                true,
                reuse
                    .get("earlier")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            ));
            next_reuse += 1;
        }
        wanted.push((url.clone(), false, None));
    }
    for reuse in lines.reuses.iter().skip(next_reuse) {
        wanted.push((
            store::text(reuse, "url").to_owned(),
            true,
            reuse
                .get("earlier")
                .and_then(Value::as_str)
                .map(str::to_owned),
        ));
    }
    let mut checks: Vec<Value> = futures_util::stream::iter(wanted)
        .map(|(url, reuse, earlier)| async move {
            check_one(app, &url, reuse, earlier.as_deref()).await
        })
        .buffered(4)
        .collect()
        .await;
    checks.extend(refused);
    checks
}

// ---------------------------------------------------------------- the import's steps

/// How an import ended without failing: ready, or paused on a question for the person.
enum Outcome {
    Ready,
    Paused,
}

fn stopped(stop: &AtomicBool) -> Result<(), Failure> {
    if stop.load(Ordering::Acquire) {
        Err(Failure::of(Kind::Person, STOPPED))
    } else {
        Ok(())
    }
}

/// Says where the import is: in the progress list and on its row.
fn say(app: &App, id: &str, stage: &str, percent: u32) {
    app.script.imports.stage(id, stage, percent);
    let mut args = Map::new();
    args.insert("stage".to_owned(), json!(stage));
    args.insert("percent".to_owned(), json!(percent));
    args.insert("moved_ms".to_owned(), json!(now_ms()));
    let key = key_of(id);
    app.jobs.patch(&key, args);
    app.jobs.beat(&key);
}

/// One recording (or video) of a case to bring in: where it's from and what it's called.
#[derive(Clone, Debug)]
struct Item {
    /// Its place among the case's recordings: its files are named by it.
    index: usize,
    /// `drive:<id>` or a YouTube link.
    from: String,
    title: String,
    url: String,
    /// The extension its download keeps.
    ext: String,
    /// The input of the script's brief it's of, by its number there (ready.rs).
    source: Option<u64>,
    /// Its bytes, when Drive says.
    size: Option<u64>,
}

/// A recording brought in: where FFmpeg reads it (a file here, or the cloud's address) and what it holds.
#[derive(Clone, Debug)]
struct Fetched {
    item: Item,
    read: PathBuf,
    found: media::Streams,
    /// How much of it plays, when it's been read already (its piece is made and the recording let go).
    held: Option<f64>,
}

/// A Drive link's name and videos: a folder's, by name, or the one file's.
pub(super) async fn drive_recordings(
    app: &App,
    url: &str,
) -> Result<(String, Vec<crate::drive_import::Listed>), String> {
    let (folder, id) = drive_of(url)?;
    let name = crate::drive_import::name_of(app, &id).await?;
    if folder {
        let videos = crate::drive_import::recordings_in(app, &id).await?;
        return Ok((name, videos));
    }
    let size = crate::drive_import::ranged::size_of(app, &id).await;
    Ok((
        name.clone(),
        vec![crate::drive_import::Listed { id, name, size }],
    ))
}

pub(crate) fn extension(name: &str) -> String {
    let ext = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_lowercase())
        .unwrap_or_default();
    if !ext.is_empty() && ext.len() <= 5 && ext.chars().all(|char| char.is_ascii_alphanumeric()) {
        ext
    } else {
        "mp4".to_owned()
    }
}

fn stem(name: &str) -> String {
    name.rsplit_once('.')
        .map_or(name, |(stem, _)| stem)
        .to_owned()
}

/// A Drive case's recordings, listed once and kept beside them (`drive/manifest.json`), the person's skips left out.
async fn drive_items(app: &Arc<App>, dir: &Path, script: &mut Value) -> Result<Vec<Item>, Failure> {
    let path = dir.join("drive").join("manifest.json");
    let manifest = match read_json(&path) {
        Some(kept) => kept,
        None => {
            let (title, recordings) = drive_recordings(app, store::text(script, "sourceUrl"))
                .await
                .map_err(Failure::new)?;
            if store::text(script, "title") == DRIVE_DEFAULT && !title.is_empty() {
                store::object(script).insert("title".to_owned(), json!(title));
            }
            let manifest = json!({
                "recordings": recordings.iter().map(|one| json!({"id": one.id, "name": one.name, "size": one.size})).collect::<Vec<_>>(),
                "skipped": [],
            });
            let _ = std::fs::create_dir_all(dir.join("drive"));
            let _ = write_atomic(&path, store::pretty(&manifest).as_bytes());
            manifest
        }
    };
    let skipped: Vec<String> = manifest
        .get("skipped")
        .and_then(Value::as_array)
        .map(|all| {
            all.iter()
                .filter_map(|one| one.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let items: Vec<Item> = manifest
        .get("recordings")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .enumerate()
        .filter(|(_, one)| !skipped.iter().any(|id| id == store::text(one, "id")))
        .map(|(index, one)| Item {
            index,
            from: format!("drive:{}", store::text(one, "id")),
            title: stem(store::text(one, "name")),
            url: format!(
                "https://drive.google.com/file/d/{}/view",
                store::text(one, "id")
            ),
            ext: extension(store::text(one, "name")),
            source: None,
            size: one.get("size").and_then(Value::as_u64),
        })
        .collect();
    if items.is_empty() {
        return Err(Failure::of(
            Kind::Person,
            "No recordings are left to import from this folder.",
        ));
    }
    Ok(items)
}

/// The bytes an import writes: with every recording kept here, and with each let go once its piece is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Needs {
    whole: u64,
    tight: u64,
}

/// What `recordings` need, each its bytes still to come and its whole size.
fn needs(recordings: &[(u64, u64)]) -> Needs {
    // A piece and its share of the joined preview, each estimated at one fifth of the recording.
    let made = recordings.iter().fold(1_000_000_000_u64, |sum, (_, size)| {
        sum.saturating_add(size.div_ceil(5).saturating_mul(2))
    });
    let mut coming: Vec<u64> = recordings.iter().map(|(coming, _)| *coming).collect();
    coming.sort_unstable_by(|a, b| b.cmp(a));
    let sum = |of: &[u64]| of.iter().fold(made, |all, one| all.saturating_add(*one));
    Needs {
        whole: sum(&coming),
        tight: sum(coming.get(..DOWNLOADS).unwrap_or(&coming)),
    }
}

/// Whether there's room for `items` before any downloads: true when each must be let go once its piece is made.
async fn room(app: &Arc<App>, dir: &Path, sub: &str, items: &[Item]) -> Result<bool, Failure> {
    let (app, dir, folder, items) = (
        Arc::clone(app),
        dir.to_owned(),
        dir.join(sub),
        items.to_vec(),
    );
    tokio::task::spawn_blocking(move || {
        let recordings: Vec<(u64, u64)> = items
            .iter()
            // A YouTube video goes to Edit's originals, which keep their own room.
            .filter(|item| item.from.starts_with("drive:"))
            .filter_map(|item| {
                let size = item.size.unwrap_or(0);
                // Its piece is made already: nothing of it comes down again.
                if kept_piece(&dir, item).is_some() {
                    return None;
                }
                let dest = folder.join(format!("{:02}.{}", item.index, item.ext));
                Some((crate::drive_import::missing(&dest, size), size))
            })
            .collect();
        if recordings.is_empty() {
            return Ok(kept_any(&dir));
        }
        let Needs { whole, tight } = needs(&recordings);
        let admit = |bytes| {
            crate::cache_cleanup::admit(&app, &dir, bytes, "This import", "retry").map_err(
                |message| Failure {
                    message,
                    ..Failure::no_room(bytes)
                },
            )
        };
        // One recording has no pieces to be made of: it's here whole, or waits.
        if items.len() < 2 {
            return admit(whole).map(|()| false);
        }
        if !kept_any(&dir) && admit(whole).is_ok() {
            return Ok(false);
        }
        admit(tight).map(|()| true)
    })
    .await
    .map_err(|error| Failure::new(error.to_string()))?
}

fn piece_of(dir: &Path, index: usize) -> PathBuf {
    dir.join("pieces").join(format!("{index:02}.mp4"))
}

/// Whether an earlier run of this import made pieces and let their recordings go.
fn kept_any(dir: &Path) -> bool {
    std::fs::read_dir(dir.join("pieces")).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| entry.path().extension().is_some_and(|kind| kind == "json"))
    })
}

/// The recording whose piece is made and which was let go, as `piece_now` left it.
fn kept_piece(dir: &Path, item: &Item) -> Option<Fetched> {
    let piece = piece_of(dir, item.index);
    if !piece.is_file() {
        return None;
    }
    let kept = read_json(&piece.with_extension("json"))?;
    // Another recording took its place in the list since.
    if store::text(&kept, "from") != item.from {
        return None;
    }
    let flag = |name: &str| kept.get(name) == Some(&json!(true));
    Some(Fetched {
        item: item.clone(),
        read: piece,
        found: media::Streams {
            video: flag("video"),
            audio: flag("audio"),
            duration_ms: kept.get("durationMs").and_then(Value::as_f64)?,
        },
        held: Some(kept.get("heldMs").and_then(Value::as_f64)?),
    })
}

/// Makes a recording's piece at once and lets the recording go, when the disk can't hold them all.
async fn piece_now(
    dir: &Path,
    mut one: Fetched,
    stop: &Arc<AtomicBool>,
) -> Result<Fetched, String> {
    // One at a time, as the pieces are made when the recordings are kept.
    static MAKING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let _turn = MAKING.acquire().await.map_err(|error| error.to_string())?;
    let claimed = one.found.duration_ms;
    let held = media::playable_ms(&one.read, claimed).await;
    let piece = piece_of(dir, one.item.index);
    let making = piece.with_extension("partial.mp4");
    let playable = media::Streams {
        duration_ms: held,
        ..one.found.clone()
    };
    let made = media::encode_piece(&one.read, &making, &playable, Some(Arc::clone(stop))).await;
    if let Err(error) = made {
        let _ = std::fs::remove_file(&making);
        return Err(error);
    }
    std::fs::rename(&making, &piece).map_err(|error| error.to_string())?;
    let kept = json!({"from": one.item.from, "video": one.found.video, "audio": one.found.audio, "durationMs": claimed, "heldMs": held});
    write_atomic(
        &piece.with_extension("json"),
        store::pretty(&kept).as_bytes(),
    )
    .map_err(|error| error.to_string())?;
    // Only the import's own copy: a video read from Edit's originals or the cloud is theirs.
    if one.read.starts_with(dir) {
        let _ = std::fs::remove_file(&one.read);
    }
    one.held = Some(held);
    Ok(one)
}

/// A compilation's videos, looked up once and kept beside them (`compilation/videos.json`), the person's skips left
/// out. A Drive folder among them is its recordings, each a video.
async fn compilation_items(app: &App, dir: &Path, script: &Value) -> Result<Vec<Item>, Failure> {
    let path = dir.join("compilation").join("videos.json");
    let mut videos = match read_json(&path) {
        Some(kept) => kept,
        None => {
            let mut listed: Vec<Value> = Vec::new();
            for (url, source) in store::text(script, "sourceUrl")
                .split('\n')
                .map(str::trim)
                .filter(|one| !one.is_empty())
                .zip(1_u64..)
            {
                // Expand before assigning indices. Every recording keeps its own
                // file, preview piece and retry/skip ID across restarts.
                let title = if matches!(drive_of(url), Ok((true, _))) {
                    let (_, recordings) = drive_recordings(app, url).await.map_err(Failure::new)?;
                    if !recordings.is_empty() {
                        for recording in recordings {
                            listed.push(json!({"url":format!("https://drive.google.com/file/d/{}/view",recording.id),"title":stem(&recording.name),"size":recording.size,"source":source}));
                        }
                        continue;
                    }
                    "Drive folder".to_owned()
                } else if drive_of(url).is_ok() {
                    drive_recordings(app, url)
                        .await
                        .map_or_else(|_| "Drive video".to_owned(), |(name, _)| name)
                } else {
                    super::sources::title(app, url)
                        .await
                        .unwrap_or_else(|_| url.to_owned())
                };
                listed.push(json!({"url": url, "title": title, "source": source}));
            }
            let videos = json!({"videos": listed, "skipped": []});
            let _ = std::fs::create_dir_all(dir.join("compilation"));
            let _ = write_atomic(&path, store::pretty(&videos).as_bytes());
            videos
        }
    };
    let skipped: Vec<String> = videos
        .get("skipped")
        .and_then(Value::as_array)
        .map(|all| {
            all.iter()
                .filter_map(|one| one.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    // Old manifests and replacements keep stable retry IDs. Append
    // additional entries to storage, then group them only in playback order.
    let mut expanded = false;
    if let Some(rows) = videos.get_mut("videos").and_then(Value::as_array_mut) {
        for index in 0..rows.len() {
            let Some(row) = rows.get_mut(index) else {
                continue;
            };
            let url = store::text(row, "url").to_owned();
            if skipped.contains(&index.to_string()) || !matches!(drive_of(&url), Ok((true, _))) {
                continue;
            }
            let Ok((_, files)) = drive_recordings(app, &url).await else {
                continue;
            };
            let source = super::ready::source_of(script, row);
            let mut entries=files.into_iter().map(|file|json!({"url":format!("https://drive.google.com/file/d/{}/view",file.id),"title":stem(&file.name),"size":file.size,"after":index,"source":source}));
            if let Some(first) = entries.next() {
                *row = first;
                rows.extend(entries);
                expanded = true;
            }
        }
    }
    if expanded {
        write_atomic(&path, store::pretty(&videos).as_bytes())
            .map_err(|e| Failure::new(e.to_string()))?;
    }
    let mut items: Vec<Item> = Vec::new();
    for (index, video) in videos
        .get("videos")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .enumerate()
    {
        if skipped.contains(&index.to_string()) {
            continue;
        }
        let url = store::text(video, "url").to_owned();
        let title = match store::text(video, "title") {
            "" => url.clone(),
            title => title.to_owned(),
        };
        let from = match drive_of(&url) {
            Ok((false, file)) => format!("drive:{file}"),
            Ok((true, _)) => {
                format!("missing:Couldn't read the recordings in this Drive folder ({url}).")
            }
            Err(_) => url.clone(),
        };
        items.push(Item {
            index,
            from,
            title,
            url,
            ext: "mp4".to_owned(),
            source: super::ready::source_of(script, video),
            size: video.get("size").and_then(Value::as_u64),
        });
    }
    items.sort_by_key(|item| {
        videos
            .get("videos")
            .and_then(|list| list.get(item.index))
            .and_then(|v| v.get("after"))
            .and_then(Value::as_u64)
            .unwrap_or(item.index as u64)
    });
    let one_case = script.get("compilation") != Some(&json!(true));
    if items.is_empty() || (one_case && items.len() < 2) {
        return Err(Failure::of(
            Kind::Person,
            if one_case {
                "A case across videos needs at least two of them."
            } else {
                "A compilation needs new footage."
            },
        ));
    }
    Ok(items)
}

/// One recording brought here (a Drive file into the case's folder) or to Edit's originals (a YouTube video), and
/// read for what it holds.
async fn fetch_item(
    app: &Arc<App>,
    dir: &Path,
    id: &str,
    sub: &str,
    item: &Item,
    keep: bool,
) -> Result<Fetched, String> {
    if let Some(why) = item.from.strip_prefix("missing:") {
        return Err(why.to_owned());
    }
    let read = if let Some(file) = item.from.strip_prefix("drive:") {
        crate::drive_import::download(
            app,
            &dir.join(sub),
            file,
            &format!("{:02}.{}", item.index, item.ext),
            &key_of(id),
            None,
        )
        .await?
    } else {
        let original = streamed::from_youtube(app, dir, &item.url, None).await?;
        original
            .here
            .clone()
            .unwrap_or_else(|| PathBuf::from(&original.url))
    };
    let found = media::streams(&read).await?;
    if found.duration_ms <= 0.0 || (!found.video && !found.audio) {
        return Err("no length, picture or sound could be read from it".to_owned());
    }
    if let Some(file) = item.from.strip_prefix("drive:").filter(|_| keep) {
        let name = format!("{file}.{}", item.ext);
        crate::cloud_media::drive_copy::behind(app, file, &read, &name, found.duration_ms / 1000.);
    }
    Ok(Fetched {
        item: item.clone(),
        read,
        found,
        held: None,
    })
}

/// Fetches only script `id`'s missing recordings `which` (their ids on its `missing` list), as the import would:
/// each one's outcome, by id. What comes is kept where the import finds it when it runs again (missing.rs).
pub(crate) async fn fetch_missing(
    app: &Arc<App>,
    dir: &Path,
    id: &str,
    script: &Value,
    which: &[String],
    job: &super::jobs::Job,
) -> Vec<(String, Result<(), String>)> {
    let kind = store::text(script, "sourceKind").to_owned();
    let mut copy = script.clone();
    let items = match kind.as_str() {
        "drive" => drive_items(app, dir, &mut copy).await,
        "compilation" => compilation_items(app, dir, script).await,
        _ => Err(Failure::new(
            "only a case of several recordings has footage missing",
        )),
    };
    let items = match items {
        Ok(items) => items,
        Err(failure) => {
            return which
                .iter()
                .map(|one| (one.clone(), Err(failure.message.clone())))
                .collect()
        }
    };
    let sub = if kind == "drive" {
        "drive"
    } else {
        "compilation"
    };
    let named = |item: &Item| {
        if kind == "drive" {
            item.from.trim_start_matches("drive:").to_owned()
        } else {
            item.index.to_string()
        }
    };
    let wanted: Vec<Item> = items
        .iter()
        .filter(|item| which.contains(&named(item)))
        .cloned()
        .collect();
    if let Err(failure) = room(app, dir, sub, &wanted).await {
        return which
            .iter()
            .map(|one| (one.clone(), Err(failure.message.clone())))
            .collect();
    }
    let mut out = Vec::new();
    for one in which {
        if job.is_stopped() {
            break;
        }
        let item = wanted.iter().find(|item| named(item) == *one);
        let got = match item {
            Some(item) => match tokio::select! {
                _ = job.until_stopped() => break,
                result = fetch_item(app,dir,id,sub,item,true) => result,
            } {
                Ok(got) => {
                    super::links::rejoin(
                        app,
                        job,
                        id,
                        dir,
                        super::links::Late {
                            source: item.source,
                            url: &item.url,
                            title: &item.title,
                        },
                        got.read,
                    )
                    .await
                }
                Err(e) => Err(e),
            },
            None => Err("it isn't among the case's recordings any more".to_owned()),
        };
        out.push((one.clone(), got));
    }
    out
}

/// The import's steps: the footage, its preview, its words.
async fn pipeline(
    app: &Arc<App>,
    dir: &Path,
    id: &str,
    stop: &Arc<AtomicBool>,
) -> Result<Outcome, Failure> {
    let mut script = store::read(dir).map_err(|error| Failure::of(Kind::Person, error.message))?;
    say(app, id, "Reading the footage", 5);
    let kind = store::text(&script, "sourceKind").to_owned();
    let mut fetched: Vec<Fetched> = match kind.as_str() {
        "youtube" => {
            let url = store::text(&script, "sourceUrl").to_owned();
            if store::text(&script, "title") == YOUTUBE_DEFAULT {
                if let Ok(title) = super::sources::title(app, &url).await {
                    store::object(&mut script).insert("title".to_owned(), json!(title));
                    save(app, dir, &script)?;
                }
            }
            say(app, id, "Downloading the video", 10);
            let shown: Arc<dyn Fn(u32) + Send + Sync> = {
                let (app, id) = (Arc::clone(app), id.to_owned());
                Arc::new(move |percent| {
                    say(
                        &app,
                        &id,
                        &format!("Downloading the video · {percent}%"),
                        10 + percent / 2,
                    );
                })
            };
            let original = streamed::from_youtube(app, dir, &url, Some(shown))
                .await
                .map_err(Failure::new)?;
            let read = original
                .here
                .clone()
                .unwrap_or_else(|| PathBuf::from(&original.url));
            stopped(stop)?;
            let found = media::streams(&read).await.map_err(Failure::new)?;
            vec![Fetched {
                item: Item {
                    index: 0,
                    from: url.clone(),
                    title: store::text(&script, "title").to_owned(),
                    url,
                    ext: "mp4".to_owned(),
                    source: None,
                    size: None,
                },
                read,
                found,
                held: None,
            }]
        }
        "drive" | "compilation" => {
            let items = if kind == "drive" {
                drive_items(app, dir, &mut script).await?
            } else {
                read_reuses(app, dir, &mut script).await?;
                let items = compilation_items(app, dir, &script).await?;
                let named: Vec<_> = items
                    .iter()
                    .map(|item| (item.source, item.title.clone()))
                    .collect();
                super::ready::name(&mut script, &named);
                items
            };
            save(app, dir, &script)?;
            let sub = if kind == "drive" {
                "drive"
            } else {
                "compilation"
            };
            let count = items.len();
            say(app, id, "Checking there's room for it", 8);
            let tight = room(app, dir, sub, &items).await?;
            if tight {
                diag::info(
                    "script",
                    &format!(
                        "{}: this disk can't hold its {count} recordings at once, so each is let go once its preview is made",
                        super::cloud::named(id, store::text(&script, "title"))
                    ),
                );
            }
            say(
                app,
                id,
                &format!(
                    "Downloading {count} recording{}",
                    if count == 1 { "" } else { "s" }
                ),
                10,
            );
            let done = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let results: Vec<(Item, Result<Fetched, String>)> = futures_util::stream::iter(items)
                .map(|item| {
                    let (app, done) = (Arc::clone(app), Arc::clone(&done));
                    async move {
                        let got = match kept_piece(dir, &item) {
                            Some(kept) => Ok(kept),
                            None => match fetch_item(&app, dir, id, sub, &item, !tight).await {
                                Ok(one) if tight => piece_now(dir, one, stop).await,
                                got => got,
                            },
                        };
                        let finished = done.fetch_add(1, Ordering::AcqRel) + 1;
                        say(
                            &app,
                            id,
                            &format!("Downloading recordings · {finished} of {count}"),
                            10 + u32::try_from(finished * 40 / count.max(1)).unwrap_or(40),
                        );
                        (item, got)
                    }
                })
                .buffered(DOWNLOADS)
                .collect()
                .await;
            stopped(stop)?;
            // The disk filled underneath it (something else took the room): wait for room and carry on from what came,
            // never go on without footage that's only short of space.
            if let Some(error) = results.iter().find_map(|(_, got)| {
                got.as_ref()
                    .err()
                    .filter(|error| crate::export_bar::out_of_space(error))
            }) {
                diag::warn(
                    "script",
                    &format!(
                        "{}: the disk filled while its footage came down: {error}",
                        super::cloud::named(id, store::text(&script, "title"))
                    ),
                );
                let left: Vec<(u64, u64)> = results
                    .iter()
                    .filter(|(_, got)| got.is_err())
                    .filter_map(|(item, _)| item.size.map(|size| (size, size)))
                    .collect();
                return Err(Failure::no_room(needs(&left).tight));
            }
            let mut came: Vec<Fetched> = Vec::new();
            let mut missing: Vec<Value> = Vec::new();
            for (item, got) in results {
                match got {
                    Ok(fetched) => came.push(fetched),
                    Err(error) => {
                        diag::error(
                            "script",
                            &format!(
                                "{}: {} didn't come through: {error}",
                                super::cloud::named(id, store::text(&script, "title")),
                                item.title
                            ),
                        );
                        let which = if kind == "drive" {
                            item.from.trim_start_matches("drive:").to_owned()
                        } else {
                            item.index.to_string()
                        };
                        missing.push(json!({"id": which, "title": item.title, "error": error, "source": item.source}));
                    }
                }
            }
            // Each one's tries carried from the run before: writing waits only through their quick tries (missing.rs).
            let before: Vec<Value> = script
                .get("missing")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let missing = super::missing::carried(&before, missing, now_ms());
            let one_case = kind == "compilation" && script.get("compilation") != Some(&json!(true));
            let first_error = missing
                .first()
                .map(|one| {
                    format!(
                        "{}: {}",
                        store::text(one, "title"),
                        store::text(one, "error")
                    )
                })
                .unwrap_or_default();
            if came.is_empty() {
                // A completed Drive download stays in the case folder. Reading the
                // same broken files again cannot fix them. Do keep trying when even
                // one transfer or remote reader could recover on the next attempt.
                let unreadable = kind == "drive"
                    && !missing.is_empty()
                    && missing.iter().all(|item| {
                        let why = store::text(item, "error").to_ascii_lowercase();
                        why.contains("invalid data found when processing input")
                            || why.contains("moov atom not found")
                            || why == "no length, picture or sound could be read from it"
                    });
                let message = format!("None of the recordings came through. {first_error}");
                return Err(if unreadable {
                    Failure::of(
                        Kind::Person,
                        format!("{message}. Check the recordings and import a readable copy."),
                    )
                } else {
                    Failure::new(message)
                });
            }
            if one_case && came.len() < 2 {
                return Err(Failure::new(format!(
                    "A case across videos needs at least two of them. {first_error}"
                )));
            }
            store::object(&mut script).insert("missing".to_owned(), json!(missing));
            came
        }
        "file" => {
            let path = PathBuf::from(store::text(&script, "originalPath"));
            if !path.is_file() {
                return Err(Failure::of(
                    Kind::Person,
                    format!(
                        "The video is no longer at {}. Put it back, then retry.",
                        path.display()
                    ),
                ));
            }
            let found = media::streams(&path).await.map_err(|_| {
                Failure::of(Kind::Person, "This file can't be read as video or audio.")
            })?;
            vec![Fetched {
                item: Item {
                    index: 0,
                    from: String::new(),
                    title: store::text(&script, "title").to_owned(),
                    url: String::new(),
                    ext: extension(&path.to_string_lossy()),
                    source: None,
                    size: None,
                },
                read: path,
                found,
                held: None,
            }]
        }
        other => {
            return Err(Failure::of(
                Kind::Person,
                format!("A {other} script has no footage to import."),
            ))
        }
    };
    stopped(stop)?;
    for recording in &mut fetched {
        stopped(stop)?;
        let claimed = recording.found.duration_ms;
        let held = match recording.held {
            Some(held) => held,
            None => media::playable_ms(&recording.read, claimed).await,
        };
        if held < claimed {
            super::missing::add_note(
                &mut script,
                &format!(
                    "{} ends at {} instead of {}. Only the playable footage was imported.",
                    recording.item.title,
                    clock_of(held as u64),
                    clock_of(claimed as u64)
                ),
            );
            recording.found.duration_ms = held;
        }
    }
    // Its length and sound.
    let total: f64 = fetched.iter().map(|one| one.found.duration_ms).sum();
    if total <= 0.0 {
        return Err(Failure::of(
            Kind::Person,
            "This file has no length to play.",
        ));
    }
    let any_sound = fetched.iter().any(|one| one.found.audio);
    if fetched
        .iter()
        .all(|one| !one.found.video && !one.found.audio)
    {
        return Err(Failure::of(
            Kind::Person,
            "That video has no picture or sound.",
        ));
    }
    let no_speech = store::truthy(script.get("noSpeech"));
    if !any_sound && !no_speech {
        return pause(app, dir, id, script, "This video has no sound, so there is nothing to transcribe. Open it without a transcript to cut it by time, or cancel.", "no_audio");
    }
    // The preview.
    say(app, id, "Making the preview", 55);
    let proxy = store::proxy_path(dir);
    let partial = proxy.with_file_name(format!(
        ".proxy-making-{}.mp4",
        crate::transcribe::uuid()
            .chars()
            .take(8)
            .collect::<String>()
    ));
    let joined = fetched.len() > 1
        || script
            .get("missing")
            .and_then(Value::as_array)
            .is_some_and(|list| !list.is_empty());
    let mut parts: Vec<Value> = Vec::new();
    let mut pieces: Vec<PathBuf> = Vec::new();
    let made = if joined {
        let mut at = 0.0;
        let mut made: Result<(), String> = Ok(());
        for (step, one) in fetched.iter().enumerate() {
            stopped(stop)?;
            let piece = piece_of(dir, one.item.index);
            if !media::readable(&piece).await {
                say(
                    app,
                    id,
                    &format!("Making the preview · {} of {}", step + 1, fetched.len()),
                    55 + u32::try_from(step * 15 / fetched.len()).unwrap_or(15),
                );
                let making = piece.with_extension("partial.mp4");
                let encoded =
                    media::encode_piece(&one.read, &making, &one.found, Some(Arc::clone(stop)))
                        .await;
                if encoded.is_ok() {
                    let _ = std::fs::rename(&making, &piece);
                }
                let _ = std::fs::remove_file(&making);
                if let Err(error) = encoded {
                    made = Err(error);
                    break;
                }
            }
            let held = media::streams(&piece)
                .await
                .map_or(one.found.duration_ms, |found| found.duration_ms);
            let mut part = json!({"title": one.item.title, "startMs": at, "durationMs": held, "audio": !one.found.video});
            if !one.item.url.is_empty() {
                store::object(&mut part).insert("url".to_owned(), json!(one.item.url));
            }
            if let Some(source) = one.item.source {
                store::object(&mut part).insert("source".to_owned(), json!(source));
            }
            parts.push(part);
            pieces.push(piece);
            at += held;
        }
        match made {
            Ok(()) => media::join_pieces(&pieces, &partial, at, Some(Arc::clone(stop))).await,
            Err(error) => Err(error),
        }
    } else {
        let one = fetched
            .first()
            .ok_or_else(|| Failure::new("No footage came through."))?;
        media::encode_proxy(
            &one.read,
            &partial,
            one.found.duration_ms,
            Some(Arc::clone(stop)),
        )
        .await
    };
    if made.is_ok() {
        std::fs::rename(&partial, &proxy).map_err(|error| Failure::new(error.to_string()))?;
    }
    let _ = std::fs::remove_file(&partial);
    made.map_err(Failure::new)?;
    stopped(stop)?;
    let duration = media::streams(&proxy)
        .await
        .map_or(total, |made| made.duration_ms);
    // Use the joined preview clock for both the timeline and silence trimming.
    let peaks = media::peaks(proxy.to_string_lossy().into_owned(), Some(Arc::clone(stop)))
        .await
        .unwrap_or_default();
    stopped(stop)?;
    if !peaks.is_empty() {
        let _ = super::tidy::keep_peaks(dir, &peaks);
    } else {
        let _ = std::fs::remove_file(dir.join("peaks.bin"));
    }
    let overview = super::tidy::overview(&peaks, 800);
    super::casefiles::read(app, dir, &script, stop).await;
    stopped(stop)?;
    // Its words, recording by recording on the joined clock.
    let mut words: Vec<Value> = Vec::new();
    let mut rough = false;
    let mut captioned = false;
    let mut exact = speech::Spans::default();
    if !no_speech {
        if joined {
            store::object(&mut script).insert("parts".into(), json!(parts));
        }
        say(app, id, "Transcribing", 75);
        let heard_from: Vec<(PathBuf, f64, f64, String)> = if joined {
            parts
                .iter()
                .zip(pieces.iter())
                .enumerate()
                .map(|(at, (part, piece))| {
                    (
                        piece.clone(),
                        part.get("startMs").and_then(Value::as_f64).unwrap_or(0.0),
                        part.get("durationMs")
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0),
                        format!("part-{:02}", at + 1),
                    )
                })
                .collect()
        } else {
            vec![(proxy.clone(), 0.0, duration, "whole".to_owned())]
        };
        let count = heard_from.len();
        for (step, (file, offset, length, key)) in heard_from.into_iter().enumerate() {
            stopped(stop)?;
            if count > 1 {
                say(
                    app,
                    id,
                    &format!("Transcribing · {} of {count}", step + 1),
                    75 + u32::try_from(step * 20 / count).unwrap_or(20),
                );
            }
            let folder = dir.join("transcript").join(&key);
            let url = fetched.get(step).map_or("", |one| one.item.url.as_str());
            let owner = Arc::downgrade(app);
            let script_id = id.to_owned();
            let progress: speech::Progress = Arc::new(move |said| {
                if let (Some(app), Some(stage)) = (owner.upgrade(), speech::apple_stage(said)) {
                    let percent = 75 + u32::try_from(step * 20 / count).unwrap_or(20);
                    say(&app, &script_id, &stage, percent);
                }
            });
            let heard =
                speech::first_words(app, &file, &folder, url, length, (dir, &script), progress)
                    .await
                    .map_err(Failure::new)?;
            captioned |= heard.model == crate::ideas::youtube::MODEL;
            if heard.heard.is_none() && heard.model.starts_with("scribe") && !heard.words.is_empty()
            {
                exact.whole(&heard, offset, length);
            } else {
                exact.include(&heard, offset);
            }
            rough |= heard.heard.is_some()
                || captioned
                || heard.words.is_empty()
                || heard.model == speech::MODEL;
            for word in &heard.words {
                words.push(json!({
                    "id": format!("w{:05}", words.len()),
                    "text": word.text,
                    "startMs": (offset + word.start * 1000.0).round(),
                    "endMs": (offset + word.end * 1000.0).round(),
                    "speaker": if joined {
                        word.speaker.as_ref().map(|name|format!("{}:{name}",step+1))
                    } else {word.speaker.clone()},
                }));
            }
        }
        stopped(stop)?;
        if words.is_empty() {
            return pause(app, dir, id, script, "Speech to text heard no words in this footage. Open it without a transcript to cut it by time, or cancel.", "no_words");
        }
    }
    let original_path = if joined {
        proxy.to_string_lossy().into_owned()
    } else {
        fetched
            .first()
            .map(|one| {
                if one.read.is_file() {
                    one.read.to_string_lossy().into_owned()
                } else {
                    proxy.to_string_lossy().into_owned()
                }
            })
            .unwrap_or_default()
    };
    let title = store::text(&script, "title").to_owned();
    let missing = script.get("missing").cloned();
    let count = words.len();
    if count > 0 {
        let fields = store::object(&mut script);
        fields.insert("words".into(), Value::Array(words));
        fields.insert("parts".into(), json!(parts));
        if rough {
            say(app, id, "Reading who says each line", 96);
            super::turns::read_turns(app, dir, &mut script, &|_, _| {}).await;
        } else {
            super::turns::fix_spills(app, dir, &mut script, None).await;
        }
        stopped(stop)?;
    }
    let checked = script;
    app.script
        .update(
            dir,
            |script| {
                let fields = store::object(script);
                fields.insert("title".to_owned(), json!(title));
                fields.insert("status".to_owned(), json!("ready"));
                fields.remove("stage");
                fields.insert("progress".to_owned(), json!(100));
                fields.insert("error".to_owned(), Value::Null);
                fields.insert("durationMs".to_owned(), json!(duration));
                fields.insert("overview".to_owned(), json!(overview));
                fields.insert("originalPath".to_owned(), json!(original_path));
                fields.insert(
                    "words".into(),
                    if no_speech {
                        json!([])
                    } else {
                        checked.get("words").cloned().unwrap_or_else(|| json!([]))
                    },
                );
                for key in ["speakers", "suspects", "notes"] {
                    if let Some(value) = checked.get(key) {
                        fields.insert(key.into(), value.clone());
                    }
                }
                fields.insert(
                    "clips".to_owned(),
                    json!([{"id": crate::transcribe::uuid(), "startMs": 0, "endMs": duration}]),
                );
                if joined {
                    fields.insert("parts".to_owned(), json!(parts));
                }
                if let Some(missing) =
                    missing.filter(|one| one.as_array().is_some_and(|all| !all.is_empty()))
                {
                    fields.insert("missing".to_owned(), missing);
                } else {
                    fields.remove("missing");
                }
                fields.remove("exact");
                fields.remove("exactKeyterms");
                if rough {
                    exact.save(fields);
                }
                if captioned {
                    fields.insert("captions".to_owned(), json!(true));
                } else {
                    fields.remove("captions");
                }
                if rough {
                    fields.insert("rough".to_owned(), json!(true));
                } else {
                    fields.remove("rough");
                }
            },
            false,
        )
        .map_err(|error| Failure::new(error.message))?;
    say(app, id, "Ready", 100);
    diag::info(
        "script",
        &format!(
            "{}: imported ({count} words{})",
            super::cloud::named(id, &title),
            if joined {
                format!(", {} recordings joined", parts.len())
            } else {
                String::new()
            }
        ),
    );
    // The preview goes to the cloud beside the rounds; joined pieces aren't needed once it's whole.
    if joined {
        let _ = std::fs::remove_dir_all(dir.join("pieces"));
    }
    super::cloud::send_now(app, &super::data_of(app), id, "proxy.mp4");
    Ok(Outcome::Ready)
}

/// A compilation's reused cases read (reuse.rs) and kept on the script: what their transitions are written from.
async fn read_reuses(app: &App, dir: &Path, script: &mut Value) -> Result<(), Failure> {
    if !super::reuse::read_all(app, script)
        .await
        .map_err(Failure::new)?
    {
        return Ok(());
    }
    let reuses = script.get("reuses").cloned();
    app.script
        .update(
            dir,
            |kept| {
                store::object(kept).insert("reuses".to_owned(), json!(reuses));
            },
            true,
        )
        .map(|_| ())
        .map_err(|error| Failure::new(error.message))
}

/// Saves what the import learned so far (a title, the recordings missing).
fn save(app: &App, dir: &Path, script: &Value) -> Result<(), Failure> {
    let title = store::text(script, "title").to_owned();
    app.script
        .update(
            dir,
            |kept| {
                store::object(kept).insert("title".to_owned(), json!(title));
            },
            true,
        )
        .map(|_| ())
        .map_err(|error| Failure::new(error.message))
}

/// Saves a question and ends the import without failing it.
fn pause(
    app: &App,
    dir: &Path,
    id: &str,
    script: Value,
    summary: &str,
    reason: &str,
) -> Result<Outcome, Failure> {
    let title = store::text(&script, "title").to_owned();
    app.script
        .update(
            dir,
            |kept| {
                let fields = store::object(kept);
                fields.insert("title".to_owned(), json!(title));
                fields.insert("status".to_owned(), json!("needs_choice"));
                fields.insert("stage".to_owned(), json!("waiting"));
                fields.insert("error".to_owned(), Value::Null);
                fields.insert(
                    "decision".to_owned(),
                    json!({"kind": "no_speech", "summary": summary, "reason": reason}),
                );
            },
            true,
        )
        .map_err(|error| Failure::new(error.message))?;
    say(app, id, "Waiting for your choice.", 100);
    Ok(Outcome::Paused)
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn a_compilations_lines_keep_each_source_once() {
        let given = vec![
            "https://drive.google.com/drive/folders/1AbCdEfGhIjKlMnOp?usp=sharing".to_owned(),
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_owned(),
            "https://drive.google.com/drive/folders/1AbCdEfGhIjKlMnOp".to_owned(),
            "https://youtu.be/dQw4w9WgXcQ".to_owned(),
        ];
        let lines = lines_for(&given, false, 0).unwrap();
        assert_eq!(lines.urls.len(), 2, "{lines:?}");
        assert_eq!(lines.dropped.len(), 2);
        // One link is a compilation beside a case named without its own.
        let alone = ["https://youtu.be/aaaaaaaaaaa".to_owned()];
        assert!(lines_for(&alone, false, 0).is_err());
        assert_eq!(lines_for(&alone, false, 1).unwrap().urls.len(), 1);
        assert!(lines_for(&["https://example.com/v".to_owned()], false, 0)
            .unwrap_err()
            .starts_with("Unsupported compilation source"));
    }

    #[test]
    fn a_folder_bigger_than_the_disk_needs_only_a_few_recordings_at_once() {
        const GB: u64 = 1_000_000_000;
        let ten: Vec<(u64, u64)> = (0..10).map(|_| (5 * GB, 5 * GB)).collect();
        // Every piece and the preview joined from them, and 1 GB over, either way.
        let made = 10 * 2 * GB + GB;
        assert_eq!(
            needs(&ten),
            Needs {
                whole: 50 * GB + made,
                tight: 15 * GB + made
            }
        );
        // The biggest are what could be here together; one already down costs nothing more.
        let few = [(0, 20 * GB), (GB, GB), (3 * GB, 3 * GB), (2 * GB, 2 * GB)];
        let Needs { whole, tight } = needs(&few);
        assert_eq!(whole, tight);
        assert_eq!(needs(&[]).whole, GB);
    }

    #[test]
    fn a_recording_let_go_is_known_by_its_piece() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path();
        let item = Item {
            index: 3,
            from: "drive:abc".to_owned(),
            title: "Dashcam".to_owned(),
            url: String::new(),
            ext: "mp4".to_owned(),
            source: None,
            size: Some(9),
        };
        std::fs::create_dir_all(dir.join("pieces")).unwrap();
        let piece = piece_of(dir, 3);
        std::fs::write(&piece, b"piece").unwrap();
        assert!(kept_piece(dir, &item).is_none() && !kept_any(dir));
        let kept = json!({"from": "drive:abc", "video": false, "audio": true, "durationMs": 900.0, "heldMs": 800.0});
        std::fs::write(piece.with_extension("json"), kept.to_string()).unwrap();
        assert!(kept_any(dir));
        let found = kept_piece(dir, &item).unwrap();
        assert_eq!((found.found.video, found.found.audio), (false, true));
        assert_eq!((found.found.duration_ms, found.held), (900.0, Some(800.0)));
        // Its link was replaced since: it's fetched.
        let other = Item {
            from: "drive:xyz".to_owned(),
            ..item
        };
        assert!(kept_piece(dir, &other).is_none());
    }

    #[test]
    fn its_place_in_line_is_said() {
        assert_eq!(ordinal(1), "1st");
        assert_eq!(ordinal(2), "2nd");
        assert_eq!(ordinal(3), "3rd");
        assert_eq!(ordinal(11), "11th");
        assert_eq!(ordinal(22), "22nd");
        assert!(queued_line(2).contains("2nd in line"));
    }
}
