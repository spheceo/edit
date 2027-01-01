//! Footage added to a script after its import (script/links.ts): what a message to it brings, and the YouTube videos the
//! footage search chose (finder.rs).
//!
//! - **What a message brings** (`add_footage`): a YouTube video, a Drive file, every recording of a Drive folder, the
//!   video on any other page (an article with none stays the message's words), or a file attached to it (uploaded to the
//!   script first, work.rs). The chat says what couldn't come and the rest go on; then Claude builds or revises on the
//!   message, told which recordings are new, so the footage goes where and how the producer asked.
//! - **How each comes** (`prepare`): three at a time, a YouTube video as an import's does (Edit's originals,
//!   streamed.rs: one the cloud has already is read from there), the rest into the script's `.added/` or Edit's footage
//!   folder; made into a piece of the preview (media.rs `encode_piece`: one frame size, so it joins without encoding the
//!   rest again) and heard whole. A message's is heard by Scribe at once, with the case's names (it's one piece, wanted
//!   now), and said to be heard exactly (`exact`); the search's by Apple's on device, else Scribe (speech.rs). An
//!   attached file, or a page's, has its original shared with Edit so Start the edit finds it (`share_original`).
//! - **How they go in** (`join_on`): after the footage already there in one new copy of the preview, each a recording of
//!   its own (`parts`, after Recording 1 when the script had one recording), its words on the joined clock after
//!   everything already said, each voice its recording's own ("3:speaker_0") and then named (naming.rs), the sound's
//!   peaks and waveform (`overview`) with them. The footage already there keeps every time, and a script not written yet
//!   keeps its one clip across the whole footage.
//!
//! A recording already in the script (its link or upload among its recordings', or the script's own link) is never added
//! again, so a restart after it went in adds nothing twice. A link the script was started from whose footage never came
//! in isn't in it: a message that gives it again, or asks for the missing footage (`wanted_again`), brings it in (#326); what's made on the way (`.added/segments/`, the hearing under
//! `transcript/added-<key>/`) is kept until it's in, so a restart neither makes nor hears it again.

use crate::fields::{Fields as _, WriteFields as _};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::StreamExt;
use regex::Regex;
use serde_json::{json, Value};

use super::jobs::{Job, Outcome};
use super::scripting::{self, Message, Revision};
use super::{media, speech, store, streamed, tidy, work};
use crate::links::Link;
use crate::transcribe::Transcript;
use crate::{diag, App, ResultMessage};

/// Where the work in progress is kept, in the script's folder: a dot folder, so never synced.
const WORK: &str = ".added";
/// Videos brought in at once.
const LANES: usize = 3;

/// A video to add: its link, and its title and length as the search found them.
#[derive(Clone, Debug)]
pub struct Video {
    pub url: String,
    pub title: String,
}

/// A video in the script: the recording it is (1 for Recording 1), its title and length.
#[derive(Clone, Debug, PartialEq)]
pub struct Added {
    pub number: usize,
    pub title: String,
    pub duration_ms: f64,
}

/// What a recording is known by, so the same one is never added twice: `youtube:<id>`, `drive:<id>`, else its link.
pub fn key_of(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    if let Some(id) = super::sources::video_id(url) {
        return Some(format!("youtube:{id}"));
    }
    if let Ok((_, id)) = super::imports::drive_of(url) {
        return Some(format!("drive:{id}"));
    }
    Some(url.to_owned())
}

/// What one of the script's recordings is known by: the upload it came as, else its link.
fn part_key(part: &Value) -> Option<String> {
    match part.text("upload") {
        "" => key_of(part.text("url")),
        upload => Some(format!("upload:{upload}")),
    }
}

/// What a script has already, each by its key: its recordings' links and uploads, and the links it was started from,
/// but for those whose footage never came in.
pub fn keys_in(script: &Value) -> HashSet<String> {
    let mut keys: HashSet<String> = store::parts(script).iter().filter_map(part_key).collect();
    let absent: HashSet<String> = super::ready::absent(script)
        .iter()
        .filter_map(|input| key_of(input.text("url")))
        .collect();
    keys.extend(
        script
            .text("sourceUrl")
            .split('\n')
            .filter_map(key_of)
            .filter(|key| !absent.contains(key)),
    );
    keys
}

/// The links whose footage never came in, when a message asks for it without giving them ("import the missing video"),
/// but for what the producer went on without.
pub fn wanted_again(script: &Value, text: &str) -> Vec<String> {
    let asks = crate::re!(
        r"(?i)\b(?:re-?)?(?:import|download|fetch)(?:ed|ing)?\b|\bbring(?:ing)?\b.{0,20}\bin\b|\bretry\b|\bdidn.t come in\b|\bmissing\b.{0,40}\b(?:footage|clips?|videos?|recordings?|cases?)\b|\b(?:footage|clips?|videos?|recordings?|cases?)\b.{0,40}\bmissing\b"
    );
    if !crate::patterns::matches(asks, text) {
        return Vec::new();
    }
    let absent = super::ready::absent(script);
    let inputs = absent.iter().filter(|input| !input.is_true("left"));
    let mut urls: Vec<String> = Vec::new();
    for one in script.items("missing").iter().chain(inputs) {
        let url = one.text("url").to_owned();
        if !url.is_empty() && !urls.contains(&url) {
            urls.push(url);
        }
    }
    urls
}

// ------------------------------------------------------------------------------------------- what a message brings

/// Whether a message gives its links as a reference ("take a look at these for reference") and says nothing of adding
/// them: only then are they not footage.
fn for_reference(text: &str) -> bool {
    let given = crate::re!(
        r"(?i)\b(?:(?:use|using|take|treat)\s+(?:\w+\s+){0,3})?(?:for|as)\s+(?:an?\s+|your\s+|our\s+|some\s+)?(?:references?|inspiration|inspo|examples?|comparison)\b|\breferences?\s*:"
    );
    let adds = crate::re!(
        r"(?i)\b(?:add|adding|use|using|include|insert|import|bring|put|place|download|footage|clips?|recordings?|bodycam|interrogation)\b"
    );
    // The words alone: a link's own never count.
    let words = crate::patterns::replaced(crate::re!(r"https?://\S+"), text, " ");
    crate::patterns::matches(given, &words)
        && !crate::patterns::matches(adds, &crate::patterns::replaced(given, &words, " "))
}

/// The footage links in a message, each once: a Drive folder is all its recordings; a Doc isn't footage, nor are Edit's
/// own links (a script, a review), a Trello card or a YouTube channel. Any other page may have a video on it, and is left
/// as words when it hasn't (`not_footage`). Links given only to look at (`for_reference`) are Claude's to open.
pub fn footage_links(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if for_reference(text) {
        return out;
    }
    let text = super::imports::secure(text);
    let links = Regex::new(r#"https?://[^\s<>"'\]]+"#).ok();
    for raw in links.iter().flat_map(|links| links.find_iter(&text)) {
        let trimmed = raw
            .as_str()
            .trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']']);
        let url = match super::imports::drive_of(trimmed) {
            Ok((true, _)) => trimmed.to_owned(),
            _ => match crate::links::link_of(trimmed) {
                Ok(link) => link.url().to_owned(),
                Err(_) => continue,
            },
        };
        let host = host_of(&url);
        let ours = ["localhost", "127.0.0.1"].contains(&host.as_str())
            || [".ts.net", "spheceo.com", "trello.com"]
                .iter()
                .any(|end| host.ends_with(end));
        if !ours && !out.contains(&url) {
            out.push(url);
        }
    }
    out
}

fn host_of(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_lowercase))
        .unwrap_or_default()
}

/// A recording's title from the file it came down as: "Bodycam 4 [abc].mp4" is "Bodycam 4".
fn title_of(name: &str) -> String {
    let stem = match name.rsplit_once('.') {
        Some((stem, end))
            if (2..=4).contains(&end.len())
                && end.chars().all(|char| char.is_ascii_alphanumeric()) =>
        {
            stem
        }
        _ => name,
    };
    let bare = match stem.trim_end().rsplit_once('[') {
        Some((before, id)) if id.ends_with(']') && !before.trim().is_empty() => before,
        _ => stem,
    };
    match bare.trim() {
        "" => "Added footage".to_owned(),
        title => title.to_owned(),
    }
}

/// How a recording comes here.
#[derive(Clone, Debug)]
enum From {
    YouTube,
    /// A Drive file, by its id, and its name there.
    Drive(String, String),
    /// Any other page: one with no video on it is an article, left as the message's words.
    Page(Link),
    /// A file attached to the message, where it waits.
    File(PathBuf),
    /// In the script already (its attached file was let go as it went in).
    Here,
    Recovered(PathBuf),
}

/// One recording to add: how it's known, and how it comes.
#[derive(Clone, Debug)]
struct Piece {
    key: String,
    /// Its link, kept as the part's: what its timestamps link to and where Start the edit finds it.
    url: Option<String>,
    /// An attached file's upload id.
    upload: Option<String>,
    /// None until its file says.
    title: Option<String>,
    from: From,
    /// Heard by Scribe at once, the case's names listened for.
    exact: bool,
    /// The compilation's reused case this is the video of (reuse.rs), by its link.
    reuse: Option<String>,
    /// The input of the script's brief it was imported as, when it's one of its own coming late.
    source: Option<u64>,
}

/// A compilation's reused case to bring in: its link, where its video is, and its title.
pub struct Reused {
    pub url: String,
    pub footage: String,
    pub title: String,
}

impl Piece {
    fn named(&self) -> String {
        match (&self.title, &self.url) {
            (Some(title), _) => title.clone(),
            (None, Some(url)) => host_of(url).trim_start_matches("www.").to_owned(),
            (None, None) => "Linked video".to_owned(),
        }
    }
}

/// A link's recordings: one for a video, every one for a Drive folder; or why it can't be added.
async fn pieces_of(app: &App, url: &str) -> Result<Vec<Piece>, String> {
    let piece = |key: String, url: String, title: Option<String>, from: From| Piece {
        key,
        url: Some(url),
        upload: None,
        title,
        from,
        exact: true,
        reuse: None,
        source: None,
    };
    if super::imports::drive_of(url).is_ok() {
        let (_, listed) = super::imports::drive_recordings(app, url).await?;
        crate::reject_if(listed.is_empty(), "no recordings are in that folder")?;
        return Ok(listed
            .into_iter()
            .map(|one| {
                let link = format!("https://drive.google.com/file/d/{}/view", one.id);
                let title = Some(title_of(&one.name));
                piece(
                    format!("drive:{}", one.id),
                    link,
                    title,
                    From::Drive(one.id, one.name),
                )
            })
            .collect());
    }
    let key = key_of(url).ok_or("that isn't a link")?;
    Ok(vec![match crate::links::link_of(url)? {
        Link::YouTube { url, .. } => {
            // Its title now, so the chat's steps name it; one YouTube won't say comes with the download.
            let title = super::sources::title(app, &url).await.ok();
            piece(key, url, title, From::YouTube)
        }
        link => piece(key, url.to_owned(), None, From::Page(link)),
    }])
}

/// The file an upload waits as, when it's still here.
fn attached(dir: &Path, upload: &str) -> Option<PathBuf> {
    let folder = work::upload_folder(dir, upload)?;
    std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.is_file() && path.extension().is_none_or(|end| end != "uploading"))
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The names of the attached files, as the chat shows them on the message.
pub fn attached_names(dir: &Path, files: &[String]) -> Vec<String> {
    files
        .iter()
        .filter_map(|upload| attached(dir, upload))
        .map(|path| name_of(&path))
        .collect()
}

/// Refuses a message whose attached file isn't here (sent twice, or let go).
pub fn check_attached(dir: &Path, files: &[String]) -> Result<(), String> {
    if files.iter().all(|upload| attached(dir, upload).is_some()) {
        return Ok(());
    }
    Err("An attached file isn't on this computer any more. Attach it again.".to_owned())
}

/// A page whose link yt-dlp has no video for: an article, not footage.
fn not_footage(why: &str) -> bool {
    let why = why.to_lowercase();
    [
        "unsupported url",
        "no video formats",
        "no video could be found",
        "no media found",
    ]
    .iter()
    .any(|said| why.contains(said))
}

/// Starts adding the footage a message brings (`urls`, and its attached files), then the build or revision it asks for.
pub fn start(
    app: &Arc<App>,
    id: &str,
    asked: &Message,
    urls: Vec<String>,
    build: bool,
) -> Result<Value, String> {
    super::recovery::start(
        app,
        id,
        super::recovery::Task::Link {
            asked: asked.clone(),
            urls,
            build,
        },
    )
}

/// Adds the footage a message brings, its message in the chat already, then revises the script on its words (or builds
/// it). One that can't be had is said in the chat, and the rest go on.
pub async fn add_footage(
    app: &Arc<App>,
    job: &Job,
    id: &str,
    dir: &Path,
    asked: &Message,
    urls: &[String],
    build: bool,
) -> Outcome {
    let mut failed = Vec::new();
    // The message's answer, as a revision's failure is: nothing was revised.
    let brought = bring(app, job, id, dir, urls, &asked.files, &mut failed)
        .await
        .map_err(|error| scripting::failed(job, dir, error, None))?;
    let now = store::read(dir)?;
    let unit = if store::truthy(now.get("compilation")) {
        "Video"
    } else {
        "Recording"
    };
    let named: Vec<String> = brought
        .iter()
        .filter_map(|piece| {
            let (at, part) = place_of(&now, &piece.key)?;
            let from = match &piece.url {
                Some(url) => format!("the footage from {url}"),
                None => "the file attached to this message".to_owned(),
            };
            let title = part.text("title");
            Some(format!("{unit} {} (\"{title}\") is {from}", at + 1))
        })
        .collect();
    let mut notes = Vec::new();
    notes.extend(edit_formats::list_note!(named, "; ", "The footage this message brings is in the script now, its words heard: {}. Use it as asked."));
    if !failed.is_empty() {
        job.say(dir, &format!("{}.", failed.join(". ")), None, true);
        notes.push(format!("Footage that couldn't be added (the producer has been told): {}. Do what the rest of the message asks with the footage there is.", failed.join("; ")));
    }
    let request = asked.text.trim();
    if build {
        job.stage("Starting");
        let told = if notes.is_empty() {
            request.to_owned()
        } else {
            format!("{request}\n\n(Edit's note: {})", notes.join(" "))
        };
        let told = Message {
            text: told.trim().to_owned(),
            files: Vec::new(),
            ..asked.clone()
        };
        return scripting::build(app, job, id, dir, &told, None).await;
    }
    job.stage("Editing the script");
    let revision = Revision {
        request: if notes.is_empty() {
            request.to_owned()
        } else {
            format!("{request}\n\n({})", notes.join(" "))
        },
        focus: asked.focus.clone(),
        said: None,
        own: false,
    };
    super::recovery::checkpoint(
        job,
        &now,
        Some(super::recovery::Task::FollowUp {
            say: false,
            request: revision.request.clone(),
            focus: revision.focus.clone(),
        }),
    );
    scripting::revise(app, job, id, dir, &revision).await
}

/// The recording known by `key` in the script: its place and part. A reused case's is the compilation's, never this.
fn place_of<'a>(script: &'a Value, key: &str) -> Option<(usize, &'a Value)> {
    store::parts(script)
        .iter()
        .enumerate()
        .find(|(_, part)| part.get("reuse").is_none() && part_key(part).as_deref() == Some(key))
}

/// Every recording `urls` and `files` bring, in the script once this returns but those said in `failed`.
async fn bring(
    app: &Arc<App>,
    job: &Job,
    id: &str,
    dir: &Path,
    urls: &[String],
    files: &[String],
    failed: &mut Vec<String>,
) -> Result<Vec<Piece>, String> {
    let have = keys_in(&store::read(dir)?);
    let mut pieces = Vec::new();
    if !urls.is_empty() {
        job.stage("Looking at what was linked");
    }
    for url in urls {
        match scripting::or_stopped(job, pieces_of(app, url)).await? {
            Ok(found) => pieces.extend(found),
            Err(error) => failed.push(format!("{url} couldn't be added ({error})")),
        }
    }
    for upload in files {
        let key = format!("upload:{upload}");
        let from = match attached(dir, upload) {
            Some(path) => From::File(path),
            None if have.contains(&key) => From::Here,
            None => {
                failed.push("An attached file isn't on this computer any more, so it wasn't added (attach it again)".to_owned());
                continue;
            }
        };
        pieces.push(Piece {
            key,
            url: None,
            upload: Some(upload.clone()),
            title: match &from {
                From::File(path) => Some(title_of(&name_of(path))),
                _ => None,
            },
            from,
            exact: true,
            reuse: None,
            source: None,
        });
    }
    failed.extend(add_all(app, job, id, dir, &pieces).await?);
    Ok(pieces)
}

// -------------------------------------------------------------------------------------------- each recording, brought

/// One recording down, made into its piece and heard.
struct Ready {
    piece: Piece,
    title: String,
    segment: PathBuf,
    length_ms: f64,
    picture: bool,
    heard: Option<Transcript>,
    hearing: PathBuf,
    peaks: Vec<f32>,
    /// Its original in Edit's originals (`mediaSource`, `originalKey`), for one Edit can't fetch again by its link.
    shared: Option<(String, String)>,
    /// What's let go once it's in, with the cloud holding it.
    spent: Option<PathBuf>,
}

/// Refuses a recording this computer has no room to add: `size` still to come down, its piece of the preview, and the
/// preview copied with it on the end.
async fn check_room(app: &Arc<App>, dir: &Path, size: f64, ms: f64) -> Result<(), String> {
    let (owner, folder) = (Arc::clone(app), dir.to_owned());
    crate::blocking(move || recording_room(&owner, &folder, size, ms)).await?
}

fn recording_room(app: &App, dir: &Path, size: f64, ms: f64) -> Result<(), String> {
    // The preview's bytes a millisecond, and the piece kept beside the copy it's joined into.
    let pieces = if ms > 0.0 { ms * 125.0 } else { size / 5.0 };
    let base = std::fs::metadata(store::proxy_path(dir)).map_or(0.0, |meta| meta.len() as f64);
    let need = size + pieces * 2.0 + base + 1_000_000_000.0;
    crate::cache_cleanup::admit(
        app,
        dir,
        need.ceil() as u64,
        "Adding this footage",
        "try again",
    )
}

/// Where a recording's file is read from (a path here, or the cloud's address), and the name it came as.
struct Got {
    read: PathBuf,
    name: String,
    /// Its whole copy here, shared with Edit when its link can't fetch it again.
    here: Option<PathBuf>,
    spent: Option<PathBuf>,
}

async fn fetch(app: &Arc<App>, dir: &Path, piece: &Piece) -> Result<Got, String> {
    let whole = |path: PathBuf, name: String, spent: Option<PathBuf>| Got {
        read: path.clone(),
        name,
        here: Some(path),
        spent,
    };
    match &piece.from {
        From::YouTube => {
            let url = piece.url.as_deref().unwrap_or_default();
            let original = streamed::from_youtube(app, dir, url, None).await?;
            Ok(Got {
                read: original
                    .here
                    .unwrap_or_else(|| PathBuf::from(&original.url)),
                name: original.name,
                here: None,
                spent: None,
            })
        }
        From::Drive(file, name) => {
            let into = dir.join(WORK).join("drive");
            let saved = format!("{file}.{}", super::imports::extension(name));
            let path = crate::drive_import::download(app, &into, file, &saved, "", None).await?;
            Ok(Got {
                here: None,
                ..whole(path.clone(), name.clone(), Some(path))
            })
        }
        From::Page(link) => {
            let got = crate::links::fetch(app, link, None).await?;
            let spent = got.path.parent().map(Path::to_path_buf);
            let again = got.origin.is_some();
            let got = whole(got.path, got.name, spent);
            // A post's video is fetched again by its link, as Edit mode does.
            Ok(if again {
                Got { here: None, ..got }
            } else {
                got
            })
        }
        From::File(path) => Ok(whole(
            path.clone(),
            name_of(path),
            path.parent().map(Path::to_path_buf),
        )),
        From::Recovered(path) => Ok(Got {
            read: path.clone(),
            name: name_of(path),
            here: None,
            spent: None,
        }),
        From::Here => Err("it's in the script already".to_owned()),
    }
}

/// An original kept in Edit's originals by its content, for a recording Edit can't fetch again by its link: its source
/// and key. None with the cloud off.
async fn share_original(
    app: &Arc<App>,
    dir: &Path,
    path: &Path,
    name: &str,
) -> Result<Option<(String, String)>, String> {
    if !app.cloud.enabled() {
        return Ok(None);
    }
    let (hashing, file) = (Arc::clone(app), path.to_path_buf());
    let hex = crate::blocking(move || crate::cloud_media::sha256_file(&hashing, &file)).await??;
    let source = format!("sha256:{hex}");
    let size = tokio::fs::metadata(path).await.map_or(0, |meta| meta.len());
    let record = app
        .cloud
        .query("edit:getMedia", &json!({ "source": source }))
        .await?;
    let key = match record.text("originalKey") {
        "" => streamed::original_key(&source, name),
        key => key.to_owned(),
    };
    let put = |body: Value| async move {
        app.cloud
            .mutation("edit:putMedia", &body)
            .await
            .map_err(|failure| failure.message())
    };
    if !record.is_true("originalReady") {
        if record.is_null() {
            put(json!({ "source": source, "name": name, "originalKey": key, "size": size }))
                .await?;
        }
        app.cloud
            .upload_file(path, &key, None, None)
            .await
            .map_err(|error| error.message().to_owned())?;
        put(json!({ "source": source, "originalReady": true, "size": size })).await?;
    }
    streamed::keep_shared(dir, None, &source, &key);
    Ok(Some((source, key)))
}

fn slot_of(key: &str) -> String {
    key.chars()
        .map(|char| {
            if char.is_ascii_alphanumeric() || char == '-' || char == '_' {
                char
            } else {
                '_'
            }
        })
        .take(80)
        .collect()
}

async fn prepare(
    app: &Arc<App>,
    job: &Job,
    dir: &Path,
    piece: &Piece,
    names: &[String],
) -> Result<Ready, String> {
    job.check()?;
    check_room(app, dir, 0.0, 0.0).await?;
    job.check()?;
    job.stage(&format!("Downloading “{}”", piece.named()));
    let got = scripting::or_stopped(job, fetch(app, dir, piece)).await??;
    // Dec 18: a room check can now evict a confirmed recording. Hold it while preparing the piece.
    let _recording = crate::file_pins::pin([&got.read]);
    let title = piece.title.clone().unwrap_or_else(|| title_of(&got.name));
    let found = media::streams(&got.read)
        .await
        .map_err(|_| format!("{title} couldn't be read as video or sound"))?;
    if found.duration_ms <= 0.0 || (!found.video && !found.audio) {
        return Err(format!("{title} has no length, picture or sound"));
    }
    check_room(app, dir, 0.0, found.duration_ms).await?;
    job.check()?;
    let slot = slot_of(&piece.key);
    let segment = dir.join(WORK).join("segments").join(format!("{slot}.mp4"));
    if !media::readable(&segment).await {
        job.stage(&format!("Preparing “{title}”"));
        let making = segment.with_extension("making.mp4");
        let made = media::encode_piece(&got.read, &making, &found, Some(job.flag())).await;
        if made.is_ok() {
            std::fs::rename(&making, &segment).or_message()?;
        }
        let _ = std::fs::remove_file(&making);
        made?;
    }
    let length_ms = media::streams(&segment)
        .await
        .map_or(found.duration_ms, |made| made.duration_ms);
    job.check()?;
    if found.audio {
        job.stage(&format!("Transcribing “{title}”"));
    }
    let hearing = dir.join("transcript").join(format!("added-{slot}"));
    // Its sound's peaks read and its original shared while it's heard.
    let (heard, shared, peaks) = tokio::join!(
        async {
            if found.audio {
                hear(app, piece, &got.read, &segment, &hearing, length_ms, names)
                    .await
                    .map(Some)
            } else {
                Ok(None)
            }
        },
        async {
            match &got.here {
                Some(path) => share_original(app, dir, path, &got.name).await,
                None => Ok(None),
            }
        },
        media::peaks(segment.to_string_lossy().into_owned(), Some(job.flag())),
    );
    job.check()?;
    Ok(Ready {
        piece: piece.clone(),
        title,
        segment,
        length_ms,
        picture: found.video,
        heard: heard?,
        hearing,
        peaks: peaks.unwrap_or_default(),
        shared: shared?,
        spent: got.spent,
    })
}

/// A recording's words, kept in `hearing`: a message's by Scribe from the file itself, the search's as an import's are.
async fn hear(
    app: &Arc<App>,
    piece: &Piece,
    read: &Path,
    segment: &Path,
    hearing: &Path,
    length_ms: f64,
    names: &[String],
) -> Result<Transcript, String> {
    let target = hearing.join("transcript.json");
    if let Some(kept) = Transcript::read(&target) {
        return Ok(kept);
    }
    if !piece.exact {
        return speech::transcribe(app, segment, &target, length_ms, None).await;
    }
    // A file here is heard at its full quality; one in the cloud from its piece.
    let from = if read.is_file() { read } else { segment };
    crate::transcribe::transcribe_file(app, &from.to_string_lossy(), &target, names, false)
        .await
        .map_err(|error| error.message().to_owned())?;
    Transcript::read(&target).ok_or_else(|| "Scribe's transcript couldn't be read.".to_owned())
}

/// The highest `w<number>` id among the script's words, plus one.
fn next_word(words: &[Value]) -> usize {
    words
        .iter()
        .filter_map(|word| {
            word.text("id")
                .strip_prefix('w')
                .and_then(|digits| digits.parse::<usize>().ok())
        })
        .max()
        .map_or(words.len(), |most| (most + 1).max(words.len()))
}

/// Adds `videos` to script `id`'s footage after what's there, those already in left as they are. Each one in, by its
/// link, and why each that couldn't come didn't. Reads and writes files as it goes: its caller is a job's task.
pub async fn add_videos(
    app: &Arc<App>,
    job: &Job,
    id: &str,
    dir: &Path,
    videos: &[Video],
) -> Result<(HashMap<String, Added>, Vec<String>), String> {
    let pieces: Vec<Piece> = videos
        .iter()
        .filter_map(|video| {
            Some(Piece {
                key: key_of(&video.url)?,
                url: Some(video.url.clone()),
                upload: None,
                title: Some(video.title.clone()),
                from: From::YouTube,
                exact: false,
                reuse: None,
                source: None,
            })
        })
        .collect();
    let failed = add_all(app, job, id, dir, &pieces).await?;
    let script = store::read(dir)?;
    let found = pieces
        .iter()
        .filter_map(|piece| {
            let (at, part) = place_of(&script, &piece.key)?;
            let added = Added {
                number: at + 1,
                title: part.text("title").to_owned(),
                duration_ms: part.number_or_zero("durationMs"),
            };
            Some((piece.url.clone()?, added))
        })
        .collect();
    Ok((found, failed))
}

/// Brings a compilation's reused cases' videos in after its own footage, each part marked with its case (reuse.rs); why
/// each that couldn't come didn't. A Drive folder's recordings are each a part of their case.
pub async fn add_reused(
    app: &Arc<App>,
    job: &Job,
    id: &str,
    dir: &Path,
    cases: &[Reused],
) -> Result<Vec<String>, String> {
    let mut pieces = Vec::new();
    let mut failed = Vec::new();
    for case in cases {
        let found = match scripting::or_stopped(job, pieces_of(app, &case.footage)).await? {
            Ok(found) => found,
            Err(error) => {
                failed.push(format!("{} couldn't be added ({error})", case.title));
                continue;
            }
        };
        let several = found.len() > 1;
        pieces.extend(found.into_iter().map(|piece| Piece {
            // Its own, whatever footage of the compilation's it shares a link with.
            key: format!("reuse:{} {}", case.url, piece.key),
            title: Some(match &piece.title {
                Some(title) if several => format!("{} · {title}", case.title),
                _ => case.title.clone(),
            }),
            exact: false,
            reuse: Some(case.url.clone()),
            ..piece
        }));
    }
    failed.extend(add_all(app, job, id, dir, &pieces).await?);
    Ok(failed)
}

/// Each of `pieces` not in the script yet, brought here and joined on: why each that couldn't come didn't.
async fn add_all(
    app: &Arc<App>,
    job: &Job,
    id: &str,
    dir: &Path,
    pieces: &[Piece],
) -> Result<Vec<String>, String> {
    let script = store::read(dir)?;
    if store::truthy(script.get("commentary")) {
        return Err("A commentary takes its videos as sources: add them under Sources.".to_owned());
    }
    let have = keys_in(&script);
    let mut seen = HashSet::new();
    let wanted: Vec<Piece> = pieces
        .iter()
        .filter(|piece| !have.contains(&piece.key) && seen.insert(piece.key.clone()))
        .cloned()
        .collect();
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    // Joining onto the preview needs the file itself: back first when it was left to the cloud (it plays from there,
    // open or not: JJ, Dec 18), or made again when the cloud has none.
    if !store::proxy_path(dir).is_file() {
        job.stage("Bringing the preview back to add to it");
        super::storage::preview_here(app, &super::data_of(app), id, Some(job), true).await?;
        job.check()?;
    }
    let names = if wanted.iter().any(|piece| piece.exact) {
        let found = Some(super::research::shown(dir)).filter(|found| !found.is_null());
        scripting::or_stopped(job, super::names::of(app, dir, &script, found.as_ref())).await?
    } else {
        Vec::new()
    };
    let names = &names;
    let prepared: Vec<(Piece, Result<Ready, String>)> = futures_util::stream::iter(wanted)
        .map(|piece| async move {
            let got = prepare(app, job, dir, &piece, names).await;
            (piece, got)
        })
        .buffered(LANES)
        .collect()
        .await;
    job.check()?;
    let mut failed = Vec::new();
    let mut ready = Vec::new();
    for (piece, got) in prepared {
        match got {
            Ok(one) => ready.push(one),
            Err(error) => {
                let what = match (&piece.url, &piece.reuse) {
                    (Some(url), None) => url.clone(),
                    _ => piece.named(),
                };
                diag::warn!("script", "{id}: {what} wasn't added: {error}");
                // A page with no video on it was an article: it stays the message's words, as it was.
                if !(matches!(piece.from, From::Page(_)) && not_footage(&error)) {
                    failed.push(format!("{what} couldn't be added ({error})"));
                }
            }
        }
    }
    if ready.is_empty() {
        return Ok(failed);
    }
    let added = join_on(app, job, id, dir, &ready, names).await?;
    diag::info!("script", "{id}: added {}", added.join(", "));
    for one in &ready {
        let _ = std::fs::remove_file(&one.segment);
        let _ = std::fs::remove_dir_all(&one.hearing);
        // With the cloud on, its link or its shared original is what's kept.
        if let Some(spent) = one.spent.as_ref().filter(|_| app.cloud.enabled()) {
            let _ = if spent.is_dir() {
                std::fs::remove_dir_all(spent)
            } else {
                std::fs::remove_file(spent)
            };
        }
    }
    let _ = std::fs::remove_dir_all(dir.join(WORK).join("segments"));
    Ok(failed)
}

/// The sound's peaks with the new footage's after them, each 20 ms: what was kept, else read from the preview as it was.
async fn joined_peaks(dir: &Path, base: &Path, base_ms: f64, ready: &[Ready]) -> Vec<f32> {
    let mut peaks = match tidy::read_peaks(dir) {
        Some(kept) => kept,
        None => media::peaks(base.to_string_lossy().into_owned(), None)
            .await
            .unwrap_or_default(),
    };
    peaks.resize((base_ms / 20.0).max(0.0) as usize, 0.0);
    for one in ready {
        let from = peaks.len();
        peaks.extend_from_slice(&one.peaks);
        peaks.resize(from + (one.length_ms / 20.0).max(0.0) as usize, 0.0);
    }
    peaks
}

/// The videos joined after the footage in one new copy of the preview and saved into the script with their words.
async fn join_on(
    app: &Arc<App>,
    job: &Job,
    id: &str,
    dir: &Path,
    ready: &[Ready],
    names: &[String],
) -> Result<Vec<String>, String> {
    // Footage coming back into the preview (storage.rs `come_back`) waits for this, and this for it.
    let proxy = store::proxy_path(dir);
    let gate = app.ideas.downloads.gate(&proxy).lock_owned();
    let _preview = scripting::or_stopped(job, gate).await?;
    let before = store::read(dir)?;
    let what = match ready {
        [one] => format!("“{}”", one.title),
        _ => format!("{} recordings", ready.len()),
    };
    job.stage(&format!("Adding {what} to the footage"));
    // A case of several recordings plays a preview of pieces made alike already; one recording's is made one first.
    let base = if store::parts(&before).len() > 1 {
        proxy.clone()
    } else {
        let base = dir.join(WORK).join("base.mp4");
        if !media::readable(&base).await {
            let found = media::streams(&proxy).await?;
            let making = base.with_extension("making.mp4");
            let made = media::encode_piece(&proxy, &making, &found, Some(job.flag())).await;
            if made.is_ok() {
                std::fs::rename(&making, &base).or_message()?;
            }
            let _ = std::fs::remove_file(&making);
            made?;
        }
        base
    };
    let base_ms = media::streams(&base).await?.duration_ms;
    let mut pieces = vec![base.clone()];
    pieces.extend(ready.iter().map(|one| one.segment.clone()));
    let total: f64 = base_ms + ready.iter().map(|one| one.length_ms).sum::<f64>();
    let joined = dir.join(WORK).join("footage.mp4");
    media::join_pieces(&pieces, &joined, total, Some(job.flag())).await?;
    job.check()?;
    let duration = media::streams(&joined)
        .await
        .map_or(total, |made| made.duration_ms);
    let peaks = joined_peaks(dir, &base, base_ms, ready).await;
    // Into the script as it is now: only the footage and its words are this job's to write.
    let now = store::read(dir)?;
    let same = |field: &str| now.get(field) == before.get(field);
    if !same("revision")
        || !same("durationMs")
        || store::words(&now).len() != store::words(&before).len()
    {
        return Err("The script changed while the footage was coming in, so it wasn't added. Ask again (what came down is kept).".to_owned());
    }
    let first = store::parts(&before).len().max(1);
    let mut parts: Vec<Value> = store::parts(&before).to_vec();
    if parts.is_empty() {
        let mut part = json!({"title": before.text("title"), "startMs": 0, "durationMs": base_ms, "audio": false});
        let own = before.text("sourceUrl");
        if !own.is_empty() && !own.contains('\n') {
            store::object(&mut part).put("url", json!(own));
        }
        parts.push(part);
    }
    let mut words: Vec<Value> = store::words(&before).to_vec();
    let mut next = next_word(&words);
    let mut start = base_ms;
    let mut said = Vec::new();
    let mut exact: Vec<Value> = Vec::new();
    for (step, one) in ready.iter().enumerate() {
        let number = first + step + 1;
        let mut part = json!({"title": one.title, "startMs": start, "durationMs": one.length_ms, "audio": !one.picture});
        let fields = store::object(&mut part);
        for (field, value) in [
            ("url", &one.piece.url),
            ("upload", &one.piece.upload),
            ("reuse", &one.piece.reuse),
        ] {
            fields.put_some(field, value.as_ref());
        }
        if let Some((source, key)) = &one.shared {
            fields.put("mediaSource", json!(source));
            fields.put("originalKey", json!(key));
        }
        // The case of the brief it's footage of (ready.rs); a reused one is none of them.
        if one.piece.reuse.is_none() {
            let source = one
                .piece
                .source
                .or_else(|| super::ready::claim(&before, &parts, &part));
            if let Some(source) = source {
                store::object(&mut part).put("source", json!(source));
            }
        }
        parts.push(part);
        if one.piece.exact && one.heard.is_some() {
            exact.push(json!([start, start + one.length_ms]));
        }
        for word in one.heard.iter().flat_map(|heard| heard.words.iter()) {
            words.push(json!({
                "id": format!("w{next:05}"),
                "text": word.text,
                "startMs": (start + word.start * 1000.0).round(),
                "endMs": (start + word.end * 1000.0).round(),
                "speaker": word.speaker.as_ref().map(|speaker| format!("{number}:{speaker}")),
            }));
            next += 1;
        }
        said.push(format!(
            "{} as Recording {number} ({} s)",
            one.title,
            (one.length_ms / 1000.0).round()
        ));
        start += one.length_ms;
    }
    // Each hearing kept under its recording's name, so nothing hears it again.
    let transcripts = dir.join("transcript");
    if store::parts(&before).len() <= 1 {
        let whole = transcripts.join("whole");
        let first_key = transcripts.join("part-01");
        if whole.is_dir() && !first_key.exists() {
            let _ = copy_dir(&whole, &first_key);
        }
    }
    for (step, one) in ready.iter().enumerate() {
        let key = transcripts.join(format!("part-{:02}", first + step + 1));
        if one.heard.is_some() && one.hearing.is_dir() && !key.exists() {
            let _ = copy_dir(&one.hearing, &key);
        }
    }
    let prior = store::words(&before).len();
    let speakers = if words.len() > prior {
        let mut checked = before.clone();
        let fields = store::object(&mut checked);
        fields.put("words", Value::Array(words));
        fields.put("parts", json!(parts));
        job.stage("Reading who speaks in the new footage");
        scripting::or_stopped(job, super::turns::read_new(app, dir, &mut checked, prior)).await?;
        words = store::words(&checked).to_vec();
        checked.get("speakers").cloned()
    } else {
        None
    };
    // The script saves its new footage first, and only then does the new preview take the old one's place (the same
    // folder, so the same disk): a save refused (another computer holds the script) or failed leaves the preview as it
    // was, so asking again joins onto the same footage, never onto a preview that has the videos already.
    let written = store::written(&before);
    let original = proxy.to_string_lossy().into_owned();
    let gate = app.script.save_lock(dir);
    let held = gate.lock();
    job.check()?;
    let mut current = store::read(dir)?;
    if !store::same_recordings(&current, &before) {
        return Err(
            "The script changed before the joined footage could be saved. Ask again.".into(),
        );
    }

    let fields = store::object(&mut current);
    let came = parts.split_off(first);
    parts.extend(came.iter().cloned());
    fields.put("parts", Value::Array(parts));
    fields.put("words", Value::Array(words));
    fields.put("durationMs", json!(duration));
    fields.put("originalPath", json!(original));
    fields.put("overview", json!(tidy::overview(&peaks, 800)));
    fields.put_value("speakers", speakers.as_ref().cloned());
    if !exact.is_empty() {
        let mut spans = fields.items("exact").to_vec();
        if spans.is_empty() {
            fields.put("exactKeyterms", json!(names));
        }
        spans.append(&mut exact);
        fields.put("exact", Value::Array(spans));
    }
    // Not written yet: its one clip still spans the whole footage, as the import laid it out.
    if !written {
        fields.put(
            "clips",
            json!([{"id": crate::ids::uuid(), "startMs": 0, "endMs": duration}]),
        );
    }
    for part in &came {
        super::missing::arrived(&mut current, part);
    }

    job.check()?;
    let saved = app.script.save_locked(dir, &held, current, false)?;
    if let Err(error) = std::fs::rename(&joined, &proxy) {
        // The preview stayed as it was: so does the script's footage.
        let _ = app.script.update(
            dir,
            |script| {
                let fields = store::object(script);
                for field in [
                    "parts",
                    "words",
                    "durationMs",
                    "originalPath",
                    "clips",
                    "overview",
                    "speakers",
                    "exact",
                    "exactKeyterms",
                ] {
                    match before.get(field) {
                        Some(was) => fields.insert(field.to_owned(), was.clone()),
                        None => fields.remove(field),
                    };
                }
            },
            false,
        );
        return Err(format!(
            "The new preview couldn't take the old one's place: {error}"
        ));
    }
    super::recovery::checkpoint(job, &saved, None);
    let _ = tidy::keep_peaks(dir, &peaks);
    if base != proxy {
        let _ = std::fs::remove_file(&base);
    }
    super::cloud::send_now(app, &super::data_of(app), id, "proxy.mp4");
    Ok(said)
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            copy_dir(&path, &to.join(entry.file_name()))?;
        } else {
            std::fs::copy(&path, to.join(entry.file_name()))?;
        }
    }
    Ok(())
}

/// A recording that came late: the brief's input it was imported as, its link and its title.
pub(super) struct Late<'a> {
    pub source: Option<u64>,
    pub url: &'a str,
    pub title: &'a str,
}

/// Append one recovered recording. Its cached download stays in the
/// import folder and none of the original pieces need to be heard again.
pub(super) async fn rejoin(
    app: &Arc<App>,
    job: &Job,
    id: &str,
    dir: &Path,
    late: Late<'_>,
    path: PathBuf,
) -> Result<(), String> {
    let Late { source, url, title } = late;
    let key = key_of(url).ok_or("The recovered recording has no link.")?;
    let before = store::read(dir)?;
    if place_of(&before, &key).is_some() {
        return Ok(());
    }
    let piece = Piece {
        key,
        url: Some(url.into()),
        upload: None,
        title: Some(title.into()),
        from: From::Recovered(path),
        exact: false,
        reuse: None,
        source,
    };
    let ready = prepare(app, job, dir, &piece, &[]).await?;
    job.check()?;
    let fresh = store::read(dir)?;
    if fresh.get("revision") != before.get("revision") {
        return Err("The script changed while its footage was coming in.".into());
    }
    join_on(app, job, id, dir, std::slice::from_ref(&ready), &[]).await?;
    let _ = std::fs::remove_file(ready.segment);
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_messages_footage_is_its_video_links_each_once_and_never_docs_or_edits_own() {
        let found = footage_links("Add https://youtu.be/dQw4w9WgXcQ, then https://www.youtube.com/watch?v=dQw4w9WgXcQ and all of https://drive.google.com/drive/folders/1AbCdEfGhIjKlMnOp?usp=sharing. The story is at https://news.example/story). Notes: https://docs.google.com/document/d/1AbCdEfGhIjKlMnOp/edit https://edit.spheceo.com/review/x https://trello.com/c/abc http://localhost:5173/x");
        assert_eq!(
            found,
            [
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                "https://drive.google.com/drive/folders/1AbCdEfGhIjKlMnOp?usp=sharing",
                "https://news.example/story",
            ]
        );
    }

    #[test]
    fn links_to_look_at_and_channels_are_never_footage() {
        let video = "https://youtu.be/dQw4w9WgXcQ";
        for looked_at in [
            format!("The pacing could be better. Take a look at these for reference: {video}"),
            format!("Use this one as a reference for the hook {video}"),
            format!("Reference: {video}"),
        ] {
            assert!(footage_links(&looked_at).is_empty(), "{looked_at}");
        }
        for footage in [
            format!("{video} open on this"),
            format!("Add {video}, and use the old cut as a reference"),
            format!("Take a look at {video}, it should come first"),
            format!("For reference, the bodycam is {video}"),
        ] {
            assert_eq!(footage_links(&footage).len(), 1, "{footage}");
        }
        assert!(
            footage_links("How do https://www.youtube.com/@DrInsanityCrime/videos open?")
                .is_empty()
        );
    }

    #[test]
    fn a_recording_is_titled_from_its_file_and_a_page_without_a_video_is_an_article() {
        assert_eq!(title_of("Bodycam 4 [dQw4w9WgXcQ].mp4"), "Bodycam 4");
        assert_eq!(title_of("Trial day 3.MOV"), "Trial day 3");
        assert_eq!(title_of("[abc].mp4"), "[abc]");
        assert!(not_footage(
            "ERROR: Unsupported URL: https://news.example/story"
        ));
        assert!(!not_footage("HTTP Error 403: Forbidden"));
    }

    #[test]
    fn a_recording_is_known_by_its_source_whatever_its_link() {
        assert_eq!(
            key_of("https://youtu.be/abcdefghijk?t=3").as_deref(),
            Some("youtube:abcdefghijk")
        );
        assert_eq!(
            key_of("https://drive.google.com/file/d/1AbCdEfGhIjKlMnOp/view").as_deref(),
            Some("drive:1AbCdEfGhIjKlMnOp")
        );
        let script = json!({
            "sourceUrl": "https://www.youtube.com/watch?v=abcdefghijk",
            "parts": [{"title": "Day 2", "url": "https://youtu.be/bbbbbbbbbbb"}, {"title": "Attached", "upload": "u-1"}],
        });
        let keys = keys_in(&script);
        assert!(keys.contains("youtube:abcdefghijk") && keys.contains("youtube:bbbbbbbbbbb"));
        assert!(keys.contains("upload:u-1"));
        assert_eq!(
            next_word(&[json!({"id": "w00007"}), json!({"id": "w00002"})]),
            8
        );
    }

    /// #326: a compilation written without one of its videos took that video's link for footage it had, so the message
    /// that gave it again added nothing and said nothing.
    #[test]
    fn a_link_whose_footage_never_came_in_is_brought_in_when_asked_for() {
        let (here, gone) = (
            "https://www.youtube.com/watch?v=aaaaaaaaaaa",
            "https://www.youtube.com/watch?v=bbbbbbbbbbb",
        );
        let mut script = json!({
            "compilation": true,
            "sourceUrl": format!("{here}\n{gone}"),
            "brief": [{"url": here}, {"url": gone}],
            "parts": [{"title": "One", "url": here, "source": 1, "startMs": 0, "durationMs": 1000}],
        });
        let keys = keys_in(&script);
        assert!(keys.contains("youtube:aaaaaaaaaaa"));
        assert!(!keys.contains("youtube:bbbbbbbbbbb"));
        for asks in [
            "Import the park case",
            "One case is missing its footage, please get it",
            "bring in the last video",
        ] {
            assert_eq!(wanted_again(&script, asks), [gone], "{asks}");
        }
        for other in [
            "Tighten the intro",
            "Add a cut-in about the arrest",
            "Add the clip where he confesses",
            "Get rid of the second video",
        ] {
            assert!(wanted_again(&script, other).is_empty(), "{other}");
        }
        script["brief"][1]["left"] = json!(true);
        assert!(wanted_again(&script, "Import the missing video").is_empty());
        assert!(!keys_in(&script).contains("youtube:bbbbbbbbbbb"));
    }
}
