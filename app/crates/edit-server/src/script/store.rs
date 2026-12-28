//! Script mode's scripts on disk (script/store.ts): `<home>/script/scripts/<id>/script.json` beside the script's own
//! files (footage, the preview, transcripts, research, versions, chat), the same body and layout it has always had, so its
//! cloud copies and an old folder both read here as they are. A body is kept as JSON (`Value`), so every field
//! the Bun server or the page writes comes back as it went, and is saved pretty-printed (2 spaces) through a
//! temporary file renamed into place.
//!
//! The list (Home asks every few seconds) reads a script again only when its script.json, chat.json, note.json or
//! test.json changed (inode, size, mtime in ns), and keeps the rows in `scripts-index.json` (`{v: 1, entries}`, the
//! Bun server's own) so a start skips parsing unchanged multi-MB scripts.

use crate::fields::{Fields as _, WriteFields as _};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::files::{now_ms, write_atomic};
use crate::http::error::{bad, bad_if, ApiResult};

/// Script mode's data folder in Edit's home.
pub fn data_dir(home: &Path) -> PathBuf {
    home.join("script")
}

/// What script mode's data was called in Edit's home before it was script mode: its folder and its two files.
const OLD_FOLDER: &str = "writer";
const OLD_FILES: [(&str, &str); 2] = [
    ("writer-imports.json", "script-imports.json"),
    ("writer-auto-edits.json", "script-auto-edits.json"),
];

/// Moves script mode's data from its old names to its own, once, as the server starts (each only when the new one
/// isn't there yet, so it's safe to run on every start). The old folder's name is left as a link to the new one:
/// an edit made from a script before the move can name a file inside it by its full path (TODO.md).
pub fn move_old_names(home: &Path) {
    let old = home.join(OLD_FOLDER);
    let new = data_dir(home);
    let real_folder = std::fs::symlink_metadata(&old).is_ok_and(|meta| meta.is_dir());
    if real_folder && !new.exists() {
        match std::fs::rename(&old, &new) {
            Ok(()) => {
                crate::diag::info("script", "moved script mode's folder to its own name");
                #[cfg(unix)]
                let linked = std::os::unix::fs::symlink("script", &old);
                #[cfg(not(unix))]
                let linked: std::io::Result<()> = Ok(());
                crate::diag::warn_on_err!(
                    "script",
                    linked,
                    "couldn't leave a link at the old folder's name"
                );
            }
            Err(error) => {
                crate::diag::warn!("script", "couldn't move script mode's folder: {error}")
            }
        }
    } else if real_folder {
        crate::diag::warn(
            "script",
            "script mode's folder is under both names: the old one is left as it is",
        );
    }
    for (old, new) in OLD_FILES {
        let (old, new) = (home.join(old), home.join(new));
        if old.is_file() && !new.exists() {
            if let Err(error) = std::fs::rename(&old, &new) {
                crate::diag::warn!("script", "couldn't move {}: {error}", old.display());
            }
        }
    }
}

pub fn scripts_root(data: &Path) -> PathBuf {
    data.join("scripts")
}

/// A script id is script mode's UUID (hex and hyphens).
pub fn id_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .chars()
            .all(|char| char.is_ascii_hexdigit() || char == '-')
}

pub fn script_dir(data: &Path, id: &str) -> ApiResult<PathBuf> {
    bad_if(!id_ok(id), "Unknown script.")?;
    Ok(scripts_root(data).join(id))
}

pub fn proxy_path(dir: &Path) -> PathBuf {
    dir.join("proxy.mp4")
}

pub const TEST_FILE: &str = "test.json";
pub const NOTE_FILE: &str = "note.json";
pub const NOTE_LIMIT: usize = 500;

fn read_text(dir: &Path) -> ApiResult<String> {
    std::fs::read_to_string(dir.join("script.json")).map_err(|_| bad("That script is missing."))
}

fn parse_body(text: &str) -> ApiResult<Value> {
    match serde_json::from_str::<Value>(text) {
        Ok(value @ Value::Object(_)) => Ok(value),
        _ => Err(bad("That script could not be read.")),
    }
}

/// Status, discovery and permissions never need to allocate transcript words.
/// Keep review details in memory only. Never save this partial view as a script.
pub(super) fn header(dir: &Path) -> ApiResult<Value> {
    #[derive(Deserialize)]
    struct WithoutTranscript {
        #[serde(rename = "words", default)]
        _words: serde::de::IgnoredAny,
        #[serde(flatten)]
        fields: Map<String, Value>,
    }
    let text = read_text(dir)?;
    let mut script = match serde_json::from_str::<WithoutTranscript>(&text) {
        Ok(head) => Value::Object(head.fields),
        Err(_) => parse_body(&text)?,
    };
    let written = written(&script);
    let proposals = script.items("proposals").len();
    let project = script.child("edit").owned_string("project");
    let fields = object(&mut script);
    fields.retain(|key, _| {
        matches!(
            key.as_str(),
            "id" | "sourceKind"
                | "compilation"
                | "kind"
                | "channel"
                | "createdBy"
                | "title"
                | "review"
                | "stage"
                | "status"
                | "trello"
                | "revision"
                | "updatedAt"
                | "firstBuild"
                | "originalPath"
        )
    });
    fields.put_some("editProject", project);
    fields.put("written", written);
    fields.put("proposalsCount", proposals);
    Ok(script)
}

/// A script as the server works with it: its words, clips and overview there even when the file left them out.
pub fn read(dir: &Path) -> ApiResult<Value> {
    let script = parse_body(&read_text(dir)?)?;
    Ok(completed(dir, script))
}

fn completed(dir: &Path, mut script: Value) -> Value {
    if let Some(fields) = script.as_object_mut() {
        for name in ["words", "clips", "overview"] {
            if fields.get(name).is_none_or(Value::is_null) {
                fields.insert(name.to_owned(), json!([]));
            }
        }
    }
    // A script joined before its recordings kept their links gets them from the import's own list.
    let missing_url = parts(&script)
        .iter()
        .any(|part| part.get("url").is_none_or(Value::is_null));
    if missing_url {
        if let Some(links) = part_links(dir, &script) {
            if let Some(parts) = script.get_mut("parts").and_then(Value::as_array_mut) {
                for (part, link) in parts.iter_mut().zip(links) {
                    if let Some(fields) = part.as_object_mut() {
                        if fields.get("url").is_none_or(Value::is_null) {
                            fields.put("url", json!(link));
                        }
                    }
                }
            }
        }
    }
    unstack(&mut script);
    script
}

/// How long a word moved off the next speaker's first one is given, when there's room before it.
const UNSTACKED_MS: f64 = 120.0;

/// Words a hearing stamped on the next speaker's first word (each a millisecond long, on its very millisecond, #208)
/// moved to just before it, where they were said: a clip trimmed to that word then has none of them. They take the
/// time before it, back to the word before them and never into the recording before; with no time there they stay.
pub fn unstack(script: &mut Value) {
    let starts: Vec<f64> = parts(script)
        .iter()
        .filter_map(|part| part.number("startMs"))
        .collect();
    let Some(words) = script.get_mut("words").and_then(Value::as_array_mut) else {
        return;
    };
    let start = |words: &[Value], at: usize| words.get(at).and_then(|word| word.number("startMs"));
    let mut first = 0;
    while let Some(on) = start(words, first) {
        let mut last = first;
        while start(words, last + 1) == Some(on) {
            last += 1;
        }
        let group = first..last;
        first = last + 1;
        if group.is_empty() {
            continue;
        }
        let speaker = |at: usize| words.get(at).and_then(|word| word.get("speaker"));
        // Up to the last one that isn't the next speaker's own.
        let Some(others) = group.clone().rev().find(|at| speaker(*at) != speaker(last)) else {
            continue;
        };
        let from = group.start;
        let slight = (from..=others).all(|at| {
            words
                .get(at)
                .and_then(|word| word.number("endMs"))
                .is_some_and(|end| end <= on + 1.0)
        });
        let count = others + 1 - from;
        let floor = from
            .checked_sub(1)
            .and_then(|before| start(words, before))
            .into_iter()
            .chain(starts.iter().copied().filter(|part| *part <= on))
            .fold(0.0_f64, f64::max);
        let each = ((on - floor) / (count + 1) as f64)
            .floor()
            .min(UNSTACKED_MS);
        if !slight || each < 1.0 {
            continue;
        }
        let begin = on - each * count as f64;
        if let Some(before) = from.checked_sub(1).and_then(|at| words.get_mut(at)) {
            if before.number("endMs").is_some_and(|end| end > begin) {
                object(before).insert("endMs".to_owned(), super::tidy::whole(begin));
            }
        }
        for (place, word) in words.iter_mut().skip(from).take(count).enumerate() {
            let at = begin + each * place as f64;
            let fields = object(word);
            fields.insert("startMs".to_owned(), super::tidy::whole(at));
            fields.insert("endMs".to_owned(), super::tidy::whole(at + each));
        }
    }
}

use crate::files::read_json;

/// The links of a joined script's recordings, in play order; `None` when they no longer line up with its parts.
pub fn part_links(dir: &Path, script: &Value) -> Option<Vec<String>> {
    let links: Vec<String> = match script.text("sourceKind") {
        "compilation" => {
            let videos = read_json(&dir.join("compilation").join("videos.json"))?;
            let skipped = videos.strings("skipped");
            let missing = videos.strings("missing");
            videos
                .array("videos")?
                .iter()
                .enumerate()
                .filter(|(index, _)| {
                    !skipped.contains(&index.to_string()) && !missing.contains(&index.to_string())
                })
                .map(|(_, video)| video.text("url").to_owned())
                .collect()
        }
        "drive" => {
            let manifest = read_json(&dir.join("drive").join("manifest.json"))?;
            let chosen = manifest
                .get("chosen")
                .filter(|one| !one.is_null())
                .map(|_| manifest.strings("chosen"));
            let skipped = manifest.strings("skipped");
            let missing = manifest.strings("missing");
            manifest
                .array("recordings")?
                .iter()
                .filter(|recording| {
                    let id = recording.text("id").to_owned();
                    chosen.as_ref().is_none_or(|chosen| chosen.contains(&id))
                        && !skipped.contains(&id)
                        && !missing.contains(&id)
                })
                .map(|recording| {
                    format!(
                        "https://drive.google.com/file/d/{}/view",
                        recording.text("id")
                    )
                })
                .collect()
        }
        _ => return None,
    };
    (links.len() == parts(script).len()).then_some(links)
}

/// A JSON value's fields, made an object first when it isn't one.
#[allow(clippy::unreachable)]
pub fn object(value: &mut Value) -> &mut Map<String, Value> {
    if !value.is_object() {
        *value = Value::Object(Map::new());
    }
    match value {
        Value::Object(fields) => fields,
        // Made an object just above.
        _ => unreachable!(),
    }
}

/// Whether a JSON value is "truthy" as JavaScript reads it.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|one| one != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

pub fn clips(script: &Value) -> &[Value] {
    script.items("clips")
}

pub fn parts(script: &Value) -> &[Value] {
    script.items("parts")
}

pub fn words(script: &Value) -> &[Value] {
    script.items("words")
}

/// Search a script's timings once per layout. Old projects can have overlapping
/// speakers and words out of order. Keep their saved order, including ties.
pub(crate) struct WordIndex {
    times: Vec<(f64, f64)>,
    ordered: bool,
}

impl WordIndex {
    pub(crate) fn new(script: &Value) -> Self {
        let times: Vec<_> = words(script)
            .iter()
            .map(|word| (word.number_or_zero("startMs"), word.number_or_zero("endMs")))
            .collect();
        let ordered = times.iter().all(|(a, b)| a <= b)
            && times.is_sorted_by(|a, b| a.0 <= b.0 && a.1 <= b.1);
        Self { times, ordered }
    }

    /// Both predicates describe prefixes when the timings are ordered.
    pub(super) fn indexes<'a>(
        &'a self,
        before: impl Fn(f64, f64) -> bool + 'a,
        through: impl Fn(f64, f64) -> bool + 'a,
    ) -> impl DoubleEndedIterator<Item = usize> + 'a {
        let (lo, hi) = if self.ordered {
            (
                self.times.partition_point(|&(a, b)| before(a, b)),
                self.times.partition_point(|&(a, b)| through(a, b)),
            )
        } else {
            (0, self.times.len())
        };
        self.times
            .iter()
            .enumerate()
            .take(hi)
            .skip(lo)
            .filter(move |&(_, &(a, b))| self.ordered || (!before(a, b) && through(a, b)))
            .map(|(at, _)| at)
    }

    /// The outline and revision use rounded-down word midpoints. A malformed
    /// saved transcript still stops at the first non-match past the clip.
    pub(crate) fn centered(&self, from: f64, to: f64) -> impl Iterator<Item = usize> + '_ {
        let mid = |a: f64, b: f64| ((a + b) / 2.).floor();
        let stop = if self.ordered {
            self.times.len()
        } else {
            self.times
                .iter()
                .position(|&(a, b)| a >= to && !(mid(a, b) >= from && mid(a, b) < to))
                .unwrap_or(self.times.len())
        };
        self.indexes(move |a, b| mid(a, b) < from, move |a, b| mid(a, b) < to)
            .take_while(move |&at| at < stop)
    }
}

/// Cloud restores can replace a recording without changing the local revision.
pub(super) fn same_recordings(now: &Value, expected: &Value) -> bool {
    now.get("revision") == expected.get("revision")
        && now.get("channel") == expected.get("channel")
        && words(now) == words(expected)
        && parts(now) == parts(expected)
}

pub fn is_cut_in(clip: &Value) -> bool {
    clip.string("kind") == Some("cut-in")
}

/// Whether the script itself is written: it has its narration cards (or a build saved it). A compilation's source
/// clips before its build aren't.
pub fn written(script: &Value) -> bool {
    script.get("builtAt").is_some_and(|one| !one.is_null())
        || !import_layout(clips(script), script.number("durationMs"))
}

/// Whether `clips` are only the footage as its import lays it out: no cut-in, and the clips together covering
/// (nearly) all of the footage's known length. No clips at all is nothing written.
pub fn import_layout(clips: &[Value], duration_ms: Option<f64>) -> bool {
    if clips.iter().any(is_cut_in) {
        return false;
    }
    if clips.is_empty() {
        return true;
    }
    let Some(duration) = duration_ms.filter(|duration| *duration > 0.0) else {
        return false;
    };
    let covered: f64 = clips
        .iter()
        .map(|clip| (clip.number_or_zero("endMs") - clip.number_or_zero("startMs")).max(0.0))
        .sum();
    covered >= 0.95 * duration
}

/// How the script stands as a piece of writing, separate from its footage's import state.
pub fn writing_status(
    import_status: &str,
    is_written: bool,
    building: bool,
    failed: bool,
) -> String {
    if import_status != "ready" {
        return import_status.to_owned();
    }
    if building {
        return "writing".to_owned();
    }
    if !is_written {
        return if failed { "failed" } else { "unwritten" }.to_owned();
    }
    "ready".to_owned()
}

pub fn writing_state(script: &Value, building: bool, failed: bool) -> String {
    writing_status(script.text("status"), written(script), building, failed)
}

/// The body as saved: no `proxyPath`, `archive` or `speakerCheck` (they're this Mac's, worked out on reading).
pub(super) fn body(mut script: Cow<'_, Value>) -> Cow<'_, Value> {
    for name in ["proxyPath", "archive", "speakerCheck"] {
        if script.get(name).is_some() {
            object(script.to_mut()).remove(name);
        }
    }
    script
}

/// Pretty JSON as `JSON.stringify(value, null, 2)` writes it.
pub fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

/// Claude's last run on a script, when it ended without finishing: the chat's last answer marked failed. Read from
/// the chat, which syncs, so a run that failed on another Mac shows here too.
pub fn run_failed(dir: &Path) -> Option<Value> {
    let turns = super::chat::read(dir);
    let last = turns
        .iter()
        .rev()
        .find(|turn| turn.text("role") == "editor")?;
    (last.is_true("failed"))
        .then(|| json!({"at": last.value_or_null("at"), "error": last.value_or_null("text")}))
}

/// A file still being made (a download, an encode): never synced, and never left to the cloud. A preview piece is
/// encoded as "<name>.partial.mp4".
pub fn in_the_making(name: &str) -> bool {
    let lower = name.to_lowercase();
    if name.starts_with('.') || lower.ends_with(".tmp") || lower.ends_with(".partial") {
        return true;
    }
    // `*.partial.<ext>`: the extension has no dot or slash.
    lower.rsplit_once('.').is_some_and(|(stem, ext)| {
        !ext.is_empty() && !ext.contains('/') && stem.ends_with(".partial")
    })
}

/// A script's row in the lists; with its folder, also whether Claude's last run on it failed, its note and its test
/// mark.
pub fn summary(script: &Value, dir: Option<&Path>) -> Value {
    let all = clips(script);
    let cut_ins = all.iter().filter(|clip| is_cut_in(clip)).count();
    let mut row = Map::new();
    let mut copy = |name: &str| {
        row.put_value(name, script.get(name).cloned());
    };
    for name in [
        "id",
        "title",
        "status",
        "stage",
        "progress",
        "error",
        "durationMs",
        "updatedAt",
        "sourceKind",
        "createdAt",
    ] {
        copy(name);
    }
    // Kept short: the cloud refuses a summary over 64 KB.
    if let Some(error) = script.string("error") {
        if error.encode_utf16().count() > 2000 {
            row.put("error", json!(crate::diag::gist(error, 2000)));
        }
    }
    row.put("wordCount", json!(words(script).len()));
    row.put("clipCount", json!(all.len() - cut_ins));
    row.put("cutInCount", json!(cut_ins));
    row.put("building", false);
    if truthy(script.get("decision")) {
        row.insert("decision".to_owned(), script.value_or_null("decision"));
    }
    if script
        .array("missing")
        .is_some_and(|missing| !missing.is_empty())
    {
        row.insert("missing".to_owned(), script.value_or_null("missing"));
    }
    if truthy(script.get("dismissedAt")) {
        row.insert(
            "dismissedAt".to_owned(),
            script.value_or_null("dismissedAt"),
        );
    }
    if truthy(script.get("firstBuild")) {
        row.put("firstBuild", true);
    }
    row.put_value("builtAt", script.get("builtAt").cloned());
    row.put_value("readiness", super::ready::of(script));
    if script.text("status") == "error" && script.text("stuckOn") == crate::config::current_build()
    {
        row.put("retryHelps", false);
    }
    row.put("compilation", json!(script.is_true("compilation")));
    if let Some(dir) = dir {
        row.insert(
            "runFailed".to_owned(),
            run_failed(dir).unwrap_or(Value::Null),
        );
    }
    let export = script.get("docExport").filter(|one| truthy(Some(one)));
    row.put_value(
        "docExportedAt",
        export.and_then(|one| one.get("exportedAt")).cloned(),
    );
    let behind = export.is_some_and(|one| {
        one.number("revision").unwrap_or(f64::NAN) < script.number("revision").unwrap_or(f64::NAN)
    });
    row.put("docBehind", json!(behind));
    row.insert(
        "kind".to_owned(),
        script
            .get("kind")
            .filter(|one| !one.is_null())
            .cloned()
            .unwrap_or_else(|| json!("interrogation")),
    );
    for name in ["channel", "trello", "createdBy"] {
        if truthy(script.get(name)) {
            row.insert(name.to_owned(), script.value_or_null(name));
        }
    }
    if let Some(dir) = dir {
        let note = read_note(dir);
        if !note.is_empty() {
            row.put("note", json!(note));
        }
        let (test, shown) = read_test(dir);
        if test {
            row.put("test", true);
            if shown {
                row.put("shown", true);
            }
        }
    }
    Value::Object(row)
}

/// Whether it's a test script (one a person didn't start), and whether it's been brought forth on Home.
pub fn read_test(dir: &Path) -> (bool, bool) {
    let Some(kept) = read_json(&dir.join(TEST_FILE)) else {
        return (false, false);
    };
    let test = kept.is_true("test");
    (test, test && kept.is_true("shown"))
}

/// Marks it (or, `test` false, clears the mark: kept as a file saying so, so the clearing syncs too).
pub fn write_test(dir: &Path, test: bool, shown: bool) -> ApiResult<()> {
    if !dir.join("script.json").is_file() {
        return Err(bad("That script isn't on this computer."));
    }
    if !test && !dir.join(TEST_FILE).exists() {
        return Ok(());
    }
    let text = format!(
        r#"{{"test":{test},"shown":{},"at":{}}}"#,
        test && shown,
        now_ms()
    );
    write_atomic(&dir.join(TEST_FILE), text.as_bytes()).map_err(|error| bad(error.to_string()))
}

pub fn read_note(dir: &Path) -> String {
    read_json(&dir.join(NOTE_FILE))
        .and_then(|kept| kept.owned_string("note"))
        .unwrap_or_default()
}

/// Sets (or, empty, clears) the note; kept as an empty note rather than deleted, so the clearing syncs too.
pub fn write_note(dir: &Path, note: &str) -> ApiResult<String> {
    let mut given = String::with_capacity(note.len());
    let mut in_control = false;
    for char in note.chars() {
        if char.is_control() {
            if !in_control {
                given.push(' ');
            }
            in_control = true;
        } else {
            given.push(char);
            in_control = false;
        }
    }
    let given = given.trim().to_owned();
    if given.chars().count() > NOTE_LIMIT {
        return Err(bad(format!("Keep a note to {NOTE_LIMIT} characters.")));
    }
    if !dir.join("script.json").is_file() {
        return Err(bad("That script isn't on this computer."));
    }
    if given.is_empty() && !dir.join(NOTE_FILE).exists() {
        return Ok(given);
    }
    let text = format!(
        r#"{{"note":{},"at":{}}}"#,
        Value::String(given.clone()),
        now_ms()
    );
    write_atomic(&dir.join(NOTE_FILE), text.as_bytes()).map_err(|error| bad(error.to_string()))?;
    Ok(given)
}

/// Only a published link can supersede an earlier failed attempt on this computer.
pub(crate) fn shared_at(script: &Value) -> Option<u64> {
    let review = script.child("review");
    review.trimmed("url")?;
    review.unsigned("sharedAt")
}

/// A script's row as last read.
#[derive(Clone, Serialize, Deserialize)]
pub struct Listed {
    pub stamp: String,
    pub row: Value,
}

const INDEX_VERSION: u64 = 1;

fn index_path(data: &Path) -> PathBuf {
    data.join("scripts-index.json")
}

/// A file's stamp as the Bun server's bigint stat gives it: inode, size and mtime in ns.
pub(super) fn stamp_of(path: &Path) -> String {
    let Ok(meta) = std::fs::metadata(path) else {
        return "none".to_owned();
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let ns = i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec());
        format!("{}:{}:{ns}", meta.ino(), meta.size())
    }
    #[cfg(not(unix))]
    {
        let ns = meta
            .modified()
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_nanos());
        format!("0:{}:{ns}", meta.len())
    }
}

fn stamp_in(dir: &Path) -> String {
    format!(
        "{}|{}|{}|{}",
        stamp_of(&dir.join("script.json")),
        stamp_of(&dir.join("chat.json")),
        stamp_of(&dir.join(NOTE_FILE)),
        stamp_of(&dir.join(TEST_FILE))
    )
}

/// The rows read, by script folder, and the data folders whose index was loaded.
#[derive(Default)]
pub struct Lists {
    listed: Mutex<HashMap<PathBuf, Listed>>,
    loaded: Mutex<HashSet<PathBuf>>,
}

impl Lists {
    fn load_index(&self, data: &Path) {
        if !self.loaded.lock().insert(data.to_path_buf()) {
            return;
        }
        let Some(raw) = read_json(&index_path(data)) else {
            return;
        };
        if raw.unsigned("v") != Some(INDEX_VERSION) {
            return;
        }
        let Some(entries) = raw.object("entries") else {
            return;
        };
        let root = scripts_root(data);
        let mut listed = self.listed.lock();
        for (name, entry) in entries {
            let Ok(entry) = serde_json::from_value::<Listed>(entry.clone()) else {
                continue;
            };
            if entry.row.string("id").is_none() {
                continue;
            }
            listed.entry(root.join(name)).or_insert(entry);
        }
    }

    fn save_index(&self, data: &Path, names: &[String]) {
        let root = scripts_root(data);
        let listed = self.listed.lock();
        let mut entries = Map::new();
        for name in names {
            if let Some(kept) = listed.get(&root.join(name)) {
                if let Ok(value) = serde_json::to_value(kept) {
                    entries.insert(name.clone(), value);
                }
            }
        }
        drop(listed);
        let _ = std::fs::create_dir_all(data);
        let text = json!({"v": INDEX_VERSION, "entries": entries}).to_string();
        let _ = write_atomic(&index_path(data), text.as_bytes());
    }

    fn keep(&self, dir: &Path, stamp: String, script: &Value) -> Listed {
        // Local index only. The list can reconcile share failures without reading
        // every transcript again or copying private review links into the index.
        let mut row = summary(script, Some(dir));
        object(&mut row).put_some("reviewSharedAt", shared_at(script));
        let kept = Listed { stamp, row };
        self.listed.lock().insert(dir.to_path_buf(), kept.clone());
        kept
    }

    fn listed_in(&self, dir: &Path) -> (Option<Listed>, bool) {
        let stamp = stamp_in(dir);
        if let Some(had) = self.listed.lock().get(dir) {
            if had.stamp == stamp {
                return (Some(had.clone()), false);
            }
        }
        match read(dir) {
            Ok(script) => (Some(self.keep(dir, stamp, &script)), true),
            Err(_) => {
                self.listed.lock().remove(dir);
                (None, false)
            }
        }
    }

    /// A script's row as last read, while its files are as they were then, else `None`.
    pub fn row_of(&self, dir: &Path) -> Option<Value> {
        let listed = self.listed.lock();
        let had = listed.get(dir)?;
        (had.stamp == stamp_in(dir)).then(|| had.row.clone())
    }

    /// Every script here, newest change first.
    pub fn list(&self, data: &Path) -> Vec<Value> {
        self.load_index(data);
        let root = scripts_root(data);
        let _ = std::fs::create_dir_all(&root);
        let mut rows = Vec::new();
        let mut names = Vec::new();
        let mut dirty = false;
        let entries = std::fs::read_dir(&root)
            .map(|entries| entries.flatten().collect::<Vec<_>>())
            .unwrap_or_default();
        for entry in entries {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let dir = root.join(&name);
            names.push(name);
            let (listed, fresh) = self.listed_in(&dir);
            dirty |= fresh;
            let Some(listed) = listed else {
                continue;
            };
            let mut row = listed.row;
            // As the cloud's list shows it: a check another computer started and never finished isn't still running.
            let readiness = super::ready::shown(&row, now_ms());
            if let Some(kept) = row.get_mut("readiness") {
                *kept = readiness;
            }
            rows.push(row);
        }
        if dirty || !index_path(data).exists() {
            self.save_index(data, &names);
        }
        rows.sort_by(|a, b| {
            let at = |row: &Value| row.number_or_zero("updatedAt");
            at(b).total_cmp(&at(a))
        });
        rows
    }

    /// Forgets a script's row (it's gone).
    pub fn forget(&self, dir: &Path) {
        self.listed.lock().remove(dir);
    }
}

/// Every script's id here.
pub fn ids(data: &Path) -> Vec<String> {
    std::fs::read_dir(scripts_root(data))
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| id_ok(name))
                .collect()
        })
        .unwrap_or_default()
}

/// The files scripts here play from (their originals), wherever they are.
pub fn originals(data: &Path) -> HashSet<String> {
    ids(data)
        .iter()
        .filter_map(|id| header(&scripts_root(data).join(id)).ok())
        .map(|script| script.text("originalPath").to_owned())
        .filter(|path| !path.is_empty())
        .collect()
}

pub fn remove(data: &Path, id: &str) -> ApiResult<()> {
    let dir = script_dir(data, id)?;
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(bad(error.to_string())),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn header_preserves_decisions_without_retaining_transcripts_or_edit_snapshots() {
        use crate::fields::Fields;
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("script.json");
        for clips in [
            json!(null),
            json!([]),
            json!([{"startMs":0,"endMs":998}]),
            json!([{"startMs":30,"endMs":300}]),
            json!([{"kind":"cut-in"}]),
        ] {
            let saved = json!({"id":"abc","clips":clips,"durationMs":1000,"words":[{"text":"abc"}],
                "edit":{"project":"xyz","snapshot":[1,2,3]},"proposals":[null,{}],"kind":"foia",
                "compilation":true,"channel":"a","createdBy":{"sub":"b"},"review":{"version":3},"firstBuild":""});
            std::fs::write(&path, saved.to_string()).unwrap();
            let header = super::header(dir.path()).unwrap();
            let full = super::read(dir.path()).unwrap();
            for key in [
                "kind",
                "compilation",
                "channel",
                "createdBy",
                "review",
                "firstBuild",
            ] {
                assert_eq!(header[key], full[key]);
            }
            assert_eq!(header["written"], super::written(&full));
            assert_eq!(header["proposalsCount"], full.items("proposals").len());
            assert_eq!(header["editProject"], "xyz");
            for key in ["words", "edit", "clips", "proposals"] {
                assert!(header.get(key).is_none());
            }
            assert_eq!(std::fs::read_to_string(&path).unwrap(), saved.to_string());
        }
        for invalid in ["", "[]", "[{},{}]", "null", "42", r#"{"words":[1,"#] {
            std::fs::write(&path, invalid).unwrap();
            assert!(super::header(dir.path()).is_err());
        }
    }

    #[test]
    fn persisted_scripts_borrow_the_transcript_and_keep_machine_fields_local() {
        let plain = serde_json::json!({"words":[{"text":"kept"}],"custom":{"archive":"also kept"}});
        assert!(matches!(
            super::body(super::Cow::Borrowed(&plain)),
            super::Cow::Borrowed(_)
        ));
        let mut local = plain.clone();
        for key in ["proxyPath", "archive", "speakerCheck"] {
            super::object(&mut local).insert(key.into(), serde_json::Value::Null);
        }
        assert_eq!(super::body(super::Cow::Borrowed(&local)).as_ref(), &plain);
        assert!(local.get("proxyPath").is_some());
        assert_eq!(super::body(super::Cow::Owned(local)).as_ref(), &plain);
    }

    #[cfg(unix)]
    #[test]
    fn old_names_move_once_and_the_folder_leaves_a_link() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        std::fs::create_dir_all(home.join("writer/scripts/s1")).unwrap();
        std::fs::write(home.join("writer/scripts/s1/script.json"), b"{}").unwrap();
        std::fs::write(home.join("writer-imports.json"), b"{\"s1\":\"p1\"}").unwrap();
        super::move_old_names(home);
        assert!(home.join("script/scripts/s1/script.json").is_file());
        assert!(std::fs::symlink_metadata(home.join("writer"))
            .unwrap()
            .is_symlink());
        // A path saved before the move still reads.
        assert!(home.join("writer/scripts/s1/script.json").is_file());
        assert_eq!(
            std::fs::read_to_string(home.join("script-imports.json")).unwrap(),
            "{\"s1\":\"p1\"}"
        );
        assert!(!home.join("writer-imports.json").exists());
        // Again: nothing moves, nothing is lost.
        super::move_old_names(home);
        assert!(home.join("script/scripts/s1/script.json").is_file());
        assert!(std::fs::symlink_metadata(home.join("writer"))
            .unwrap()
            .is_symlink());
        // An old file that turns up again beside a new one is left alone.
        std::fs::write(home.join("writer-imports.json"), b"{}").unwrap();
        super::move_old_names(home);
        assert_eq!(
            std::fs::read_to_string(home.join("script-imports.json")).unwrap(),
            "{\"s1\":\"p1\"}"
        );
    }

    #[test]
    fn a_home_with_nothing_old_is_left_as_it_is() {
        let home = tempfile::tempdir().unwrap();
        super::move_old_names(home.path());
        assert!(!home.path().join("writer").exists());
        assert!(!home.path().join("script").exists());
    }

    use super::*;

    #[test]
    fn files_in_the_making_are_never_synced() {
        assert!(in_the_making(".hidden"));
        assert!(in_the_making("a.mp4.tmp"));
        assert!(in_the_making("a.PARTIAL"));
        assert!(in_the_making("piece-1.partial.mp4"));
        assert!(!in_the_making("proxy.mp4"));
        assert!(!in_the_making("partial.mp4"));
    }

    #[test]
    fn words_stacked_on_the_next_speakers_first_word_come_before_it() {
        let word = |id: &str, start: i64, end: i64, speaker: &str| json!({ "id": id, "startMs": start, "endMs": end, "speaker": speaker });
        let times = |script: &Value| -> Vec<(i64, i64)> {
            words(script)
                .iter()
                .map(|one| {
                    (
                        one["startMs"].as_i64().unwrap(),
                        one["endMs"].as_i64().unwrap(),
                    )
                })
                .collect()
        };
        // "walked to the door." all on the millisecond the officer starts.
        let stacked = json!([
            word("walked", 1000, 2000, "a"),
            word("to", 2000, 2001, "a"),
            word("the", 2000, 2001, "a"),
            word("door", 2000, 2001, "a"),
            word("Stop", 2000, 2300, "b"),
            word("there", 2300, 2600, "b"),
        ]);
        let mut script = json!({ "words": stacked });
        unstack(&mut script);
        let fixed = [
            (1000, 1640),
            (1640, 1760),
            (1760, 1880),
            (1880, 2000),
            (2000, 2300),
            (2300, 2600),
        ];
        assert_eq!(times(&script), fixed);
        // A clip trimmed to the officer's first word says none of them.
        let said: Vec<&str> = words(&script)
            .iter()
            .filter(|one| {
                one["endMs"].as_i64() > Some(2000) && one["startMs"].as_i64() < Some(2600)
            })
            .filter_map(|one| one["id"].as_str())
            .collect();
        assert_eq!(said, ["Stop", "there"]);
        unstack(&mut script);
        assert_eq!(times(&script), fixed, "once is enough");
        // Little room: what there is, shared. None (a recording starts there), or one speaker's own: left alone.
        let mut tight = json!({ "words": [word("a", 1996, 2000, "a"), word("b", 2000, 2001, "a"), word("c", 2000, 2400, "b")] });
        unstack(&mut tight);
        assert_eq!(times(&tight), [(1996, 1998), (1998, 2000), (2000, 2400)]);
        for mut left in [
            json!({ "words": stacked, "parts": [{ "startMs": 0 }, { "startMs": 2000 }] }),
            json!({ "words": [word("a", 1000, 2000, "a"), word("b", 2000, 2001, "a"), word("c", 2000, 2400, "a")] }),
        ] {
            let before = left.clone();
            unstack(&mut left);
            assert_eq!(left, before);
        }
    }

    #[test]
    fn a_scripts_writing_state_is_said_apart_from_its_import() {
        assert_eq!(
            writing_status("processing", false, false, false),
            "processing"
        );
        assert_eq!(writing_status("ready", false, true, false), "writing");
        assert_eq!(writing_status("ready", false, false, true), "failed");
        assert_eq!(writing_status("ready", false, false, false), "unwritten");
        assert_eq!(writing_status("ready", true, false, false), "ready");
        let laid = json!({"clips": [{"id": "a", "startMs": 0, "endMs": 980}], "durationMs": 1000});
        assert!(!written(&laid));
        let cut = json!({"clips": [{"id": "a", "startMs": 0, "endMs": 500}], "durationMs": 1000});
        assert!(written(&cut));
        assert!(id_ok("3f2a-bc"));
        assert!(!id_ok("../x"));
    }
}
