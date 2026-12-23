//! Stretches of the edit marked to export (apps/server/src/ranges.ts; Sphe, Nov 12: "go to all of the cut-ins and
//! then set all the in and out points for me. Once those are set up, I can then click to export"). The Export dialog
//! makes a video of each, or one of them joined (the person picks, each time). Each is the house export of its
//! stretch, one after another through the export line (exports.rs, as a `stretch`: never in the job table alone);
//! joined, their files are put end to end without encoding again (they're made with the same settings), a silent one
//! given a silent track like the others'.
//!
//! A batch's state is its row in jobs.json (`export:<id>:ranges`), written as each stretch ends, so a restart carries
//! it on (`carry_on`, from the export resumer): the stretches made are kept, and only those left are made. A finished
//! batch is kept in `<cache>/range-exports/<id>.json` so its Download outlives a restart. The project's chunk manifest
//! is put back after (each stretch's export writes its own, and the next export of the edit reused nothing).
//!
//! Left for later slices: the agent's `set_ranges` tool (marking cut-ins), and waiting for the edit's graphics first
//! (S6c's renders).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use edit_core::{Project, Range};
use edit_engine::export::ExportOptions;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::effects::ready;
use crate::exports::{self, ExportRecord, Extra, Mark};
use crate::files::{is_file, now_ms, write_atomic};
use crate::jobs::{key_of, Job, Resume};
use crate::App;

/// What the in and out points are called as a marked stretch.
pub const IN_OUT: &str = "In–out";
/// How often a stretch's export is looked at while it runs.
const POLL: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Each,
    Joined,
}

/// A batch as the Export dialog shows it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Batch {
    pub mode: Mode,
    pub total: usize,
    pub done: usize,
    /// The stretch being exported now.
    pub current: Option<String>,
    /// The files made (each), or the one file (joined) once it's whole.
    pub outputs: Vec<String>,
    pub error: Option<String>,
    pub cancelled: bool,
    pub finished: bool,
    /// When it ended (one kept before this was noted reads its file's time).
    pub finished_ms: Option<u64>,
}

struct Held {
    batch: Mutex<Batch>,
    stop: AtomicBool,
}

/// The batches running or run since the server started, by project.
#[derive(Default)]
pub struct Batches {
    held: Mutex<HashMap<String, Arc<Held>>>,
}

/// What a batch's row holds: how it was asked for, the stretches it makes, and what's made so far.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct Kept {
    batch: bool,
    mode: Mode,
    options: Value,
    watermark: Option<String>,
    /// The stretches it makes, fixed once it starts; `None` before.
    ranges: Option<Vec<Range>>,
    /// Each stretch made, in order: its file (each), or its part (joined).
    #[serde(default)]
    made: Vec<String>,
    /// Every part asked for (joined): its export lists it, and it comes off the list however the batch ends.
    #[serde(default)]
    asked: Vec<String>,
    /// Where the project's chunk manifest as it was before is kept until the batch ends.
    manifest: Option<String>,
    began: u64,
}

/// Frames of `ranges` made valid: in order, inside the edit, none empty, none overlapping (a later one starts where
/// the one before ends).
pub fn tidy(ranges: &[Range], length: i64) -> Vec<Range> {
    let mut sorted: Vec<Range> = ranges
        .iter()
        .map(|one| Range {
            start: one.start.max(0),
            end: one.end.min(length),
            name: one.name.trim().to_owned(),
        })
        .filter(|one| one.end > one.start)
        .collect();
    sorted.sort_by_key(|one| one.start);
    let mut out: Vec<Range> = Vec::new();
    for one in sorted {
        let start = out
            .last()
            .map_or(one.start, |before| one.start.max(before.end));
        if one.end > start {
            out.push(Range { start, ..one });
        }
    }
    out
}

/// Everything marked to export: the stretches, and the in and out points as one more.
pub fn marked(project: &Project) -> Vec<Range> {
    let length = project.duration();
    let mut all = project.ranges.clone();
    if project.mark_in.is_some() || project.mark_out.is_some() {
        all.push(Range {
            start: project.mark_in.unwrap_or(0),
            end: project.mark_out.map_or(length, |out| out + 1),
            name: IN_OUT.to_owned(),
        });
    }
    tidy(&all, length)
}

fn safe(name: &str) -> String {
    let kept: String = name
        .chars()
        .map(|char| {
            if char.is_alphanumeric() || " -_".contains(char) {
                char
            } else {
                '_'
            }
        })
        .collect();
    let kept = kept.trim();
    if kept.is_empty() {
        "Edit".to_owned()
    } else {
        kept.to_owned()
    }
}

fn folder(app: &App) -> PathBuf {
    app.store.cache_dir().join("range-exports")
}

fn kept_at(app: &App, id: &str) -> PathBuf {
    folder(app).join(format!("{}.json", safe(id)))
}

/// The row's key: one batch a project.
pub fn row_of(id: &str) -> String {
    key_of("export", id, "ranges")
}

/// Whether `job` is a batch of marked stretches (carried on by `carry_on`, never as a lone export).
pub fn is_batch(job: &Job) -> bool {
    job.kind == "export" && job.args.get("batch") == Some(&Value::Bool(true))
}

fn kept_of(job: &Job) -> Option<Kept> {
    serde_json::from_value(Value::Object(job.args.clone())).ok()
}

/// The batch a live row holds, as the dialog shows it (one not carried on yet after a restart).
fn from_row(job: &Job, kept: &Kept) -> Batch {
    Batch {
        mode: kept.mode,
        total: kept.ranges.as_ref().map_or(0, Vec::len),
        done: kept.made.len(),
        current: job.step.clone(),
        outputs: if kept.mode == Mode::Each {
            kept.made.clone()
        } else {
            Vec::new()
        },
        error: None,
        cancelled: false,
        finished: false,
        finished_ms: None,
    }
}

/// The project's batch: the one running or last run, else the one kept from before a restart.
pub fn batch_of(app: &App, id: &str) -> Option<Batch> {
    if let Some(held) = app.exports.ranges.held.lock().get(id) {
        return Some(held.batch.lock().clone());
    }
    if let Some(listed) = app
        .jobs
        .get(&row_of(id))
        .filter(|job| job.live() && is_batch(job))
    {
        if let Some(kept) = kept_of(&listed) {
            return Some(from_row(&listed, &kept));
        }
    }
    let path = kept_at(app, id);
    let kept: Batch = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    if !kept.finished {
        return None;
    }
    let finished_ms = kept.finished_ms.or_else(|| {
        std::fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|at| u64::try_from(at.as_millis()).unwrap_or(u64::MAX))
    });
    Some(Batch {
        finished_ms,
        ..kept
    })
}

/// The batch as the Export dialog shows it: one running, or one finished that is still the last thing to happen to
/// the project's exports.
pub fn latest_batch(app: &App, id: &str) -> Option<Batch> {
    let batch = batch_of(app, id)?;
    if !batch.finished {
        return Some(batch);
    }
    let at = batch.finished_ms.unwrap_or(0);
    if app.exports.running_for(id).is_some() {
        return None;
    }
    if app
        .exports
        .activity()
        .iter()
        .any(|one| one.id == id && one.updated_ms > at)
    {
        return None;
    }
    let newer = app
        .exports
        .list(app.store.home(), id)
        .iter()
        .any(|(one, _)| one.finished_ms > at);
    (!newer).then_some(batch)
}

/// Exports `project`'s marked stretches with `options`, each its own file or one of them joined, in the background.
/// Reads and writes files: off the async workers.
pub fn export_ranges(
    app: &Arc<App>,
    given: Project,
    options: ExportOptions,
    mode: Mode,
    watermark: Option<String>,
    mark: Option<Mark>,
) -> Result<Batch, String> {
    let id = given.id.clone();
    let running = app
        .exports
        .ranges
        .held
        .lock()
        .get(&id)
        .is_some_and(|held| !held.batch.lock().finished);
    let listed = app.jobs.get(&row_of(&id)).is_some_and(|job| job.live());
    if running || listed {
        return Err("its marked parts are already being exported".to_owned());
    }
    let ranges = marked(&given);
    if ranges.is_empty() {
        return Err(
            "no parts are marked: set in and out points (I / O), or ask the agent to mark them"
                .to_owned(),
        );
    }
    if app.exports.running_for(&id).is_some() {
        return Err("an export of this edit is running: wait for it, or cancel it".to_owned());
    }
    // The project's chunk manifest, put back after: kept on disk, so a restart puts it back too.
    let manifest = exports::chunk_folder(&app.store.cache_dir(), &id).join("manifest-v1.json");
    let kept_manifest = folder(app).join(format!("{}.manifest.json", safe(&id)));
    let manifest = std::fs::read(&manifest).ok().and_then(|before| {
        std::fs::create_dir_all(folder(app)).ok()?;
        write_atomic(&kept_manifest, &before).ok()?;
        Some(kept_manifest.to_string_lossy().into_owned())
    });
    let kept = Kept {
        batch: true,
        mode,
        options: serde_json::to_value(&options).map_err(|error| error.to_string())?,
        watermark,
        ranges: None,
        made: Vec::new(),
        asked: Vec::new(),
        manifest,
        began: now_ms(),
    };
    let args = match serde_json::to_value(&kept) {
        Ok(Value::Object(args)) => args,
        _ => return Err("couldn't write the batch down".to_owned()),
    };
    app.jobs
        .begin("export", &id, args, "ranges", Some("starting"));
    let batch = Batch {
        mode,
        total: ranges.len(),
        done: 0,
        current: None,
        outputs: Vec::new(),
        error: None,
        cancelled: false,
        finished: false,
        finished_ms: None,
    };
    spawn(app, &id, batch.clone(), kept, Some(given), mark);
    Ok(batch)
}

fn spawn(
    app: &Arc<App>,
    id: &str,
    batch: Batch,
    kept: Kept,
    given: Option<Project>,
    mark: Option<Mark>,
) {
    let held = Arc::new(Held {
        batch: Mutex::new(batch),
        stop: AtomicBool::new(false),
    });
    app.exports
        .ranges
        .held
        .lock()
        .insert(id.to_owned(), Arc::clone(&held));
    let app = Arc::clone(app);
    let id = id.to_owned();
    let spawned = std::thread::Builder::new()
        .name(format!("marked stretches {id}"))
        .spawn({
            let held = Arc::clone(&held);
            let id = id.clone();
            move || run_batch(&app, &id, &held, kept, given, mark)
        });
    if let Err(error) = spawned {
        let mut batch = held.batch.lock();
        batch.error = Some(format!("couldn't start: {error}"));
        batch.finished = true;
        batch.finished_ms = Some(now_ms());
    }
}

/// Carries on a batch a restart cut short (the export resumer): the stretches made are kept, and those left are made.
pub async fn carry_on(app: &Arc<App>, job: Job) -> Result<(), Resume> {
    if app.store.get(&job.project).is_none() {
        return Err(Resume::Gone("the project is gone".to_owned()));
    }
    let running = app
        .exports
        .ranges
        .held
        .lock()
        .get(&job.project)
        .is_some_and(|held| !held.batch.lock().finished);
    if running {
        return Ok(());
    }
    let Some(kept) = kept_of(&job) else {
        return Err(Resume::Gone("its batch couldn't be read".to_owned()));
    };
    let mark = match &kept.watermark {
        Some(mark) => Some(
            exports::resolve_mark(app, mark)
                .await
                .map_err(Resume::from)?,
        ),
        None => None,
    };
    let batch = from_row(&job, &kept);
    crate::diag::info(
        "export",
        &format!(
            "{}: carrying on its marked stretches after the restart ({} of {} made)",
            job.project,
            batch.done,
            if batch.total == 0 {
                "?".to_owned()
            } else {
                batch.total.to_string()
            }
        ),
    );
    let app = Arc::clone(app);
    tokio::task::spawn_blocking(move || spawn(&app, &job.project, batch, kept, None, mark))
        .await
        .map_err(|error| Resume::from(format!("its restart crashed ({error})")))
}

/// A file's time, or `None` when it isn't there.
fn time_of(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
}

/// Waits for `id`'s export to end; whether it wrote `output` anew (the engine renames over it only on success).
fn finished(app: &App, id: &str, output: &Path, before: Option<std::time::SystemTime>) -> bool {
    while app.exports.running_for(id).is_some() {
        std::thread::sleep(POLL);
    }
    let now = time_of(output);
    now.is_some() && now != before
}

/// Runs FFmpeg to its end, ended at once when `stop` is set.
fn ffmpeg(args: &[&str], time: Duration, stop: &AtomicBool) -> Result<(), String> {
    let mut argv = vec![edit_engine::util::ffmpeg().to_string_lossy().into_owned()];
    argv.extend(args.iter().map(|arg| (*arg).to_owned()));
    let mut command = crate::process::Group::command(&argv).map_err(|error| error.to_string())?;
    command
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let mut group = crate::process::Group::spawn(command).map_err(|error| error.to_string())?;
    let stderr = group.child().stderr.take();
    let said = std::thread::spawn(move || {
        let mut out = String::new();
        if let Some(mut pipe) = stderr {
            let _ = std::io::Read::read_to_string(&mut pipe, &mut out);
        }
        out
    });
    let deadline = std::time::Instant::now() + time;
    loop {
        if stop.load(Ordering::Acquire) {
            group.kill();
            return Err("cancelled".to_owned());
        }
        if std::time::Instant::now() >= deadline {
            group.kill();
            return Err(format!("FFmpeg took longer than {} s", time.as_secs()));
        }
        let wait = std::time::Instant::now() + Duration::from_millis(200);
        match group.wait_until(wait.min(deadline)) {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => {
                let said = said.join().unwrap_or_default();
                return Err(crate::process::last_line(&said, "FFmpeg failed"));
            }
            Ok(None) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
}

/// `parts` ready to join: a silent one gets a silent track like the others' when some have sound (the join takes its
/// streams from the first file).
fn with_sound(parts: &[String], stop: &AtomicBool) -> Result<Vec<String>, String> {
    let sounds: Vec<Option<(String, u32, String)>> = parts
        .iter()
        .map(|part| {
            let info = edit_engine::probe::info(Path::new(part)).ok()?;
            let stream = info.first(edit_engine::probe::Kind::Audio)?;
            let codec = stream.codec.clone()?;
            let layout = stream.channel_layout.clone().unwrap_or_else(|| {
                if stream.channels == Some(1) {
                    "mono".to_owned()
                } else {
                    "stereo".to_owned()
                }
            });
            Some((codec, stream.sample_rate.unwrap_or(48_000), layout))
        })
        .collect();
    let Some((codec, rate, layout)) = sounds.iter().flatten().next().cloned() else {
        return Ok(parts.to_vec());
    };
    parts
        .iter()
        .zip(&sounds)
        .map(|(part, sound)| {
            if sound.is_some() {
                return Ok(part.clone());
            }
            let out = match part.rfind('.') {
                Some(at) => format!(
                    "{}.sound{}",
                    part.get(..at).unwrap_or(part),
                    part.get(at..).unwrap_or("")
                ),
                None => format!("{part}.sound"),
            };
            let silence = format!("anullsrc=r={rate}:cl={layout}");
            ffmpeg(
                &[
                    "-v",
                    "error",
                    "-y",
                    "-i",
                    part,
                    "-f",
                    "lavfi",
                    "-i",
                    &silence,
                    "-map",
                    "0:v",
                    "-map",
                    "1:a",
                    "-c:v",
                    "copy",
                    "-c:a",
                    &codec,
                    "-shortest",
                    &out,
                ],
                Duration::from_secs(600),
                stop,
            )?;
            Ok(out)
        })
        .collect()
}

/// A batch's work, from its first stretch not made to its end, its row written as each stretch ends. `given`: the
/// edit it was asked of (none when carried on).
fn run_batch(
    app: &Arc<App>,
    id: &str,
    held: &Held,
    mut kept: Kept,
    given: Option<Project>,
    mark: Option<Mark>,
) {
    let key = row_of(id);
    let mut name = id.to_owned();
    let parts = folder(app).join(safe(id));
    let result = (|| -> Result<(), String> {
        let options = exports::options_of(Some(&kept.options))?;
        // Its graphics and slowed shots made first: the edit asked of it then plays what was there before, so it's
        // taken again.
        let mut given = given;
        if let Some(runtime) = app.effects.runtime() {
            let waits = runtime.block_on(ready::unready(app, id, None))?;
            if !waits.is_empty() || ready::smoothing_now(app, id) {
                app.jobs
                    .step(&key, "waiting for its graphics to render", Map::new());
                let stop = Some(&held.stop);
                let made = runtime.block_on(async {
                    ready::renders(app, id, None, ready::MOST, stop).await?;
                    ready::smoothing(app, id, ready::MOST, stop).await
                });
                if held.stop.load(Ordering::Acquire) {
                    return Ok(());
                }
                made?;
                given = None;
            }
        }
        let now = app.store.get(id).map(|live| (*live.project).clone());
        let mut project = given.or_else(|| now.clone()).ok_or("the project is gone")?;
        if let Some(now) = now.filter(|now| !marked(now).is_empty()) {
            project = now;
        }
        name.clone_from(&project.name);
        let ranges = match &kept.ranges {
            Some(ranges) => ranges.clone(),
            None => {
                let ranges = marked(&project);
                if ranges.is_empty() {
                    return Err("no parts are marked any more".to_owned());
                }
                kept.ranges = Some(ranges.clone());
                ranges
            }
        };
        let dir = exports::exports_dir(app.store.home());
        std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
        if kept.mode == Mode::Joined {
            std::fs::create_dir_all(&parts).map_err(|error| error.to_string())?;
        }
        // Made before a restart: kept while their files are here, from the first that isn't on.
        if let Some(here) = kept.made.iter().position(|file| !is_file(Path::new(file))) {
            kept.made.truncate(here);
        }
        {
            let mut batch = held.batch.lock();
            batch.total = ranges.len();
            batch.done = kept.made.len();
            batch.outputs = if kept.mode == Mode::Each {
                kept.made.clone()
            } else {
                Vec::new()
            };
        }
        let note = |step: &str, kept: &Kept| {
            let mut args = Map::new();
            args.insert("ranges".to_owned(), json!(kept.ranges));
            args.insert("made".to_owned(), json!(kept.made));
            args.insert("asked".to_owned(), json!(kept.asked));
            app.jobs.step(&key, step, args);
        };
        // Two stretches whose names come out the same numbered.
        let mut names: HashMap<String, usize> = HashMap::new();
        for (index, range) in ranges.iter().enumerate() {
            let stem = format!("{} - {}", safe(&project.name), safe(&range.name));
            let seen = names.entry(stem.clone()).or_insert(0);
            *seen += 1;
            let seen = *seen;
            if index < kept.made.len() {
                continue;
            }
            if held.stop.load(Ordering::Acquire) {
                return Ok(());
            }
            held.batch.lock().current = Some(range.name.clone());
            note(
                &format!("{}, {} of {}", range.name, index + 1, ranges.len()),
                &kept,
            );
            let output = match kept.mode {
                Mode::Each => dir.join(if seen == 1 {
                    format!("{stem}.mp4")
                } else {
                    format!("{stem} ({seen}).mp4")
                }),
                Mode::Joined => parts.join(format!("part-{index:03}.mp4")),
            };
            let before = time_of(&edit_engine::export::with_extension(
                &output,
                options.format,
            ));
            let mut stretch = options.clone();
            stretch.range = Some([range.start, range.end]);
            stretch.chapters = Vec::new();
            let path = exports::start(
                app,
                project.clone(),
                stretch,
                &output,
                Extra {
                    keep_local: true,
                    stretch: true,
                    beats: Some(key.clone()),
                    watermark: kept.watermark.clone(),
                    ..Extra::default()
                },
                mark.clone(),
            )?;
            let shown = path.to_string_lossy().into_owned();
            kept.asked.push(shown.clone());
            if !finished(app, id, &path, before) {
                if held.stop.load(Ordering::Acquire) {
                    return Ok(());
                }
                let said = app
                    .exports
                    .activity()
                    .into_iter()
                    .find(|one| one.id == id && one.state == "failed")
                    .and_then(|one| one.error)
                    .filter(|said| !said.is_empty());
                return Err(match said {
                    Some(said) => format!("{} didn't export: {said}", range.name),
                    None => format!("{} didn't export", range.name),
                });
            }
            kept.made.push(shown.clone());
            let mut batch = held.batch.lock();
            batch.done = index + 1;
            if kept.mode == Mode::Each {
                batch.outputs.push(shown);
            }
        }
        if kept.mode == Mode::Joined {
            if held.stop.load(Ordering::Acquire) {
                return Ok(());
            }
            held.batch.lock().current = Some("joining them".to_owned());
            note("joining them", &kept);
            let list = parts.join("list.txt");
            let joined = with_sound(&kept.made, &held.stop)?;
            let text: Vec<String> = joined
                .iter()
                .map(|file| format!("file '{}'", file.replace('\'', "'\\''")))
                .collect();
            std::fs::write(&list, text.join("\n")).map_err(|error| error.to_string())?;
            let file = format!("{} - {} marked.mp4", safe(&project.name), ranges.len());
            let output = dir.join(&file);
            // Beside it until whole: the last run's file under this name stays listed until this one is.
            let partial = dir.join(format!(
                "{}.partial.mp4",
                file.strip_suffix(".mp4").unwrap_or(&file)
            ));
            let joined = ffmpeg(
                &[
                    "-v",
                    "error",
                    "-y",
                    "-f",
                    "concat",
                    "-safe",
                    "0",
                    "-i",
                    &list.to_string_lossy(),
                    "-c",
                    "copy",
                    "-movflags",
                    "+faststart",
                    &partial.to_string_lossy(),
                ],
                Duration::from_secs(30 * 60),
                &held.stop,
            )
            .and_then(|()| std::fs::rename(&partial, &output).map_err(|error| error.to_string()));
            let _ = std::fs::remove_file(&partial);
            joined?;
            let shown = output.to_string_lossy().into_owned();
            app.exports.remember(
                app.store.home(),
                id,
                ExportRecord {
                    path: shown.clone(),
                    name: file,
                    finished_ms: now_ms(),
                    seconds: now_ms().saturating_sub(kept.began) as f64 / 1000.0,
                    bytes: std::fs::metadata(&output).ok().map(|meta| meta.len()),
                    frames: ranges.iter().map(|range| range.end - range.start).sum(),
                    whole: false,
                    start: ranges.first().map(|range| range.start),
                    format: kept
                        .options
                        .get("format")
                        .and_then(Value::as_str)
                        .unwrap_or("h264")
                        .to_owned(),
                    fresh_fps: None,
                    subtitles: None,
                    timeline: None,
                    cloud_key: None,
                    rev: None,
                    language: None,
                    rest: exports::managed::marked_saved(),
                },
            );
            held.batch.lock().outputs.push(shown);
        }
        crate::diag::info(
            "export",
            &format!(
                "{}: {} marked stretch{} exported ({})",
                project.name,
                ranges.len(),
                if ranges.len() == 1 { "" } else { "es" },
                if kept.mode == Mode::Each {
                    "each"
                } else {
                    "joined"
                }
            ),
        );
        Ok(())
    })();
    let cancelled = held.stop.load(Ordering::Acquire);
    {
        let mut batch = held.batch.lock();
        if let Err(error) = &result {
            if !cancelled {
                batch.error = Some(error.clone());
                crate::diag::warn(
                    "export",
                    &format!("{name}: exporting its marked stretches: {error}"),
                );
            }
        }
        batch.current = None;
        batch.finished = true;
        batch.cancelled = cancelled;
        batch.finished_ms = Some(now_ms());
    }
    app.jobs.end(&key);
    // Still listed: Edit is restarting, its table kept as it was, and the batch is carried on from it.
    if app.jobs.get(&key).is_some() {
        return;
    }
    let batch = held.batch.lock().clone();
    let kept_file = serde_json::to_vec(&batch).unwrap_or_default();
    if let Err(error) = std::fs::create_dir_all(folder(app))
        .and_then(|()| write_atomic(&kept_at(app, id), &kept_file))
    {
        crate::diag::warn(
            "export",
            &format!("{name}: its marked stretches' export wasn't kept: {error}"),
        );
    }
    let manifest = exports::chunk_folder(&app.store.cache_dir(), id).join("manifest-v1.json");
    let restored = match &kept.manifest {
        None => match std::fs::remove_file(&manifest) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        },
        Some(before) => std::fs::read(before)
            .and_then(|text| write_atomic(&manifest, &text))
            .and_then(|()| std::fs::remove_file(before)),
    };
    if let Err(error) = restored {
        crate::diag::warn(
            "export",
            &format!("{name}: putting its last export's chunk list back: {error}"),
        );
    }
    if kept.mode == Mode::Joined {
        app.exports.unlist(app.store.home(), id, &kept.asked);
        let _ = std::fs::remove_dir_all(&parts);
    }
}

/// Stops a batch: the stretch being exported, and the rest (or one written down that isn't carried on yet).
pub fn cancel(app: &App, id: &str) -> bool {
    let held = app.exports.ranges.held.lock().get(id).cloned();
    match held {
        Some(held) if !held.batch.lock().finished => {
            held.stop.store(true, Ordering::Release);
            held.batch.lock().cancelled = true;
            app.exports.cancel(id);
            true
        }
        _ => {
            let key = row_of(id);
            if !app.jobs.get(&key).is_some_and(|job| job.live()) {
                return false;
            }
            app.jobs.end(&key);
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(start: i64, end: i64, name: &str) -> Range {
        Range {
            start,
            end,
            name: name.to_owned(),
        }
    }

    #[test]
    fn marked_stretches_are_made_valid() {
        let tidied = tidy(
            &[
                range(50, 80, " b "),
                range(-10, 60, "a"),
                range(90, 90, "empty"),
                range(95, 500, "c"),
            ],
            200,
        );
        assert_eq!(
            tidied,
            vec![range(0, 60, "a"), range(60, 80, "b"), range(95, 200, "c")]
        );
        assert_eq!(safe("a/b: c"), "a_b_ c");
        assert_eq!(safe("///"), "___");
        assert_eq!(safe("  "), "Edit");
    }
}
