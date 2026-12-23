//! An Edit project's script (script_tools.ts's script routes, script.ts's job table and layout checks,
//! script_pull.ts and narration_hold.ts): a Doc (or pasted script, or compilation) read by `script::preview`,
//! attached to the project as `project.script = {source, blocks}`, then imported: its footage brought in and the
//! edit laid out. The import itself (downloads, excerpts, transcripts, the layout, the voice-over) runs as the
//! project's job through `set_runner`; one isn't set until that pipeline is ported here, and a job started without
//! it ends `failed`, saying so (the routes, the job table and the checks around it are all here already).
//!
//! The script Doc read again (`changes`, `pull`): its blocks paired with the script's in order (the longest run of
//! matches), and what changed said: ranges, narration, blocks added and removed. `pull` with `apply` takes the
//! changed ranges into the script and cuts their clips again.
//!
//! A narration hold (`<home>/narration-holds.json`): while it's on, Edit doesn't pay to voice the project's
//! narration; a channel's `narration-approval` add-on holds every project it hasn't been told yes for.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use edit_core::{Project, ScriptBlock};
use parking_lot::Mutex;
use serde_json::{json, Map, Value};

use crate::files::{now_ms, write_atomic};
use crate::script::preview::{self, Parsed};
use crate::{diag, App};

pub(crate) mod refill;

/// A project's `script.source` when it was made from one of script mode's scripts: this, then the script's id.
pub const SCRIPT_SOURCE: &str = "script:";
/// The same, as projects made before script mode's rename say it: still read, never written (TODO.md).
const LEGACY_SCRIPT_SOURCE: &str = "writer:";

/// The script mode script a project's script came from, by its `source`.
pub fn script_of_source(source: &str) -> Option<&str> {
    source
        .strip_prefix(SCRIPT_SOURCE)
        .or_else(|| source.strip_prefix(LEGACY_SCRIPT_SOURCE))
}

/// The note a range gone without carries (it couldn't be downloaded): it holds its place as a black card.
pub const GONE_WITHOUT_NOTE: &str = "Gone without (it couldn't be downloaded): ";
/// A case insertion still to be laid out (case_insertion.ts).
const PENDING_CASE: &str = "edit:pending-case:v1 ";
/// The Doc is read at most this often per project for the editor's bar.
const CHECK_MS: u64 = 60_000;

type Run = Pin<Box<dyn Future<Output = ()> + Send>>;
pub type Runner = Arc<dyn Fn(Arc<App>, String, bool) -> Run + Send + Sync>;

/// Every project's script import on this server.
/// A script Doc as last read: when, its id, its blocks.
type Checked = (u64, String, Vec<ScriptBlock>);

#[derive(Default)]
pub struct ProjectScripts {
    jobs: Mutex<HashMap<String, Value>>,
    working: Arc<Mutex<HashSet<String>>>,
    runner: Mutex<Option<Runner>>,
    checked: Mutex<HashMap<String, Checked>>,
}

impl ProjectScripts {
    /// Project `id`'s import, as the page shows it (`null` when there's none).
    pub fn get(&self, id: &str) -> Option<Value> {
        self.jobs.lock().get(id).cloned()
    }

    /// The projects with an import here.
    pub fn ids(&self) -> Vec<String> {
        self.jobs.lock().keys().cloned().collect()
    }

    /// Changes project `id`'s job.
    pub fn set(&self, id: &str, job: Value) {
        self.jobs.lock().insert(id.to_owned(), job);
    }

    pub(super) fn change(&self, id: &str, change: impl FnOnce(&mut Value)) {
        let mut jobs = self.jobs.lock();
        let job = jobs.entry(id.to_owned()).or_insert(Value::Null);
        change(job);
    }

    /// Forgets project `id`'s import (its script detached, `edit script detach`).
    pub fn forget(&self, id: &str) {
        self.jobs.lock().remove(id);
        self.checked.lock().remove(id);
    }

    /// Whether project `id`'s import works in this process now.
    pub fn working(&self, id: &str) -> bool {
        self.working.lock().contains(id)
    }

    /// The import pipeline: given the app, the project and whether it's a Re-cut.
    pub fn set_runner(
        &self,
        runner: impl Fn(Arc<App>, String, bool) -> Run + Send + Sync + 'static,
    ) {
        *self.runner.lock() = Some(Arc::new(runner));
    }
}

fn is_some_clip(project: &Project, id: Option<&String>) -> bool {
    id.is_some_and(|id| project.clip(id).is_some())
}

/// Whether a block was ever put on the timeline (since removed counts: on purpose).
pub fn placed(project: &Project, block: &ScriptBlock) -> bool {
    match block {
        ScriptBlock::Footage { clip, .. } => clip.is_some(),
        ScriptBlock::Narration {
            clip, voiceover, ..
        } => clip.is_some() || is_some_clip(project, voiceover.as_ref()),
    }
}

/// Whether the import already laid the script out: any block placed.
pub fn laid_out(project: &Project) -> bool {
    project
        .script
        .as_ref()
        .is_some_and(|script| script.blocks.iter().any(|block| placed(project, block)))
}

/// A range the import went on without.
pub fn gone_without(block: &ScriptBlock) -> bool {
    matches!(block, ScriptBlock::Footage { notes, .. } if notes.iter().any(|note| note.starts_with(GONE_WITHOUT_NOTE)))
}

/// A case insertion waiting to be laid out.
pub fn pending_case(project: &Project) -> bool {
    project.script.as_ref().is_some_and(|script| {
        script.blocks.iter().any(|block| match block {
            ScriptBlock::Footage { notes, .. } | ScriptBlock::Narration { notes, .. } => {
                notes.iter().any(|note| note.starts_with(PENDING_CASE))
            }
        })
    })
}

/// Footage files the script needs that aren't media in the project yet, in script order.
pub fn missing_files(project: &Project) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for block in project.script.iter().flat_map(|script| &script.blocks) {
        let ScriptBlock::Footage { file, media, .. } = block else {
            continue;
        };
        if media
            .as_ref()
            .is_some_and(|media| project.media(media).is_some())
            || gone_without(block)
        {
            continue;
        }
        if !out.contains(file) {
            out.push(file.clone());
        }
    }
    out
}

/// Whether the script still has footage to fetch or blocks to place.
pub fn unfinished(project: &Project) -> bool {
    let Some(script) = project.script.as_ref() else {
        return false;
    };
    if pending_case(project) {
        return true;
    }
    if laid_out(project) {
        return false;
    }
    !missing_files(project).is_empty() || script.blocks.iter().any(|block| !placed(project, block))
}

/// The script read in, as the project's.
pub fn attach(project: &mut Project, source: &str, parsed: Parsed) {
    project.script = Some(edit_core::Script {
        source: Some(source.to_owned()),
        blocks: parsed.blocks,
    });
}

/// Starts project `id`'s import (or carries it on), unless it works here already.
pub fn start(app: &Arc<App>, id: &str, recut: bool) {
    start_with(app, id, recut, None)
}

// Automatic wakeups retain each file's own deadline. An explicit retry
// through start() intentionally bypasses those waits.
pub(crate) fn start_with(app: &Arc<App>, id: &str, recut: bool, prior: Option<&Value>) {
    let saved = prior.and_then(|v| v.get("files")).and_then(Value::as_array);
    let scripts = &app.project_scripts;
    if !scripts.working.lock().insert(id.to_owned()) {
        return;
    }
    let files: Vec<Value> = app
        .store
        .get(id)
        .map(|live| missing_files(&live.project))
        .unwrap_or_default()
        .into_iter()
        .map(|file| {
            saved
                .and_then(|rows| {
                    rows.iter().find(|row| {
                        row.get("file").and_then(Value::as_str) == Some(file.as_str())
                            && matches!(
                                row.get("state").and_then(Value::as_str),
                                Some("waiting" | "failed")
                            )
                    })
                })
                .cloned()
                .unwrap_or_else(|| json!({"file": file, "bytes": 0, "state": "queued"}))
        })
        .collect();
    let mut shown = json!({"state": "downloading", "files": files, "moved_ms": now_ms()});
    if let Some(after) = prior.and_then(|job| job.get("after")) {
        crate::script::store::object(&mut shown).insert("after".into(), after.clone());
    }
    if let Some(error) = prior.and_then(|job| job.get("recording_upload_error")) {
        crate::script::store::object(&mut shown)
            .insert("recording_upload_error".into(), error.clone());
    }
    scripts.set(id, shown);
    let runner = scripts.runner.lock().clone();
    let (app, id) = (Arc::clone(app), id.to_owned());
    tokio::spawn(async move {
        match runner {
            Some(run) => run(Arc::clone(&app), id.clone(), recut).await,
            None => {
                diag::warn(
                    "script",
                    &format!("{id}: a script's import can't run on this server yet"),
                );
                app.project_scripts.set(
                    &id,
                    json!({"state": "failed", "error": "Importing a script's footage isn't on this version of Edit's server yet.", "files": []}),
                );
            }
        }
        app.project_scripts.working.lock().remove(&id);
    });
}

fn update_script(
    app: &App,
    id: &str,
    edit: impl FnOnce(&mut Project) -> Result<(), String>,
) -> Result<(), String> {
    app.store.update(id, "script", edit).map(|_| ())
}

/// The import isn't laid out yet and has `file` in its script.
fn waiting_for(app: &App, id: &str, file: &str) -> Result<Arc<Project>, String> {
    let live = app.store.get(id).ok_or("no such project")?;
    if app.project_scripts.working(id) {
        return Err("The import is still working: wait for it to finish first.".to_owned());
    }
    if laid_out(&live.project) {
        return Err("This edit is already laid out: add footage to it with insert_compilation_case, or import it as media.".to_owned());
    }
    let has = live
        .project
        .script
        .iter()
        .flat_map(|script| &script.blocks)
        .any(|block| matches!(block, ScriptBlock::Footage { file: own, .. } if own == file));
    if !has {
        return Err(format!("The script has no footage file {file}."));
    }
    Ok(live.project)
}

/// Gives footage file `file` another link (the script's times stay), then carries on the import.
pub fn replace_footage(app: &Arc<App>, id: &str, file: &str, url: &str) -> Result<(), String> {
    if refill::laid_out_here(app, id) {
        return refill::replace(app, id, file, url);
    }
    waiting_for(app, id, file)?;
    let url = url.trim();
    let replacement = preview::footage_file(url).ok_or(
        "Give a link to one video: a Google Drive file or a YouTube video (not a folder or a Doc).",
    )?;
    update_script(app, id, |project| {
        for block in project
            .script
            .iter_mut()
            .flat_map(|script| &mut script.blocks)
        {
            if let ScriptBlock::Footage {
                file: own,
                url: link,
                notes,
                ..
            } = block
            {
                if own == file {
                    own.clone_from(&replacement);
                    *link = url.to_owned();
                    notes.push(format!("Replaced: {file}"));
                }
            }
        }
        Ok(())
    })?;
    start(app, id, false);
    Ok(())
}

/// Goes on without footage file `file` ("*": every file that failed): its ranges hold their place as black cards.
pub fn skip_footage(app: &Arc<App>, id: &str, file: &str) -> Result<(), String> {
    if refill::laid_out_here(app, id) {
        return refill::keep_black(app, id, file);
    }
    let job = app.project_scripts.get(id);
    let files: Vec<String> = if file == "*" {
        job.as_ref()
            .and_then(|job| job.get("files"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|one| one.get("state") == Some(&json!("failed")))
            .filter_map(|one| one.get("file").and_then(Value::as_str).map(str::to_owned))
            .collect()
    } else {
        vec![file.to_owned()]
    };
    let Some(first) = files.first() else {
        return Err("Nothing is waiting to be skipped.".to_owned());
    };
    if file != "*" {
        let named = job
            .as_ref()
            .and_then(|job| job.get("files"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|one| one.get("file").and_then(Value::as_str) == Some(file));
        if named.is_some_and(|one| one.get("state") != Some(&json!("failed"))) {
            return Err("Edit is still bringing this in by itself: it comes in once the connection is back.".to_owned());
        }
    }
    let project = waiting_for(app, id, first)?;
    let others = project
        .script
        .iter()
        .flat_map(|script| &script.blocks)
        .any(|block| {
            matches!(block, ScriptBlock::Footage { file: own, .. } if !files.contains(own))
                && !gone_without(block)
        });
    if !others {
        return Err(
            "That's the only footage in the script: give another link for it instead.".to_owned(),
        );
    }
    let name_of = |one: &str| -> String {
        job.as_ref()
            .and_then(|job| job.get("files"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|entry| entry.get("file").and_then(Value::as_str) == Some(one))
            .and_then(|entry| entry.get("name").and_then(Value::as_str))
            .map_or_else(|| one.to_owned(), str::to_owned)
    };
    update_script(app, id, |edited| {
        for block in edited
            .script
            .iter_mut()
            .flat_map(|script| &mut script.blocks)
        {
            let skip = matches!(block, ScriptBlock::Footage { file: own, .. } if files.contains(own))
                && !gone_without(block);
            if let (
                true,
                ScriptBlock::Footage {
                    file: own, notes, ..
                },
            ) = (skip, block)
            {
                notes.push(format!("{GONE_WITHOUT_NOTE}{}", name_of(own)));
            }
        }
        Ok(())
    })?;
    diag::info(
        "script",
        &format!(
            "{}: going on without {}, as asked",
            project.name,
            files.join(", ")
        ),
    );
    start(app, id, false);
    Ok(())
}

// ---------------------------------------------------------------------------
// The narration hold.

fn holds_file(home: &Path) -> PathBuf {
    home.join("narration-holds.json")
}

// All projects share this file. Serialize read-modify-write, including
// an add-on creating its first hold while another project is approved.
static HOLDS: Mutex<()> = Mutex::new(());

fn read_holds(home: &Path) -> Result<Map<String, Value>, String> {
    match std::fs::read(holds_file(home)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(e) => Err(format!("Can't read narration-holds.json: {e}")),
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| format!("Can't read narration-holds.json: {e}")),
    }
}

fn on_hold(holds: &Map<String, Value>, project: &str) -> Option<Value> {
    let row = holds.get(project)?;
    if row.get("approved_ms").is_some_and(Value::is_u64) {
        None
    } else if row.get("since_ms").is_some_and(Value::is_u64) {
        Some(row.clone())
    } else {
        Some(hold_error("The saved narration hold is incomplete."))
    }
}

fn hold_error(reason: &str) -> Value {
    diag::warn("script", reason);
    json!({"since_ms":now_ms(), "error":reason})
}

fn write_holds(home: &Path, holds: &Map<String, Value>) -> Result<(), String> {
    let text = serde_json::to_string_pretty(&Value::Object(holds.clone()))
        .map_err(|error| error.to_string())?;
    write_atomic(&holds_file(home), text.as_bytes()).map_err(|error| error.to_string())
}

/// Project `project`'s hold while it's on.
pub fn hold_of(home: &Path, project: &str) -> Option<Value> {
    let _lock = HOLDS.lock();
    match read_holds(home) {
        Ok(holds) => on_hold(&holds, project),
        Err(error) => Some(hold_error(&error)),
    }
}

/// Whether project `project`'s narration is held.
pub fn held(home: &Path, project: &str) -> bool {
    hold_of(home, project).is_some()
}

/// Holds the project's narration (again, after a yes).
pub fn hold(home: &Path, project: &str) -> Result<(), String> {
    let _lock = HOLDS.lock();
    let mut holds = read_holds(home)?;
    if holds
        .get(project)
        .is_none_or(|found| found.get("approved_ms").is_some())
    {
        holds.insert(project.to_owned(), json!({"since_ms": now_ms()}));
    }
    write_holds(home, &holds)
}

/// The person's yes: the hold ends and stays ended for this project.
pub fn approve(home: &Path, project: &str) -> Result<(), String> {
    approve_draft(home, project, None)
}

/// Releasing an agent draft must not clear a newer hold or another turn's lines.
/// The explicit approval button still acts on the current project.
pub(crate) fn approve_draft(
    home: &Path,
    project: &str,
    expected: Option<&Value>,
) -> Result<(), String> {
    let _lock = HOLDS.lock();
    let mut holds = read_holds(home)?;
    if expected
        .is_some_and(|prior| holds.get(project) != Some(prior) || prior.get("error").is_some())
    {
        return Err(
            "The narration draft changed. Review the new lines before generating voice.".into(),
        );
    }
    let since = holds
        .get(project)
        .and_then(|found| found.get("since_ms"))
        .and_then(Value::as_u64)
        .unwrap_or_else(now_ms);
    holds.insert(
        project.to_owned(),
        json!({"since_ms": since, "approved_ms": now_ms()}),
    );
    write_holds(home, &holds)
}

/// The lines drafted for approval in the person's `turn`th message (generate_voiceover asked under a hold).
pub fn drafted(home: &Path, project: &str, turn: usize, lines: &[String]) -> Result<(), String> {
    let _lock = HOLDS.lock();
    let mut holds = read_holds(home)?;
    let mut hold = holds
        .get(project)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_else(|| {
            let mut fresh = Map::new();
            fresh.insert("since_ms".to_owned(), json!(now_ms()));
            fresh
        });
    hold.insert("drafted_turn".to_owned(), json!(turn));
    hold.insert("lines".to_owned(), json!(lines));
    holds.insert(project.to_owned(), Value::Object(hold));
    write_holds(home, &holds)
}

/// The project's hold, its channel's `narration-approval` add-on counted (a project it never approved is held).
pub fn held_for(home: &Path, project: &Project) -> Option<Value> {
    let _lock = HOLDS.lock();
    let mut holds = match read_holds(home) {
        Ok(holds) => holds,
        Err(error) => return Some(hold_error(&error)),
    };
    if holds.contains_key(&project.id) || !crate::addons::has(project, "narration-approval") {
        return on_hold(&holds, &project.id);
    }
    let pending = json!({"since_ms":now_ms()});
    holds.insert(project.id.clone(), pending.clone());
    match write_holds(home, &holds) {
        Ok(()) => Some(pending),
        Err(error) => Some(hold_error(&error)),
    }
}

// ---------------------------------------------------------------------------
// The Doc read again (script_pull.ts).

fn plain(label: &str) -> String {
    label.replace('‑', "-").split_whitespace().collect()
}

fn words(text: &str) -> HashSet<String> {
    text.to_lowercase()
        .split(|char: char| !(char.is_alphanumeric() || char == '\''))
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether a Doc block is the script block, changed or not.
fn same(was: &ScriptBlock, now: &ScriptBlock) -> bool {
    match (was, now) {
        (
            ScriptBlock::Footage {
                file: a,
                label: la,
                start: sa,
                end: ea,
                ..
            },
            ScriptBlock::Footage {
                file: b,
                label: lb,
                start: sb,
                end: eb,
                ..
            },
        ) => a == b && (plain(la) == plain(lb) || (sa < eb && sb < ea)),
        (ScriptBlock::Narration { text: a, .. }, ScriptBlock::Narration { text: b, .. }) => {
            if a.trim() == b.trim() {
                return true;
            }
            let (a, b) = (words(a), words(b));
            let shared = a.iter().filter(|word| b.contains(*word)).count();
            #[allow(clippy::cast_precision_loss)]
            let share = shared as f64 / a.len().max(b.len()).max(1) as f64;
            share >= 0.5
        }
        _ => false,
    }
}

/// The script's blocks paired with the Doc's, in order (the longest run of matches): (script index, Doc index).
pub fn pair(was: &[ScriptBlock], now: &[ScriptBlock]) -> Vec<(usize, usize)> {
    let width = now.len() + 1;
    let mut longest = vec![0_usize; (was.len() + 1) * width];
    let at = |i: usize, j: usize| i * width + j;
    for i in (0..was.len()).rev() {
        for j in (0..now.len()).rev() {
            let value = match (was.get(i), now.get(j)) {
                (Some(a), Some(b)) if same(a, b) => {
                    longest.get(at(i + 1, j + 1)).copied().unwrap_or(0) + 1
                }
                _ => longest
                    .get(at(i + 1, j))
                    .copied()
                    .unwrap_or(0)
                    .max(longest.get(at(i, j + 1)).copied().unwrap_or(0)),
            };
            if let Some(cell) = longest.get_mut(at(i, j)) {
                *cell = value;
            }
        }
    }
    let cell = |i: usize, j: usize| longest.get(at(i, j)).copied().unwrap_or(0);
    let mut pairs = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < was.len() && j < now.len() {
        let matched = match (was.get(i), now.get(j)) {
            (Some(a), Some(b)) => same(a, b) && cell(i, j) == cell(i + 1, j + 1) + 1,
            _ => false,
        };
        if matched {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if cell(i + 1, j) >= cell(i, j + 1) {
            i += 1;
        } else {
            j += 1;
        }
    }
    pairs
}

fn whole(label: &str) -> bool {
    preview::reused_label(label) || label == preview::WHOLE_SOURCE
}

fn range_changed(was: &ScriptBlock, now: &ScriptBlock) -> bool {
    match (was, now) {
        (
            ScriptBlock::Footage {
                label,
                start: sa,
                end: ea,
                words: wa,
                ..
            },
            ScriptBlock::Footage {
                start: sb,
                end: eb,
                words: wb,
                ..
            },
        ) => !whole(label) && (sa != sb || ea != eb || wa != wb),
        _ => false,
    }
}

fn named(block: &ScriptBlock) -> String {
    match block {
        ScriptBlock::Footage { label, .. } => format!("footage {label}"),
        ScriptBlock::Narration { text, .. } => {
            let head: String = text.chars().take(80).collect();
            let more = if text.chars().count() > 80 { "…" } else { "" };
            format!("\"{head}{more}\"")
        }
    }
}

fn clip_of(block: &ScriptBlock) -> Value {
    match block {
        ScriptBlock::Footage { clip, .. } | ScriptBlock::Narration { clip, .. } => json!(clip),
    }
}

fn clock(seconds: f64) -> String {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let whole = seconds.max(0.0).floor() as u64;
    let (h, m, s) = (whole / 3600, (whole % 3600) / 60, whole % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Why a range's footage can't play all of start–end (what was downloaded covers less), or `None`.
fn beyond(project: &Project, block: &ScriptBlock, start: f64, end: f64) -> Option<String> {
    let ScriptBlock::Footage {
        media, media_start, ..
    } = block
    else {
        return None;
    };
    let media = project.media(media.as_deref()?)?;
    let from = media_start.unwrap_or(0.0);
    let to = from + media.duration;
    if start >= from - 0.05 && end <= to + 0.05 {
        return None;
    }
    Some(format!(
        "the footage downloaded covers {}-{} of the file: the rest needs downloading",
        clock(from),
        clock(to)
    ))
}

/// What changed between the script and the Doc as it is now.
pub fn compare(project: &Project, now: &[ScriptBlock]) -> Value {
    let was: &[ScriptBlock] = project.script.as_ref().map_or(&[], |script| &script.blocks);
    let doc = project
        .script
        .as_ref()
        .and_then(|script| script.source.clone())
        .unwrap_or_default();
    let pairs = pair(was, now);
    let paired: HashSet<usize> = pairs.iter().map(|(i, _)| *i).collect();
    let taken: HashSet<usize> = pairs.iter().map(|(_, j)| *j).collect();
    let (mut ranges, mut narration, mut added, mut removed) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (i, j) in &pairs {
        let (Some(a), Some(b)) = (was.get(*i), now.get(*j)) else {
            continue;
        };
        if let (
            ScriptBlock::Footage {
                label: was_label, ..
            },
            ScriptBlock::Footage {
                label,
                start,
                end,
                words,
                ..
            },
        ) = (a, b)
        {
            if range_changed(a, b) {
                let mut range =
                    json!({"clip": clip_of(a), "was": was_label, "now": label, "words": words});
                if let Some(past) = beyond(project, a, *start, *end) {
                    crate::script::store::object(&mut range)
                        .insert("beyond".to_owned(), json!(past));
                }
                ranges.push(range);
            }
        }
        if let (
            ScriptBlock::Narration { text: was_text, .. },
            ScriptBlock::Narration { text, .. },
        ) = (a, b)
        {
            if was_text.trim() != text.trim() {
                narration.push(json!({"clip": clip_of(a), "was": was_text, "now": text}));
            }
        }
    }
    for (i, block) in was.iter().enumerate() {
        if !paired.contains(&i) {
            removed.push(json!({"clip": clip_of(block), "block": named(block)}));
        }
    }
    for (j, block) in now.iter().enumerate() {
        if taken.contains(&j) {
            continue;
        }
        let before = pairs
            .iter()
            .rev()
            .find(|(_, k)| *k < j)
            .and_then(|(i, _)| was.get(*i))
            .map(named);
        added.push(json!({"after": before, "block": named(block)}));
    }
    json!({"doc": doc, "ranges": ranges, "narration": narration, "added": added, "removed": removed})
}

/// The Doc's blocks as they are now.
async fn read_doc(app: &App, doc: &str) -> Result<Vec<ScriptBlock>, String> {
    let (html, title) = preview::fetch_doc(app, doc).await?;
    let parsed = preview::join_cases(
        app,
        preview::parse(&html),
        HashSet::from([doc.to_owned()]),
        0,
    )
    .await?;
    if !parsed
        .blocks
        .iter()
        .any(|block| matches!(block, ScriptBlock::Footage { .. }))
    {
        let title = if title.is_empty() {
            "The Doc".to_owned()
        } else {
            title
        };
        return Err(format!("{title} has no linked footage ranges now."));
    }
    Ok(parsed.blocks)
}

/// What the editor's bar shows: the Doc read at most once a minute; an edit not made from a Doc has nothing.
pub async fn changes(app: &App, id: &str) -> Result<Value, String> {
    let live = app.store.get(id).ok_or("no such project")?;
    let source = live
        .project
        .script
        .as_ref()
        .and_then(|script| script.source.clone())
        .unwrap_or_default();
    let Some(doc) = preview::doc_id(&source) else {
        return Ok(json!({"doc": "", "ranges": [], "narration": [], "added": [], "removed": []}));
    };
    let kept = app.project_scripts.checked.lock().get(id).cloned();
    let blocks = match kept {
        Some((at, kept_doc, blocks))
            if kept_doc == doc && now_ms().saturating_sub(at) <= CHECK_MS =>
        {
            blocks
        }
        _ => {
            let blocks = read_doc(app, &doc).await?;
            app.project_scripts
                .checked
                .lock()
                .insert(id.to_owned(), (now_ms(), doc, blocks.clone()));
            blocks
        }
    };
    Ok(compare(&live.project, &blocks))
}

/// Dec 18: pulling a Doc in the Rust port saved its new ranges but left the timeline on the old cuts.
pub async fn pull(app: &Arc<App>, id: &str, apply: bool) -> Result<Value, String> {
    let live = app.store.get(id).ok_or("no such project")?;
    let source = live
        .project
        .script
        .as_ref()
        .and_then(|script| script.source.clone())
        .unwrap_or_default();
    let doc = preview::doc_id(&source)
        .ok_or("This edit wasn't made from a script Doc, so there's nothing to pull.")?;
    let now = read_doc(app, &doc).await?;
    app.project_scripts
        .checked
        .lock()
        .insert(id.to_owned(), (now_ms(), doc, now.clone()));
    if !apply {
        return Ok(compare(&live.project, &now));
    }
    apply_doc(app, id, &live.project, &now).await
}

async fn apply_doc(
    app: &Arc<App>,
    id: &str,
    original: &Project,
    now: &[ScriptBlock],
) -> Result<Value, String> {
    let was = original
        .script
        .as_ref()
        .map_or(&[][..], |script| script.blocks.as_slice());
    let pairs = pair(was, now);
    let mut widened = HashMap::new();
    for &(i, j) in &pairs {
        let (
            Some(
                old @ ScriptBlock::Footage {
                    file,
                    clip: Some(clip),
                    label,
                    ..
                },
            ),
            Some(ScriptBlock::Footage {
                start,
                end,
                label: new_label,
                ..
            }),
        ) = (was.get(i), now.get(j))
        else {
            continue;
        };
        if whole(label) || beyond(original, old, *start, *end).is_none() {
            continue;
        }
        match crate::script_import::widen_range(app, id, original, file, *start, *end).await {
            Ok(Some((media, excerpt))) => {
                widened.insert(clip.clone(), (media, excerpt, new_label));
            }
            Ok(None) => {}
            Err(error) => crate::diag::warn(
                "script",
                &format!("{id}: {new_label} needs more footage: {error}"),
            ),
        }
    }
    let revise = |project: &mut Project| {
        let mut touched = HashSet::new();
        let mut footage = Vec::new();
        for block in was {
            let ScriptBlock::Footage {
                clip: Some(clip),
                media: Some(old),
                media_start,
                ..
            } = block
            else {
                continue;
            };
            let Some((media, excerpt, label)) = widened.get(clip) else {
                continue;
            };
            if switch_excerpt(
                project,
                clip,
                old,
                media,
                media_start.unwrap_or(0.0),
                excerpt.from,
            ) {
                touched.insert(clip.clone());
                footage.push(json!({
                    "clip": clip, "range": label, "media": media,
                    "covers": format!("{}-{}", clock(excerpt.from), clock(excerpt.to)),
                }));
            }
        }
        let report = compare(project, now);
        if let Some(script) = project.script.as_mut() {
            for &(i, j) in &pairs {
                let (Some(old), Some(new)) = (was.get(i), now.get(j)) else {
                    continue;
                };
                if !range_changed(old, new) {
                    continue;
                }
                let (
                    Some(ScriptBlock::Footage {
                        clip,
                        url,
                        label,
                        start,
                        end,
                        notes,
                        words,
                        cut,
                        ..
                    }),
                    ScriptBlock::Footage {
                        url: new_url,
                        label: new_label,
                        start: new_start,
                        end: new_end,
                        notes: new_notes,
                        words: new_words,
                        ..
                    },
                ) = (script.blocks.get_mut(i), new)
                else {
                    continue;
                };
                url.clone_from(new_url);
                label.clone_from(new_label);
                *start = *new_start;
                *end = *new_end;
                notes.clone_from(new_notes);
                words.clone_from(new_words);
                *cut = None;
                touched.extend(clip.iter().cloned());
            }
        }
        (report, touched, footage)
    };
    // The words of the new ranges come first, on a copy: transcribing takes a while, and the new times and the cuts
    // they make are one save. Saved apart, a cut that couldn't be made left the script saying the shot was shorter
    // and the timeline with the old one, and pulling again found nothing to change (Dec 21).
    let mut ahead = (*app.store.get(id).ok_or("no such project")?.project).clone();
    let (_, touched, _) = revise(&mut ahead);
    let heard = crate::script_import::hear(app, &ahead, Some(&touched)).await;
    let (_, report) = app.store.update(id, "agent", |project| {
        if project.script != original.script {
            return Err("The script changed while pulling the Doc. Pull it again.".into());
        }
        let (mut report, touched, footage) = revise(project);
        if !footage.is_empty() {
            crate::script::store::object(&mut report).insert("footage".into(), json!(footage));
        }
        if !touched.is_empty() {
            let recut = crate::script_import::recut(project, &heard, Some(&touched));
            crate::script::store::object(&mut report).insert("recut".into(), json!(recut));
        }
        Ok(report)
    })?;
    Ok(report)
}

fn switch_excerpt(
    project: &mut Project,
    clip: &str,
    old: &str,
    new: &str,
    old_from: f64,
    new_from: f64,
) -> bool {
    let Some(picture) = project
        .clip(clip)
        .filter(|picture| picture.media_id() == Some(old))
    else {
        return false;
    };
    let link = picture.link.clone();
    let partners: HashSet<_> = project
        .clips
        .iter()
        .filter(|other| {
            (other.id == clip || (link.is_some() && other.link == link))
                && other.media_id().is_some_and(|media| {
                    crate::captions_core::sound_source_id(project, media) == old
                })
        })
        .map(|other| other.id.clone())
        .collect();
    for other in &mut project.clips {
        if partners.contains(&other.id) {
            match &mut other.content {
                edit_core::ClipContent::Video {
                    media, source_in, ..
                }
                | edit_core::ClipContent::Audio {
                    media, source_in, ..
                } => {
                    *media = new.to_owned();
                    *source_in = (*source_in + old_from - new_from).max(0.0);
                }
                _ => {}
            }
        }
    }
    if let Some(script) = project.script.as_mut() {
        for block in &mut script.blocks {
            if let ScriptBlock::Footage {
                clip: Some(id),
                media,
                media_start,
                ..
            } = block
            {
                if id == clip {
                    *media = Some(new.to_owned());
                    *media_start = Some(new_from);
                }
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[allow(clippy::unwrap_used)]
    async fn applying_doc_ranges_recuts_only_the_changed_footage() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let live = app
            .store
            .create_as(
                "Doc edit",
                edit_core::Style::Bodycam,
                Default::default(),
                true,
            )
            .unwrap();
        let id = &live.project.id;
        let (live, ()) = app.store.update(id, "agent", |project| {
            project.media = serde_json::from_value(json!([
                {"id":"m","name":"Source","path":"source.mp4","kind":"video","duration":100}
            ])).unwrap();
            let frames = i64::from(project.settings.fps);
            project.clips = serde_json::from_value(json!([
                {"type":"video","media":"m","link":"pair","id":"picture","track":"v1","start":0,"duration":2*frames,"source_in":10},
                {"type":"audio","media":"m","link":"pair","id":"sound","track":"a4","start":0,"duration":2*frames,"source_in":10},
                {"type":"video","media":"m","id":"next","track":"v1","start":2*frames,"duration":frames,"source_in":20}
            ])).unwrap();
            project.script = Some(edit_core::Script {
                source: None,
                blocks: serde_json::from_value(json!([
                    {"kind":"footage","file":"f","url":"url","label":"first","start":10,"end":12,"clip":"picture","media":"m"},
                    {"kind":"footage","file":"f","url":"url","label":"second","start":20,"end":21,"clip":"next","media":"m"}
                ])).unwrap(),
            });
            Ok(())
        }).unwrap();
        let mut revised = live.project.script.as_ref().unwrap().blocks.clone();
        if let Some(ScriptBlock::Footage { end, .. }) = revised.first_mut() {
            *end = 14.0;
        }
        let report = apply_doc(&app, id, &live.project, &revised).await.unwrap();
        assert_eq!(
            report.get("recut").and_then(Value::as_array).unwrap().len(),
            1
        );
        let updated = app.store.get(id).unwrap().project;
        let picture = updated.clip("picture").unwrap();
        assert_eq!(
            picture.duration,
            live.project.clip("picture").unwrap().duration * 2
        );
        assert_eq!(updated.clip("sound").unwrap().duration, picture.duration);
        assert_eq!(updated.clip("next").unwrap().start, picture.end());
        assert_eq!(
            updated.clip("next").unwrap().duration,
            live.project.clip("next").unwrap().duration
        );
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used)]
    async fn a_doc_cut_that_cant_be_made_is_still_there_to_pull_again() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let live = app
            .store
            .create_as(
                "Doc edit",
                edit_core::Style::Bodycam,
                Default::default(),
                true,
            )
            .unwrap();
        let id = &live.project.id;
        let (live, ()) = app.store.update(id, "agent", |project| {
            project.media = serde_json::from_value(json!([
                {"id":"m","name":"Source","path":"source.mp4","kind":"video","duration":100}
            ])).unwrap();
            project.settings.fps = 30;
            // Cut to its first second, the shot pulls the second title back onto the first.
            project.clips = serde_json::from_value(json!([
                {"type":"video","media":"m","id":"picture","track":"v1","start":0,"duration":60,"source_in":10},
                {"type":"text","text":"One","id":"one","track":"v2","start":10,"duration":10},
                {"type":"text","text":"Two","id":"two","track":"v2","start":40,"duration":10}
            ])).unwrap();
            project.script = Some(edit_core::Script {
                source: None,
                blocks: serde_json::from_value(json!([
                    {"kind":"footage","file":"f","url":"url","label":"first","start":10,"end":12,"clip":"picture","media":"m"}
                ])).unwrap(),
            });
            Ok(())
        }).unwrap();
        let mut revised = live.project.script.as_ref().unwrap().blocks.clone();
        if let Some(ScriptBlock::Footage { end, .. }) = revised.first_mut() {
            *end = 11.0;
        }
        let why = apply_doc(&app, id, &live.project, &revised)
            .await
            .unwrap_err();
        assert!(why.contains("overlap"), "{why}");
        // Nothing of it was saved, so the Doc still differs and the next pull tries the same cut.
        let kept = app.store.get(id).unwrap().project;
        assert_eq!(kept.script, live.project.script);
        assert_eq!(kept.clip("picture").unwrap().duration, 60);
        app.store
            .update(id, "user", |project| {
                project.clips.retain(|clip| clip.id != "one");
                Ok(())
            })
            .unwrap();
        let now = app.store.get(id).unwrap().project;
        let report = apply_doc(&app, id, &now, &revised).await.unwrap();
        assert_eq!(
            report.get("recut").and_then(Value::as_array).unwrap().len(),
            1
        );
        let updated = app.store.get(id).unwrap().project;
        assert_eq!(updated.clip("picture").unwrap().duration, 30);
        assert_eq!(updated.clip("two").unwrap().start, 10);
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn wider_excerpt_switches_the_picture_and_its_linked_sound() {
        let mut project = Project::new("p".into(), "Doc edit".into(), Default::default());
        project.clips = serde_json::from_value(json!([
            {"type":"video","media":"old","link":"pair","id":"picture","track":"v1","start":0,"duration":30,"source_in":2},
            {"type":"audio","media":"old","link":"pair","id":"sound","track":"a4","start":0,"duration":30,"source_in":2},
            {"type":"video","media":"old","id":"other","track":"v1","start":30,"duration":30,"source_in":2}
        ])).unwrap();
        assert!(switch_excerpt(
            &mut project,
            "picture",
            "old",
            "wide",
            10.0,
            6.0
        ));
        assert_eq!(project.clip("picture").unwrap().media_id(), Some("wide"));
        assert_eq!(project.clip("sound").unwrap().media_id(), Some("wide"));
        assert_eq!(project.clip("other").unwrap().media_id(), Some("old"));
        assert_eq!(
            serde_json::to_value(project.clip("sound").unwrap())
                .unwrap()
                .get("source_in"),
            Some(&json!(6.0))
        );
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn unreadable_holds_block_speech_and_preserve_other_projects_until_repaired() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let file = holds_file(home);
        let p = Project::new(
            "first".into(),
            "Test".into(),
            edit_core::Settings::default(),
        );
        assert!(held_for(home, &p).is_none());
        hold(home, "first").unwrap();
        hold(home, "second").unwrap();
        let saved = std::fs::read(&file).unwrap();
        std::fs::write(&file, "{").unwrap();
        assert!(held_for(home, &p).is_some());
        assert!(approve(home, "first").is_err());
        assert!(hold(home, "next").is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{");
        std::fs::write(&file, saved).unwrap();
        approve(home, "first").unwrap();
        assert!(held_for(home, &p).is_none());
        assert!(held(home, "second"));
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn approving_an_older_draft_never_releases_a_newer_one() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        hold(home, "edit").unwrap();
        drafted(home, "edit", 1, &["Original".into()]).unwrap();
        let old = hold_of(home, "edit").unwrap();
        drafted(home, "edit", 2, &["Revised".into()]).unwrap();
        assert!(approve_draft(home, "edit", Some(&old)).is_err());
        let new = hold_of(home, "edit").unwrap();
        approve_draft(home, "edit", Some(&new)).unwrap();
        assert!(!held(home, "edit"));
    }

    #[test]
    fn a_script_source_is_read_by_either_name() {
        assert_eq!(script_of_source("script:s1"), Some("s1"));
        assert_eq!(script_of_source("writer:s1"), Some("s1"));
        assert_eq!(
            script_of_source("https://docs.google.com/document/d/x"),
            None
        );
    }
}
