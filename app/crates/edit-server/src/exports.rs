//! Exports (apps/server/src/exports.ts, export_folder.ts), with the engine
//! in-process: the plan, the render and the file are `edit_engine::render`'s
//! own calls on a thread of their own, never a job handed across a bridge.
//! Its row in the job table (`export:<project>`) is written as it starts, so
//! a restart can tell what was cut short; the page hears it go
//! (`{type: "export", id, state, progress, path}`) and the `edit` command's
//! feed hears it start and end. A finished file is listed in
//! `<home>/exports.json`, the file the Bun server keeps too.
//!
//! Slice 1 renders on this machine, one export a project at a time (a new
//! one takes the running one's place). The encoder queue, waiting for
//! graphics and map shots, the cloud copy, shares, watermarks, languages and
//! Drive come over in Slice 3 (MIGRATION.md).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use edit_core::{Media, Project};
use edit_engine::export::ExportOptions;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::files::{is_file, now_ms, user_home, write_atomic};
use crate::jobs::{key_of, Job, Resume, Resumers, State};
use crate::App;

/// Whole exports a project keeps listed, and parts of it (spans, stretches), apart.
const KEEP_LISTED: usize = 30;
const KEEP_PARTS: usize = 200;
/// Ended exports remembered for the dialog and `GET …/export`.
const KEEP_RECENT: usize = 20;
/// The page hears a running export's progress at most this often.
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

/// A finished export, kept per project in `<home>/exports.json` (exports.ts `ExportRecord`).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct ExportRecord {
    pub path: String,
    pub name: String,
    pub finished_ms: u64,
    pub seconds: f64,
    pub bytes: Option<u64>,
    pub frames: i64,
    pub whole: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<i64>,
    pub format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fresh_fps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitles: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeline: Option<String>,
    #[serde(rename = "cloudKey", default, skip_serializing_if = "Option::is_none")]
    pub cloud_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Fields this server doesn't know yet, kept as they were read.
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

/// An export's state as the dialog shows it (exports.ts `ExportActivity`, the fields Slice 1 has).
#[derive(Clone, Debug, Serialize)]
pub struct Activity {
    pub id: String,
    pub name: String,
    pub path: String,
    pub state: &'static str,
    pub progress: f64,
    pub updated_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

struct Running {
    stop: Arc<AtomicBool>,
    /// Which start this is: a later one for the project takes its place.
    run: u64,
}

#[derive(Default)]
pub struct Exports {
    running: Mutex<HashMap<String, Running>>,
    recent: Mutex<HashMap<String, Activity>>,
    /// exports.json is read, changed and written under this.
    records: Mutex<()>,
    runs: Mutex<u64>,
}

/// What the page and `GET …/export` say of an export.
pub fn shown(activity: &Activity) -> Value {
    let mut out =
        json!({ "state": activity.state, "progress": activity.progress, "path": activity.path });
    if let (Some(error), Some(map)) = (&activity.error, out.as_object_mut()) {
        map.insert("error".to_owned(), Value::String(error.clone()));
    }
    out
}

impl Exports {
    /// Whether project `id` has an export rendering.
    pub fn busy(&self, id: &str) -> bool {
        self.running.lock().contains_key(id)
    }

    /// The projects with an export rendering.
    pub fn running(&self) -> Vec<String> {
        self.running.lock().keys().cloned().collect()
    }

    /// Project `id`'s export now, or its last one's outcome.
    pub fn now(&self, id: &str) -> Option<Activity> {
        self.recent.lock().get(id).cloned()
    }

    /// Stops project `id`'s export; false when none is running.
    pub fn cancel(&self, id: &str) -> bool {
        match self.running.lock().get(id) {
            Some(running) => {
                running.stop.store(true, Ordering::Release);
                true
            }
            None => false,
        }
    }

    /// Stops every export (the server is quitting).
    pub fn stop_all(&self) {
        for running in self.running.lock().values() {
            running.stop.store(true, Ordering::Release);
        }
    }

    /// Project `id`'s exports, newest first, each saying whether its file is still there.
    pub fn list(&self, home: &Path, id: &str) -> Vec<(ExportRecord, bool)> {
        let records = {
            let _held = self.records.lock();
            read_records(home)
        };
        let mut own = records.get(id).cloned().unwrap_or_default();
        own.reverse();
        own.into_iter()
            .map(|record| {
                let missing = !Path::new(&record.path).exists() && record.cloud_key.is_none();
                (record, missing)
            })
            .collect()
    }

    fn remember(&self, home: &Path, id: &str, record: ExportRecord) {
        let _held = self.records.lock();
        let mut records = read_records(home);
        let mut own: Vec<ExportRecord> = records
            .remove(id)
            .unwrap_or_default()
            .into_iter()
            .filter(|one| one.path != record.path)
            .collect();
        own.push(record);
        let whole: Vec<usize> = own
            .iter()
            .enumerate()
            .filter(|(_, one)| one.whole)
            .map(|(at, _)| at)
            .collect();
        let parts: Vec<usize> = own
            .iter()
            .enumerate()
            .filter(|(_, one)| !one.whole)
            .map(|(at, _)| at)
            .collect();
        let kept: Vec<usize> = whole
            .iter()
            .skip(whole.len().saturating_sub(KEEP_LISTED))
            .chain(parts.iter().skip(parts.len().saturating_sub(KEEP_PARTS)))
            .copied()
            .collect();
        let own: Vec<ExportRecord> = own
            .into_iter()
            .enumerate()
            .filter(|(at, _)| kept.contains(at))
            .map(|(_, one)| one)
            .collect();
        records.insert(id.to_owned(), own);
        let mut text = Vec::new();
        let mut writer = serde_json::Serializer::with_formatter(
            &mut text,
            serde_json::ser::PrettyFormatter::with_indent(b" "),
        );
        let written = records
            .serialize(&mut writer)
            .map_err(|error| error.to_string())
            .and_then(|()| {
                write_atomic(&home.join("exports.json"), &text).map_err(|error| error.to_string())
            });
        if let Err(error) = written {
            crate::diag::warn("export", &format!("couldn't list {}: {error}", id));
        }
    }

    fn note(&self, activity: Activity) {
        let mut recent = self.recent.lock();
        recent.insert(activity.id.clone(), activity);
        let mut ended: Vec<(u64, String)> = recent
            .values()
            .filter(|one| one.state != "queued" && one.state != "running")
            .map(|one| (one.updated_ms, one.id.clone()))
            .collect();
        ended.sort_by(|a, b| b.cmp(a));
        for (_, old) in ended.into_iter().skip(KEEP_RECENT) {
            recent.remove(&old);
        }
    }
}

/// `<home>/exports.json`: each project's exports, oldest first.
fn read_records(home: &Path) -> std::collections::BTreeMap<String, Vec<ExportRecord>> {
    std::fs::read_to_string(home.join("exports.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Map<String, Value>>(&text).ok())
        .map(|records| {
            records
                .into_iter()
                .map(|(id, list)| {
                    let list = match list {
                        Value::Array(rows) => rows
                            .into_iter()
                            .filter_map(|row| serde_json::from_value(row).ok())
                            .collect(),
                        _ => Vec::new(),
                    };
                    (id, list)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The engine's defaults with what was asked over them, field by field (routes.ts: `{...exportDefaults(), ...asked}`).
pub fn options_of(asked: Option<&Value>) -> Result<ExportOptions, String> {
    let mut options =
        serde_json::to_value(ExportOptions::default()).map_err(|error| error.to_string())?;
    if let (Some(Value::Object(asked)), Some(options)) = (asked, options.as_object_mut()) {
        for (key, value) in asked {
            options.insert(key.clone(), value.clone());
        }
    }
    serde_json::from_value(options).map_err(|error| error.to_string())
}

/// ~/Movies/Edit, or ~/Videos/Edit where Movies isn't a folder (paths.ts `defaultExportsDir`).
pub fn default_exports_dir() -> PathBuf {
    let home = user_home();
    let movies = home.join("Movies");
    if movies.is_dir() {
        movies.join("Edit")
    } else {
        home.join("Videos").join("Edit")
    }
}

/// The folder exports go to: the one saved in Settings (`export-folder.json`), else the suggestion.
pub fn exports_dir(home: &Path) -> PathBuf {
    std::fs::read_to_string(home.join("export-folder.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|saved| saved.get("path").and_then(Value::as_str).map(PathBuf::from))
        .filter(|path| path.is_dir())
        .unwrap_or_else(default_exports_dir)
}

/// `<exports folder>/<name>.mp4`, the name kept to letters, digits, spaces, `-` and `_`.
pub fn default_export_path(home: &Path, project: &Project) -> PathBuf {
    let safe: String = project
        .name
        .chars()
        .map(|char| {
            if char.is_alphanumeric() || " -_".contains(char) {
                char
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = safe.trim();
    exports_dir(home).join(format!(
        "{}.mp4",
        if trimmed.is_empty() { "Edit" } else { trimmed }
    ))
}

/// The exported timeline's fingerprint: an edit since makes the project "not exported".
pub fn timeline_hash(json: &str) -> String {
    Sha256::digest(json.as_bytes())
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// What a media is, for the keys of its chunks (exports.ts `contentOf`): a graphic by its code, cloud footage by its source while its original is what's read.
fn content_of(media: &Media) -> Option<String> {
    let picture = format!("{}x{}", media.width, media.height);
    if let Some(effect) = &media.effect {
        let key = media.effect_key.as_ref()?;
        let alpha = if media.stacked_alpha {
            "stacked"
        } else {
            "whole"
        };
        return Some(format!("effect:{effect}:{key}:{alpha}:{picture}"));
    }
    let cloud = media.cloud.as_ref()?;
    if cloud.source.is_empty() || cloud.original.is_empty() || cloud.size == 0 {
        return None;
    }
    let is_it = if media.path.contains("://") {
        media.path.contains(&cloud.original)
    } else {
        std::fs::metadata(&media.path).is_ok_and(|meta| meta.len() == cloud.size)
    };
    is_it.then(|| format!("cloud:{}:{}:{picture}", cloud.source, cloud.size))
}

fn contents_of(project: &Project) -> HashMap<String, String> {
    project
        .media
        .iter()
        .filter_map(|media| content_of(media).map(|content| (media.id.clone(), content)))
        .collect()
}

fn format_name(options: &ExportOptions) -> String {
    serde_json::to_value(options.format)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "h264".to_owned())
}

/// Says an export's state to the page; the `edit` command's feed hears it from that event (events.rs `attach`).
fn tell(
    app: &App,
    project: &Project,
    path: &str,
    state: &'static str,
    progress: f64,
    error: Option<&str>,
) {
    let mut event = json!({ "type": "export", "id": project.id, "state": state, "progress": progress, "path": path });
    if let (Some(error), Some(map)) = (error, event.as_object_mut()) {
        map.insert("error".to_owned(), Value::String(error.to_owned()));
    }
    app.store.events.emit_value(&event);
    app.exports.note(Activity {
        id: project.id.clone(),
        name: project.name.clone(),
        path: path.to_owned(),
        state,
        progress,
        updated_ms: now_ms(),
        error: error.map(str::to_owned),
    });
}

/// Starts exporting project `id` as it is now to `output` (its format's extension added); answers the file it writes.
pub fn start(
    app: &Arc<App>,
    id: &str,
    options: ExportOptions,
    output: &Path,
) -> Result<PathBuf, String> {
    let live = app
        .store
        .get(id)
        .ok_or_else(|| "no such project".to_owned())?;
    start_from(
        app,
        (*live.project).clone(),
        Some(live.rev),
        timeline_hash(&live.json),
        options,
        output,
    )
}

/// Starts exporting `project` as it was asked for (now, or as a restart kept it: `resume`); `timeline` is its
/// hash, `rev` its revision when it's the edit as saved. Reads and writes files: off the async workers.
pub fn start_from(
    app: &Arc<App>,
    project: Project,
    rev: Option<u64>,
    timeline: String,
    options: ExportOptions,
    output: &Path,
) -> Result<PathBuf, String> {
    let owned_id = project.id.clone();
    let id = owned_id.as_str();
    let plan = edit_engine::render::export_plan(&project, &options)?;
    let path = edit_engine::export::with_extension(output, options.format);
    if let Some(folder) = path
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
    {
        std::fs::create_dir_all(folder)
            .map_err(|error| format!("couldn't make {}: {error}", folder.display()))?;
    }
    let shown_path = path.to_string_lossy().into_owned();
    let stop = Arc::new(AtomicBool::new(false));
    let run = {
        let mut runs = app.exports.runs.lock();
        *runs += 1;
        *runs
    };
    // Another Export of the project takes the running one's place.
    if let Some(old) = app.exports.running.lock().insert(
        id.to_owned(),
        Running {
            stop: Arc::clone(&stop),
            run,
        },
    ) {
        old.stop.store(true, Ordering::Release);
    }
    // The timeline it's started with, kept so a restart carries it on as asked, never edits made since.
    let snapshot = snapshot_file(app.store.home(), id);
    let kept = serde_json::to_vec(&project)
        .map_err(|error| error.to_string())
        .and_then(|text| {
            std::fs::create_dir_all(app.store.home().join("jobs"))
                .and_then(|()| write_atomic(&snapshot, &text))
                .map_err(|error| error.to_string())
        });
    if let Err(error) = kept {
        app.exports.running.lock().remove(id);
        return Err(format!(
            "couldn't keep this export's timeline for a restart: {error}"
        ));
    }
    let mut args = Map::new();
    args.insert(
        "options".to_owned(),
        serde_json::to_value(&options).unwrap_or(Value::Null),
    );
    args.insert("output".to_owned(), Value::String(shown_path.clone()));
    args.insert(
        "snapshot".to_owned(),
        Value::String(snapshot.to_string_lossy().into_owned()),
    );
    let key = app.jobs.begin("export", id, args, "", Some("rendering"));
    tell(app, &project, &shown_path, "running", 0.0, None);
    // Its timings: the export as a job, the engine's stages of this project under it (`edit timeline`).
    let span = crate::trace::job(
        "export",
        "export",
        crate::trace::Options {
            key: Some(key.clone()),
            subject: Some(id.to_owned()),
            title: Some(project.name.clone()),
            ..crate::trace::Options::default()
        },
    );
    let unstarted = span.clone();
    let cache = app.store.cache_dir();
    let spawned = std::thread::Builder::new()
        .name(format!("export {id}"))
        .spawn({
            let path = path.clone();
            let app = Arc::clone(app);
            move || {
                let started = Instant::now();
                let claim = crate::trace::engine_into(&project.id, &span);
                let contents = contents_of(&project);
                let sounds = HashMap::new();
                let mut said = (Instant::now(), 0.0_f64);
                let result = edit_engine::util::catch("the export", || {
                    edit_engine::render::export_file_of(
                        &project,
                        &options,
                        &plan,
                        &path,
                        &cache,
                        &sounds,
                        &contents,
                        &stop,
                        |progress| {
                            let progress = f64::from(progress).clamp(0.0, 1.0);
                            if said.0.elapsed() >= PROGRESS_EVERY || progress - said.1 >= 0.01 {
                                said = (Instant::now(), progress);
                                tell(&app, &project, &shown_path, "running", progress, None);
                            }
                        },
                    )
                })
                .and_then(|result| result);
                claim.release();
                let replaced = app
                    .exports
                    .running
                    .lock()
                    .get(&project.id)
                    .is_some_and(|running| running.run != run);
                if !replaced {
                    app.exports.running.lock().remove(&project.id);
                }
                let cancelled = stop.load(Ordering::Acquire);
                if !replaced {
                    let _ = std::fs::remove_file(snapshot_file(app.store.home(), &project.id));
                }
                match result {
                    Ok(()) if !cancelled => {
                        let took = started.elapsed().as_secs_f64();
                        let frames = (plan.end - plan.start).max(0);
                        let bytes = std::fs::metadata(&path).ok().map(|meta| meta.len());
                        crate::diag::info(
                            "export",
                            &format!(
                                "{} exported {frames} frames in {took:.1}s to {}",
                                project.name,
                                path.display()
                            ),
                        );
                        tell(&app, &project, &shown_path, "done", 1.0, None);
                        app.exports.remember(
                            app.store.home(),
                            &project.id,
                            ExportRecord {
                                path: shown_path.clone(),
                                name: path.file_name().map_or_else(
                                    || shown_path.clone(),
                                    |name| name.to_string_lossy().into_owned(),
                                ),
                                finished_ms: now_ms(),
                                seconds: took,
                                bytes,
                                frames,
                                whole: plan.start == 0 && plan.end >= project.duration(),
                                start: Some(plan.start),
                                format: format_name(&options),
                                fresh_fps: None,
                                subtitles: None,
                                timeline: Some(timeline),
                                cloud_key: None,
                                rev,
                                language: None,
                                rest: Map::new(),
                            },
                        );
                        app.jobs.end(&key);
                        span.end("ok", None);
                    }
                    // Cancelled (or replaced): the file it was writing is the engine's to remove.
                    Ok(()) | Err(_) if cancelled => {
                        span.end(
                            "cancelled",
                            Some(if replaced {
                                "another export of it took its place"
                            } else {
                                "cancelled"
                            }),
                        );
                        if !replaced {
                            app.jobs.cancelled(&key);
                            app.jobs.end(&key);
                            tell(&app, &project, &shown_path, "cancelled", 0.0, None);
                        }
                    }
                    Ok(()) => span.end("cancelled", Some("another export of it took its place")),
                    Err(error) => {
                        span.fail(&error);
                        crate::diag::warn("export", &format!("{}: {error}", project.name));
                        app.jobs.settle(
                            &key,
                            State::Failed,
                            Some(&error),
                            Some(crate::config::BUILD),
                        );
                        tell(&app, &project, &shown_path, "failed", 0.0, Some(&error));
                    }
                }
            }
        });
    if let Err(error) = spawned {
        unstarted.fail(&format!("couldn't start the export: {error}"));
        app.exports.running.lock().remove(id);
        let _ = std::fs::remove_file(snapshot_file(app.store.home(), id));
        app.jobs.settle(
            &key_of("export", id, ""),
            State::Failed,
            Some(&error.to_string()),
            Some(crate::config::BUILD),
        );
        return Err(format!("couldn't start the export: {error}"));
    }
    Ok(path)
}

/// Where an export's timeline is kept while it runs (exports.ts `snapshotFile`), removed as it ends.
pub fn snapshot_file(home: &Path, id: &str) -> PathBuf {
    home.join("jobs").join(format!("export-{id}.json"))
}

/// The project an export a restart cut short was started with, if it was kept: only the file Edit keeps for it,
/// whatever else jobs.json names.
fn resume_snapshot(home: &Path, id: &str, args: &Map<String, Value>) -> Option<Project> {
    let path = args.get("snapshot").and_then(Value::as_str)?;
    if Path::new(path) != snapshot_file(home, id) {
        return None;
    }
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// A kept timeline the last run left for an export its share carries on (the share keeps its own): removed. One
/// this run wrote is newer than this process, and stays.
fn drop_left_snapshot(app: &App, id: &str, args: &Map<String, Value>) {
    let Some(path) = args.get("snapshot").and_then(Value::as_str) else {
        return;
    };
    if Path::new(path) != snapshot_file(app.store.home(), id) {
        return;
    }
    let started = std::time::SystemTime::now()
        .checked_sub(app.started.elapsed())
        .unwrap_or(std::time::UNIX_EPOCH);
    let old = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .is_ok_and(|written| written < started);
    if old {
        let _ = std::fs::remove_file(path);
    }
}

/// Starts again an export a restart cut short (serve.ts `resumeExport`): with the timeline it was started with, not
/// edits made since (the edit as it is now when that couldn't be read, and said so). A share's export is its
/// share's to carry on; one whose share isn't running is kept failed for a build that has shares (Slice 3) to try
/// again. Reads and writes files: off the async workers.
pub fn resume(app: &Arc<App>, job: &Job) -> Result<(), Resume> {
    let Some(live) = app.store.get(&job.project) else {
        return Err(Resume::Gone("the project is gone".to_owned()));
    };
    let home = app.store.home();
    let kept = resume_snapshot(home, &job.project, &job.args);
    if job.args.get("share") == Some(&Value::Bool(true)) {
        let owner = app.jobs.get(&key_of("share", &job.project, ""));
        if owner.is_some_and(|owner| owner.live()) {
            drop_left_snapshot(app, &job.project, &job.args);
            return Err(Resume::Gone("its share carries it on".to_owned()));
        }
        app.jobs.settle(
            &job.key,
            State::Failed,
            Some("cut short by a restart, and shares carry on in a later Edit: share it again"),
            Some(crate::config::BUILD),
        );
        return Ok(());
    }
    let options = options_of(job.args.get("options")).map_err(Resume::from)?;
    let output = job
        .args
        .get("output")
        .and_then(Value::as_str)
        .map_or_else(|| default_export_path(home, &live.project), PathBuf::from);
    let started = match kept {
        Some(project) => {
            let timeline = timeline_hash(&serde_json::to_string(&project).unwrap_or_default());
            start_from(app, project, None, timeline, options, &output)
        }
        None => {
            crate::diag::warn(
                "export",
                &format!(
                    "{} (key {}): Exported as the edit is now: the timeline it was started with couldn't be read after the restart.",
                    job.project, job.key
                ),
            );
            start_from(
                app,
                (*live.project).clone(),
                Some(live.rev),
                timeline_hash(&live.json),
                options,
                &output,
            )
        }
    };
    started.map(|_| ()).map_err(Resume::from)
}

/// What starts exports again after a restart (`Jobs::resume`). Holds the app weakly: the table it's kept in is the app's.
pub fn resumers(app: &Arc<App>) -> Resumers {
    let weak = Arc::downgrade(app);
    let mut out: Resumers = HashMap::new();
    out.insert(
        "export".to_owned(),
        Arc::new(move |job: Job| {
            let weak = weak.clone();
            Box::pin(async move {
                let Some(app) = weak.upgrade() else {
                    return Err(Resume::Gone("Edit is stopping".to_owned()));
                };
                tokio::task::spawn_blocking(move || resume(&app, &job))
                    .await
                    .map_err(|error| Resume::from(format!("its restart crashed ({error})")))?
            })
        }),
    );
    out
}

/// Project `id`'s exports as `GET …/exports` lists them (routes.ts `exportsOf`).
pub fn exports_of(app: &App, id: &str) -> Vec<Value> {
    let now = app.store.get(id).map(|live| timeline_hash(&live.json));
    app.exports
        .list(app.store.home(), id)
        .into_iter()
        .map(|(record, missing)| {
            let on_disk = !missing && is_file(Path::new(&record.path));
            let place = if on_disk {
                "local"
            } else if record.cloud_key.is_some() {
                "cloud-only"
            } else {
                "gone"
            };
            let file_url = format!(
                "/api/projects/{}/exports/file?path={}",
                encode(id),
                encode(&record.path)
            );
            let stale = match (&record.timeline, &now) {
                (Some(timeline), Some(now)) => timeline != now,
                _ => true,
            };
            let revision = record.rev;
            let mut row = serde_json::to_value(&record).unwrap_or_else(|_| json!({}));
            if let Some(map) = row.as_object_mut() {
                map.insert("missing".to_owned(), Value::Bool(missing));
                map.insert("on_disk".to_owned(), Value::Bool(on_disk));
                map.insert("place".to_owned(), Value::String(place.to_owned()));
                map.insert("file_url".to_owned(), Value::String(file_url));
                map.insert("version".to_owned(), Value::Null);
                map.insert(
                    "upload".to_owned(),
                    Value::String("not uploaded".to_owned()),
                );
                map.insert(
                    "revision".to_owned(),
                    revision.map_or(Value::Null, Value::from),
                );
                map.insert("stale".to_owned(), Value::Bool(stale));
            }
            row
        })
        .collect()
}

/// `encodeURIComponent`.
pub fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_the_defaults_with_what_was_asked() {
        let options = options_of(Some(&json!({ "format": "png", "range": [0, 1] }))).unwrap();
        assert_eq!(format_name(&options), "png");
        assert_eq!(options.range, Some([0, 1]));
        assert!(options_of(Some(&json!({ "format": "nope" }))).is_err());
        assert_eq!(encode("a b/c"), "a%20b%2Fc");
    }

    #[test]
    fn names_are_kept_to_safe_characters() {
        let home = tempfile::tempdir().unwrap();
        let mut project = Project::new(
            "p1".to_owned(),
            "Café: night/2".to_owned(),
            edit_core::Settings::default(),
        );
        let path = default_export_path(home.path(), &project);
        assert_eq!(path.file_name().unwrap(), "Café_ night_2.mp4");
        project.name = "  ".to_owned();
        assert_eq!(
            default_export_path(home.path(), &project)
                .file_name()
                .unwrap(),
            "Edit.mp4"
        );
    }
}
