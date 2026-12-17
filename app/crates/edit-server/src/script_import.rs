//! A script's import (script.ts `start`, `place`, `followOn`): the pipeline `project_script` runs as the project's
//! job. Each footage file the script needs is brought to this computer (a copy the script keeps here, a shared
//! original from Edit's cloud, a Drive file through the relay, a YouTube video), only the parts the script uses are
//! cut out (`excerpts`: whole when it uses most of it), the excerpts are imported, each range is matched to the media
//! it plays from and cut at its first and last words as the transcript times them (`align`), and the script is laid
//! out (`script_layout::lay_out`). What follows the layout has its own lines (`after`): the team's recording placed
//! on the cut-ins it reads, or the cut-ins voiced in the project's voice, then the case's research asked of the
//! agent when the project has the `case-research` add-on. None of them fails the import: the edit is laid out.
//!
//! Each excerpt's media keeps where its file came from and which seconds of it it holds (`origin`), so it can be
//! fetched and cut again once the cloud's copy is cleared.
//!
//! The import is a durable job (kind `case`, `jobs.rs`): a restart carries it on, and a file that couldn't come in
//! waits there by what its failure is (the person gives another link or goes on without it: `replace_footage`,
//! `skip_footage`) and is tried again by itself. The first prompt waits for it (`agent/first_prompt.rs`).
//!
//! Script downloads run in three lanes. Per-file retries survive a restart, and a permanent gap is recorded
//! as a question only when other footage can actually play.

mod reuse_cases;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use edit_core::{Project, ScriptBlock, Style};
use futures_util::{stream, StreamExt};
use parking_lot::Mutex;
use serde_json::{json, Map, Value};

use crate::failure::Failure;
use crate::files::now_ms;
use crate::jobs::{Job, Resume, Resumers, Settled, State, Until};
use crate::project_script::{laid_out, missing_files, pending_case, placed};
use crate::script::preview;
use crate::transcribe::Word;
use crate::{diag, App};

/// The durable job kind of a script's import (Bun's `keyOf("case", id)`).
pub const KIND: &str = "case";
/// How long the layout waits for the footage's words; later, it's laid out on the Doc's times.
pub static WORDS_WAIT: Mutex<Duration> = Mutex::new(Duration::from_secs(10 * 60));

const HANDLE_SECONDS: f64 = 10.0;
const MERGE_SECONDS: f64 = 120.0;
const WORD_PAD: f64 = 0.08;
const CUT_IN_PAD: f64 = 0.4;
const RUN_ON: f64 = 0.3;
const NEIGHBOUR_GAP: f64 = 0.1;
const CUE_SEARCH: f64 = 3.0;
const EDGE_SLACK: f64 = 0.05;

/// The agent's first job on a new edit with the `case-research` add-on.
pub const RESEARCH: &str = "The script is imported and laid out. Research the case now (RESEARCH in your house style): start from the script and the transcripts, find the news articles about this case, check each matches and save it, then collect images of the scene, the people involved and the vehicles, and weed out anything off-target so only real candidates wait for review. Don't change the timeline. Finish with a short summary: the key facts the articles add, how many articles you saved and how many images are waiting.";

/// A part of a footage file cut out for the script: where it is and which seconds of the file it holds.
#[derive(Clone, Debug, PartialEq)]
pub struct Excerpt {
    pub path: PathBuf,
    pub from: f64,
    pub to: f64,
}

/// Puts the pipeline in place as the project scripts' runner.
pub fn register(app: &Arc<App>) {
    app.project_scripts
        .set_runner(|app, id, recut| Box::pin(async move { run(app, id, recut).await }));
}

/// An import a restart cut off (or one waiting on a file), carried on by itself.
pub fn resumers(app: &Arc<App>) -> Resumers {
    let mut out: Resumers = HashMap::new();
    let weak = Arc::downgrade(app);
    out.insert(
        KIND.to_owned(),
        Arc::new(move |job: Job| {
            let weak = weak.clone();
            Box::pin(async move {
                let Some(app) = weak.upgrade() else {
                    return Err(Resume::Gone("Edit is stopping".to_owned()));
                };
                let Some(live) = app.store.get(&job.project) else {
                    return Err(Resume::Gone("the project is gone".to_owned()));
                };
                if live.project.script.is_none() {
                    return Err(Resume::Gone("the project has no script".to_owned()));
                }
                let recut = job.args.get("recut") == Some(&Value::Bool(true));
                crate::project_script::start(&app, &job.project, recut);
                Ok(())
            })
        }),
    );
    out
}

// ------------------------------------------------------------------------------------------------- the job's line

/// Changes project `id`'s import line (its moved time with it).
fn change(app: &App, id: &str, edit: impl FnOnce(&mut Map<String, Value>)) {
    let mut job = app
        .project_scripts
        .get(id)
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({"state": "downloading", "files": []}));
    if let Some(fields) = job.as_object_mut() {
        edit(fields);
        fields.insert("moved_ms".to_owned(), json!(now_ms()));
    }
    app.project_scripts.set(id, job);
}

fn set_state(app: &App, id: &str, state: &str) {
    change(app, id, |job| {
        job.insert("state".to_owned(), json!(state));
    });
}

/// Changes footage file `file`'s row.
fn file_row(app: &App, id: &str, file: &str, edit: impl FnOnce(&mut Map<String, Value>)) {
    change(app, id, |job| {
        let files = job.entry("files").or_insert_with(|| json!([]));
        if !files.is_array() {
            *files = json!([]);
        }
        let Some(rows) = files.as_array_mut() else {
            return;
        };
        let at = rows
            .iter()
            .position(|row| row.get("file").and_then(Value::as_str) == Some(file))
            .unwrap_or_else(|| {
                rows.push(json!({"file": file, "bytes": 0, "state": "queued"}));
                rows.len() - 1
            });
        if let Some(row) = rows.get_mut(at).and_then(Value::as_object_mut) {
            edit(row);
        }
    });
}

/// A line of what follows the layout (`step`: voiceover, recording, research, words, reuse), in their order.
pub fn after_line(app: &App, id: &str, step: &str, state: &str, note: Option<&str>) {
    change(app, id, |job| {
        let mut lines: Vec<Value> = job
            .get("after")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        lines.retain(|line| line.get("step").and_then(Value::as_str) != Some(step));
        let mut line = json!({"step": step, "state": state});
        if let (Some(note), Some(fields)) = (note, line.as_object_mut()) {
            fields.insert("note".to_owned(), json!(note));
        }
        lines.push(line);
        let order = ["words", "reuse", "recording", "voiceover", "research"];
        lines.sort_by_key(|line| {
            line.get("step")
                .and_then(Value::as_str)
                .and_then(|step| order.iter().position(|one| *one == step))
                .unwrap_or(order.len())
        });
        job.insert("after".to_owned(), json!(lines));
    });
}

fn finish(app: &App, id: &str) {
    change(app, id, |job| {
        job.insert("state".to_owned(), json!("done"));
        job.insert("done_at".to_owned(), json!(now_ms()));
        job.remove("error");
        job.remove("retry_at");
    });
    crate::missing_media::follow_unanswered(app, id);
}

fn fail(app: &App, id: &str, error: &str) {
    change(app, id, |job| {
        job.insert("state".to_owned(), json!("failed"));
        job.insert("error".to_owned(), json!(error));
    });
}

// ------------------------------------------------------------------------------------------------- the run

/// Project `id`'s import, from where it is: what's missing fetched and cut, the script laid out, then what follows.
async fn run(app: Arc<App>, id: String, recut: bool) {
    let Some(live) = app.store.get(&id) else {
        return;
    };
    let inserting = pending_case(&live.project);
    if recut && inserting {
        fail(
            &app,
            &id,
            "Finish the pending case insertion before Re-cut.",
        );
        return;
    }
    // A finished import is never resumed (only a Re-cut lays it out again): only cut-ins its voice-over never voiced.
    if !recut && laid_out(&live.project) && !inserting {
        if crate::voiceover::unvoiced(&live.project) {
            follow_on(&app, &id, recut, inserting).await;
        }
        finish(&app, &id);
        return;
    }
    let began = Instant::now();
    let mut args = Map::new();
    args.insert("recut".to_owned(), json!(recut));
    if let Some(previous) = app.jobs.get(&crate::jobs::key_of(KIND, &id, "")) {
        if let Some(tries) = previous.args.get("file_tries") {
            args.insert("file_tries".into(), tries.clone());
        }
    }
    let key = app.jobs.begin(KIND, &id, args, "", Some("downloading"));
    match import(&app, &key, &id, recut).await {
        Ok(None) => {
            follow_on(&app, &id, recut, inserting).await;
            finish(&app, &id);
            app.jobs.end(&key);
            diag::info(
                "script",
                &format!(
                    "{id}: import done in {:.1} s",
                    began.elapsed().as_secs_f64()
                ),
            );
        }
        Ok(Some(wait)) => {
            let at = wait.retry_at;
            app.jobs.settle_with(&key, State::Waiting, wait);
            change(&app, &id, |job| {
                if let Some(at) = at {
                    job.insert("retry_at".to_owned(), json!(at));
                }
            });
        }
        Err(error) => {
            diag::warn("script", &format!("{id}: the import stopped: {error}"));
            fail(&app, &id, &error);
            app.jobs.settle(&key, State::Failed, Some(&error), None);
        }
    }
}

/// Fetches and cuts every missing file, then lays the script out. A failure that waits (a file not in) comes back
/// to wait in the job table.
async fn import(
    app: &Arc<App>,
    key: &str,
    id: &str,
    recut: bool,
) -> Result<Option<Settled>, String> {
    let live = app.store.get(id).ok_or("the project is gone")?;
    let project = Arc::clone(&live.project);
    let files = missing_files(&project);
    let mut done: Vec<(String, Vec<Excerpt>)> = Vec::new();
    let mut origins: HashMap<PathBuf, String> = HashMap::new();
    let mut failed: Vec<(String, Failure)> = Vec::new();
    let previous = app
        .jobs
        .get(key)
        .and_then(|job| job.args.get("file_tries").cloned())
        .unwrap_or_default();
    let mut attempts = Map::new();
    // Poll at most three downloads at a time. Collect errors and successful excerpts in script order.
    let downloads = stream::iter(files.iter().cloned().enumerate()).map(|(index, file)| {
        let project = Arc::clone(&project);
        async move {
            let outcome = download_file(app, key, id, &project, &file).await;
            (index, file, outcome)
        }
    });
    let mut results = downloads.buffer_unordered(3).collect::<Vec<_>>().await;
    results.sort_by_key(|(index, _, _)| *index);
    let mut all_lost = true;
    let now = now_ms();
    let mut retry_at: Option<u64> = None;
    let mut person = false;
    for (_, file, outcome) in results {
        match outcome {
            Ok((path, cut)) => {
                if let Some(from) = origin_of(&file) {
                    for excerpt in &cut {
                        origins.insert(excerpt.path.clone(), excerpt_origin(&from, excerpt, &path));
                    }
                }
                done.push((file, cut));
            }
            Err(error) => {
                let tries = previous
                    .get(&file)
                    .and_then(Value::as_u64)
                    .unwrap_or_default()
                    .saturating_add(1);
                attempts.insert(file.clone(), json!(tries));
                let failure = if preview::post_url(&file).is_some()
                    && crate::script::posts::needs_person(&error)
                {
                    Failure::of(crate::failure::Kind::Person, diag::scrub(&error))
                } else {
                    Failure::new(diag::scrub(&error))
                };
                let kind = crate::failure::kind_of(&failure);
                let lost = give_up(kind, tries);
                all_lost &= lost;
                let automatic = crate::failure::waits_by_itself(kind);
                person |= !automatic;
                let next = crate::failure::next_try(
                    kind,
                    tries - 1,
                    now,
                    Some(&failure),
                    app.jobs.encoder_is_busy(),
                );
                if let Some(next) = next {
                    retry_at = Some(retry_at.map_or(next, |at| at.min(next)));
                }
                diag::warn(
                    "script",
                    &format!("{id}: footage {file} didn't come in: {}", failure.message),
                );
                file_row(app, id, &file, |row| {
                    if let Some(at) = next {
                        row.insert("retry_at".into(), json!(at));
                    } else {
                        row.remove("retry_at");
                    }
                    row.insert("tries".into(), json!(tries));
                    row.insert(
                        "state".into(),
                        json!(if automatic { "waiting" } else { "failed" }),
                    );
                    row.insert("error".into(), json!(failure.message));
                    row.insert("why".into(), json!(kind.name()));
                });
                failed.push((file, failure));
            }
        }
    }
    app.jobs.patch(
        key,
        Map::from_iter([("file_tries".into(), Value::Object(attempts))]),
    );
    if !failed.is_empty() && all_lost && !pending_case(&project) {
        let lost: HashMap<_, _> = failed
            .iter()
            .map(|(file, failure)| {
                (
                    file.clone(),
                    (
                        crate::project_state::footage_label(&project, file),
                        &failure.message,
                    ),
                )
            })
            .collect();
        let rest = project.script.iter().flat_map(|script| &script.blocks).any(|block| {
            matches!(block, ScriptBlock::Footage { file, .. } if !lost.contains_key(file) && !crate::project_script::gone_without(block))
        });
        if rest {
            app.store.update(id, "script", |edited| {
                if pending_case(edited) || missing_files(edited) != files {
                    return Err("The script changed while its footage was downloading. Try the import again.".into());
                }
                let available: HashSet<_> = edited.media.iter().map(|item| item.id.as_str()).collect();
                for block in edited.script.iter_mut().flat_map(|script| &mut script.blocks) {
                    if crate::project_script::gone_without(block) { continue; }
                    if let ScriptBlock::Footage { file, notes, media, media_start, .. } = block {
                        if media.as_deref().is_some_and(|key| available.contains(key)) {continue;}
                        if let Some((name, why)) = lost.get(file) {
                            *media = None;
                            *media_start = None;
                            notes.push(format!("{}{name}", crate::project_script::GONE_WITHOUT_NOTE));
                            notes.push(format!("{}{why}", crate::project_state::UNANSWERED_NOTE));
                        }
                    }
                }
                Ok(())
            })?;
            failed.clear();
        }
    }
    if !failed.is_empty() {
        let count = failed.len();
        failed.sort_by_key(|(_, f)| crate::failure::waits_by_itself(crate::failure::kind_of(f)));
        if let Some((_, first)) = failed.into_iter().next() {
            let line = format!(
                "{count} of {} files couldn't be downloaded: {}",
                files.len(),
                first.message
            );
            change(app, id, |job| {
                job.insert("state".into(), json!("waiting"));
                job.insert("error".into(), json!(line));
            });
            return Ok(Some(Settled {
                retry_at,
                until: retry_at.is_none().then_some(if person {
                    Until::Person
                } else {
                    Until::Encoder
                }),
                step: Some(
                    if person {
                        "waiting for the person"
                    } else if retry_at.is_none() {
                        "waiting for the encoder"
                    } else {
                        "waiting for footage"
                    }
                    .into(),
                ),
                ..Settled::default()
            }));
        }
    }
    match place(app, id, &done, &origins, recut).await {
        Err(error) if crate::failure::CREDIT.is_match(&error) => {
            change(app, id, |job| {
                job.insert("state".into(), json!("waiting"));
                job.insert("error".into(), json!(error));
            });
            Ok(Some(Settled {
                retry_at: crate::failure::next_try(
                    crate::failure::Kind::Quota,
                    0,
                    now_ms(),
                    None,
                    false,
                ),
                step: Some("waiting for credit".to_owned()),
                ..Settled::default()
            }))
        }
        result => result.map(|()| None),
    }
}

fn give_up(kind: crate::failure::Kind, tries: u64) -> bool {
    !crate::failure::waits_by_itself(kind) || (kind == crate::failure::Kind::Passing && tries >= 3)
}

async fn download_file(
    app: &Arc<App>,
    key: &str,
    id: &str,
    project: &Project,
    file: &str,
) -> Result<(PathBuf, Vec<Excerpt>), String> {
    file_row(app, id, file, |row| {
        row.insert("state".to_owned(), json!("downloading"));
        row.remove("error");
        row.remove("why");
    });
    let path = fetch(app, key, id, project, file).await?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let bytes = std::fs::metadata(&path).map_or(0, |meta| meta.len());
    file_row(app, id, file, |row| {
        row.insert("state".to_owned(), json!("cutting"));
        row.insert("name".to_owned(), json!(name));
        row.insert("bytes".to_owned(), json!(bytes));
        row.insert("total".to_owned(), json!(bytes));
    });
    let ranges = crate::script_layout::file_ranges(project, file);
    let cut = excerpts(&path, &ranges).await?;
    file_row(app, id, file, |row| {
        row.insert("state".into(), json!("done"));
    });
    Ok((path, cut))
}

/// Where a script's footage file is fetched from, as a media's `origin`: a YouTube video or a Drive file. None for a
/// shared original (it's Edit's cloud's own) and anything else.
pub fn origin_of(file: &str) -> Option<String> {
    if let Some(video) = file.strip_prefix("youtube:") {
        return crate::cloud_media::youtube_id_ok(video).then(|| file.to_owned());
    }
    (!file.contains(':') && crate::cloud_media::drive_id_ok(file)).then(|| format!("drive:{file}"))
}

/// An excerpt's `origin`: its file's, with the seconds of it the excerpt holds unless it's the whole file.
pub fn excerpt_origin(from: &str, excerpt: &Excerpt, whole: &Path) -> String {
    if excerpt.path == whole {
        from.to_owned()
    } else {
        format!("{from}#{}-{}", excerpt.from, excerpt.to)
    }
}

// ------------------------------------------------------------------------------------------------- fetching

fn drive_dir(app: &App) -> PathBuf {
    app.store.home().join("media").join("drive")
}

/// A copy of `file` the script the project came from keeps on this computer (its `edit-shared.json`).
fn script_copy(app: &App, project: &Project, file: &str) -> Option<PathBuf> {
    let source = project.script.as_ref()?.source.as_deref()?;
    let script = crate::project_script::script_of_source(source)?;
    let dir = crate::script::store::script_dir(&crate::script::data_of(app), script).ok()?;
    let kept: Vec<Value> =
        serde_json::from_str(&std::fs::read_to_string(dir.join("edit-shared.json")).ok()?).ok()?;
    kept.iter()
        .filter(|entry| entry.get("source").and_then(Value::as_str) == Some(file))
        .filter_map(|entry| entry.get("file").and_then(Value::as_str))
        .map(|relative| dir.join(relative))
        .find(|path| path.is_file() && !relative_escapes(&dir, path))
}

fn relative_escapes(dir: &Path, path: &Path) -> bool {
    path.components()
        .any(|part| matches!(part, std::path::Component::ParentDir))
        || !path.starts_with(dir)
        || match (dir.canonicalize(), path.canonicalize()) {
            (Ok(root), Ok(actual)) => !actual.starts_with(root),
            _ => true,
        }
}

/// The shared original's key a block's notes name ("Shared original: <key>").
fn shared_key(project: &Project, file: &str) -> Option<String> {
    project
        .script
        .iter()
        .flat_map(|script| &script.blocks)
        .filter_map(|block| match block {
            ScriptBlock::Footage {
                file: own, notes, ..
            } if own == file => Some(notes),
            _ => None,
        })
        .flatten()
        .find_map(|note| {
            note.strip_prefix("Shared original: ")
                .map(|key| key.trim().to_owned())
        })
}

fn source_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_'))
}

/// Brings footage file `file` to this computer.
pub(crate) async fn fetch(
    app: &Arc<App>,
    key: &str,
    id: &str,
    project: &Project,
    file: &str,
) -> Result<PathBuf, String> {
    if let Some(path) = script_copy(app, project, file) {
        return Ok(path);
    }
    if let Some(url) = preview::post_url(file) {
        return crate::script::posts::download(app, &url, &drive_dir(app).join("posts")).await;
    }
    if let Some(video) = file.strip_prefix("youtube:") {
        if !source_id(video) {
            return Err("Invalid YouTube file id".into());
        }
        let dest = drive_dir(app)
            .join("youtube")
            .join(video)
            .join(format!("{video}.mp4"));
        let url = format!("https://www.youtube.com/watch?v={video}");
        crate::script::sources::fetch_video(app, &url, &dest, None, None).await?;
        return Ok(dest);
    }
    if let Some(hex) = file.strip_prefix("sha256:") {
        if !source_id(hex) {
            return Err("Invalid shared file id".into());
        }
        let original = shared_key(project, file)
            .filter(|original| {
                original.starts_with(&format!("edit/originals/sha256/{hex}/"))
                    && !original.contains("..")
            })
            .ok_or_else(|| format!("{file} has no shared original named in the script"))?;
        let name = original.rsplit('/').next().unwrap_or("footage").to_owned();
        return shared_original(
            app,
            key,
            &drive_dir(app).join("shared").join(hex),
            &original,
            &name,
        )
        .await;
    }
    if !source_id(file) {
        return Err(format!(
            "Footage from {file} can't be brought in on this version of Edit's server yet: give a Drive or YouTube link for it."
        ));
    }
    let _ = id;
    let name = crate::drive_import::name_of(app, file).await?;
    crate::drive_import::download(app, &drive_dir(app).join(file), file, &name, key, None).await
}

/// A shared original from Edit's cloud (R2, presigned through the relay), kept at `dir/name`.
async fn shared_original(
    app: &App,
    key: &str,
    dir: &Path,
    original: &str,
    name: &str,
) -> Result<PathBuf, String> {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    let dest = dir.join(name);
    if dest.is_file() {
        return Ok(dest);
    }
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|error| error.to_string())?;
    let url = crate::script::cloud::presign(app, original, "GET")
        .await
        .map_err(|problem| problem.message)?;
    let answer = app
        .relay
        .http()
        .get(url)
        .timeout(Duration::from_secs(6 * 3600))
        .send()
        .await
        .map_err(|error| {
            format!(
                "Edit's cloud didn't answer: {}",
                crate::service::words(&error)
            )
        })?;
    if !answer.status().is_success() {
        return Err(format!(
            "The shared original didn't download (HTTP {})",
            answer.status().as_u16()
        ));
    }
    let partial = dir.join(format!("{name}.partial"));
    let mut out = tokio::fs::File::create(&partial)
        .await
        .map_err(|error| error.to_string())?;
    let mut pieces = answer.bytes_stream();
    let mut beat = Instant::now();
    while let Some(piece) = pieces.next().await {
        let piece = piece
            .map_err(|error| format!("Download stopped: {}", crate::service::words(&error)))?;
        out.write_all(&piece)
            .await
            .map_err(|error| error.to_string())?;
        if beat.elapsed() > Duration::from_secs(30) {
            app.jobs.beat(key);
            beat = Instant::now();
        }
    }
    out.flush().await.map_err(|error| error.to_string())?;
    drop(out);
    tokio::fs::rename(&partial, &dest)
        .await
        .map_err(|error| error.to_string())?;
    Ok(dest)
}

// ------------------------------------------------------------------------------------------------- excerpts

/// Merged, padded spans of a file that `ranges` (seconds) need.
pub fn spans(ranges: &[(f64, f64)], duration: f64) -> Vec<(f64, f64)> {
    let mut sorted: Vec<(f64, f64)> = ranges
        .iter()
        .map(|(from, to)| {
            (
                (from - HANDLE_SECONDS).max(0.0),
                (to + HANDLE_SECONDS).min(duration),
            )
        })
        .filter(|(from, to)| to > from)
        .collect();
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged: Vec<(f64, f64)> = Vec::new();
    for (from, to) in sorted {
        match merged.last_mut() {
            Some(last) if from - last.1 < MERGE_SECONDS => last.1 = last.1.max(to),
            _ => merged.push((from, to)),
        }
    }
    merged
}

/// The extension of an excerpt cut from a file with `ext` (script.ts `excerptExtension`).
pub fn excerpt_extension(ext: &str) -> String {
    let lower = ext.to_lowercase();
    if [
        "vob", "mpg", "mpeg", "m2p", "ps", "dat", "webm", "ogv", "asf", "wmv",
    ]
    .contains(&lower.as_str())
    {
        return "mp4".to_owned();
    }
    if [
        "wav", "wave", "aif", "aiff", "aifc", "flac", "mp3", "ogg", "oga", "opus", "wma", "amr",
        "au", "snd", "ac3", "dts",
    ]
    .contains(&lower.as_str())
    {
        return "m4a".to_owned();
    }
    ext.to_owned()
}

fn tool(name: &str) -> String {
    crate::config::tool(name).to_string_lossy().into_owned()
}

/// The last keyframe at or before `time` (seconds), else 0.
async fn keyframe_before(path: &Path, time: f64) -> Result<f64, String> {
    for window in [20.0, 120.0, 600.0] {
        let from = (time - window).max(0.0);
        let owned = path.to_path_buf();
        let points = tokio::task::spawn_blocking(move || {
            edit_engine::probe::keyframes(
                &owned,
                edit_engine::probe::Span::Between(from, time + 0.001),
                true,
                Duration::from_secs(120),
            )
        })
        .await
        .map_err(|error| format!("Finding the excerpt's keyframe: {error}"))?
        .map_err(|error| {
            format!("Finding the excerpt's keyframe: the footage couldn't be read ({error})")
        })?;
        let best = points
            .into_iter()
            .filter(|pts| *pts <= time + 1e-6)
            .fold(None, |best: Option<f64>, pts| {
                Some(best.map_or(pts, |best| best.max(pts)))
            });
        if let Some(best) = best {
            return Ok(best);
        }
        if from == 0.0 {
            break;
        }
    }
    Ok(0.0)
}

/// Cuts `start..to` seconds of `source` into `out`: picture copied from the keyframe at `start` (or encoded), sound
/// re-encoded to start with it.
async fn cut(source: &Path, start: f64, to: f64, out: &Path, copy: bool) -> Result<(), String> {
    let mut argv: Vec<String> = [
        tool("ffmpeg").as_str(),
        "-v",
        "error",
        "-nostdin",
        "-y",
        "-ss",
        &format!("{start:.6}"),
        "-i",
        &source.to_string_lossy(),
        "-t",
        &format!("{:.6}", to - start),
        "-map",
        "0:v:0?",
        "-map",
        "0:a?",
    ]
    .iter()
    .map(|part| (*part).to_owned())
    .collect();
    if copy {
        argv.extend(["-c:v", "copy"].map(str::to_owned));
    } else {
        argv.extend(
            [
                "-vf",
                "pad=ceil(iw/2)*2:ceil(ih/2)*2",
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-crf",
                "16",
                "-pix_fmt",
                "yuv420p",
            ]
            .map(str::to_owned),
        );
    }
    argv.extend(["-c:a", "aac", "-b:a", "192k"].map(str::to_owned));
    argv.push(out.to_string_lossy().into_owned());
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let most = Duration::from_secs((120.0 + (to - start) * 2.0) as u64);
    let output = crate::process::run_async(argv, most)
        .await
        .map_err(|error| format!("ffmpeg: {error}"))?;
    if !output.status.success() {
        let _ = std::fs::remove_file(out);
        let said = output.stderr_text();
        if said.contains("No space left on device") {
            return Err("This computer is out of room to cut the footage's excerpts: make room, and Edit goes on by itself.".to_owned());
        }
        diag::warn(
            "script",
            &format!(
                "cutting an excerpt: {}",
                crate::process::last_line(&said, "ffmpeg failed")
            ),
        );
        return Err("Couldn't cut an excerpt from the footage.".to_owned());
    }
    let length = crate::script::media::streams(out)
        .await
        .map(|streams| streams.duration_ms / 1000.0)
        .unwrap_or(0.0);
    if length < (to - start) * 0.5 {
        let _ = std::fs::remove_file(out);
        return Err(format!(
            "The excerpt cut from the footage came out wrong ({length:.1} s of {:.1} s).",
            to - start
        ));
    }
    Ok(())
}

/// Cuts the parts of `source` that `ranges` need into excerpt files beside it (reused if already cut). Footage
/// mostly used anyway stays whole.
pub async fn excerpts(source: &Path, ranges: &[(f64, f64)]) -> Result<Vec<Excerpt>, String> {
    let streams = crate::script::media::streams(source).await?;
    let duration = streams.duration_ms / 1000.0;
    let needed = spans(ranges, duration);
    let used: f64 = needed.iter().map(|(from, to)| to - from).sum();
    if needed.is_empty() || used >= duration * 0.6 {
        return Ok(vec![Excerpt {
            path: source.to_path_buf(),
            from: 0.0,
            to: duration,
        }]);
    }
    let mut out = Vec::new();
    for (from, to) in needed {
        let start = if streams.video {
            keyframe_before(source, from).await?
        } else {
            from
        };
        let path = excerpt_path(source, start, to);
        if !path.is_file() {
            cut_into(source, start, to, &path, streams.video, true).await?;
        }
        out.push(Excerpt {
            path,
            from: start,
            to,
        });
    }
    Ok(out)
}

/// Where the excerpt of `source` from `start` to `to` seconds is kept: beside it, in `excerpts/`.
fn excerpt_path(source: &Path, start: f64, to: f64) -> PathBuf {
    let dir = source.parent().map_or_else(
        || PathBuf::from("excerpts"),
        |parent| parent.join("excerpts"),
    );
    let stem: String = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "footage".to_owned())
        .chars()
        .take(20)
        .collect();
    let ext = excerpt_extension(
        &source
            .extension()
            .map(|ext| ext.to_string_lossy().into_owned())
            .unwrap_or_else(|| "mp4".to_owned()),
    );
    dir.join(format!(
        "{stem} {}-{}-{:016x}-{:016x}.{ext}",
        crate::script_layout::clock(start),
        crate::script_layout::clock(to),
        start.to_bits(),
        to.to_bits()
    ))
}

/// Cuts `start..to` of `source` into `path` through a partial beside it: the picture copied from the keyframe at
/// `start` when `copy` (encoded when that fails), else encoded from that very second.
async fn cut_into(
    source: &Path,
    start: f64,
    to: f64,
    path: &Path,
    video: bool,
    copy: bool,
) -> Result<(), String> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|error| error.to_string())?;
    let ext = path
        .extension()
        .map(|ext| ext.to_string_lossy().into_owned())
        .unwrap_or_else(|| "mp4".to_owned());
    let partial = dir.join(format!(
        ".cutting-{}-{}-{}.{ext}",
        std::process::id(),
        now_ms(),
        crate::transcribe::uuid()
            .chars()
            .take(8)
            .collect::<String>()
    ));
    let made = match cut(source, start, to, &partial, copy).await {
        Ok(()) => Ok(()),
        Err(_) if video && copy => cut(source, start, to, &partial, false).await,
        Err(error) => Err(error),
    };
    if let Err(error) = made {
        let _ = std::fs::remove_file(&partial);
        return Err(error);
    }
    std::fs::rename(&partial, path).map_err(|error| error.to_string())
}

/// The excerpt of `source` from `from` to `to` seconds cut again (refetch.rs), as `excerpts` cut it for the import:
/// from the same keyframe when `from` is one of `source`'s (the same file: as a rule the same bytes, reused when
/// it's still here), else encoded from that very second so it starts where the one it stands for did.
pub async fn excerpt_again(source: &Path, from: f64, to: f64) -> Result<PathBuf, String> {
    let streams = crate::script::media::streams(source).await?;
    let start = if streams.video {
        keyframe_before(source, from).await?
    } else {
        from
    };
    let same = (start - from).abs() < 1e-6;
    let path = if same {
        excerpt_path(source, from, to)
    } else {
        excerpt_path(source, from, to).with_extension("encoded.mp4")
    };
    if !path.is_file() {
        cut_into(source, from, to, &path, streams.video, same).await?;
    }
    Ok(path)
}

// ------------------------------------------------------------------------------------------------- precise cuts

fn bare(word: &str) -> String {
    word.chars()
        .filter(|char| char.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// A cue word that's spoken ("*Victim groans*" describes a sound, not a word).
fn spoken(word: &str) -> Option<String> {
    if word.starts_with(['*', '(', '[']) || word.ends_with(['*', ')', ']']) {
        return None;
    }
    Some(bare(word)).filter(|normal| !normal.is_empty())
}

fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut previous = i;
        let mut left = i + 1;
        for j in 1..row.len() {
            let here = row.get(j).copied().unwrap_or(0);
            let value = (previous + usize::from(b.get(j - 1) != Some(&ca)))
                .min(left + 1)
                .min(here + 1);
            if let Some(slot) = row.get_mut(j) {
                *slot = value;
            }
            previous = here;
            left = value;
        }
        if let Some(first) = row.first_mut() {
            *first = i + 1;
        }
    }
    row.last().copied().unwrap_or(0)
}

/// How well a transcript word matches a cue word: 0 the same, 1 the same spelt a little differently, `None` not it.
pub fn likeness(given: &str, cue: &str) -> Option<u8> {
    let word = bare(given);
    if word == cue {
        return Some(0);
    }
    let shortest = word.chars().count().min(cue.chars().count());
    if shortest < 4 {
        return None;
    }
    let stem = |text: &str| -> String {
        let mut out = text.to_owned();
        if out.ends_with("es") && out.len() >= 5 {
            out.truncate(out.len() - 2);
        }
        if out.ends_with('s') && out.len() > 3 {
            out.truncate(out.len() - 1);
        }
        out
    };
    let (a, b) = (stem(&word), stem(cue));
    let allowed = if shortest >= 8 { 2 } else { 1 };
    (a == b || a == cue || b == word || edit_distance(&a, &b) <= allowed).then_some(1)
}

/// The room a footage block gets before its first word and after its last: more beside a cut-in.
pub fn pads_of(blocks: &[ScriptBlock], index: usize) -> (f64, f64) {
    let beside = |other: Option<&ScriptBlock>| matches!(other, Some(ScriptBlock::Narration { .. }));
    (
        if beside(index.checked_sub(1).and_then(|at| blocks.get(at))) {
            CUT_IN_PAD
        } else {
            WORD_PAD
        },
        if beside(blocks.get(index + 1)) {
            CUT_IN_PAD
        } else {
            WORD_PAD
        },
    )
}

/// Where to cut a range written `start..end` whose first and last words are `cue`: just before the first, just
/// after the last, never into a neighbouring word (transcript clock).
pub fn align(
    words: &[Word],
    cue: &[String; 2],
    start: f64,
    end: f64,
    pads: (f64, f64),
) -> (Option<f64>, Option<f64>) {
    align_waveform(words, &[], cue, start, end, pads)
}

fn align_waveform(
    words: &[Word],
    peaks: &[u8],
    cue: &[String; 2],
    start: f64,
    end: f64,
    pads: (f64, f64),
) -> (Option<f64>, Option<f64>) {
    const SETTLE: f64 = 0.06;
    let nearest = |wanted: Option<String>, time: f64, at: &dyn Fn(&Word) -> f64| -> Option<usize> {
        let wanted = wanted?;
        let mut best: Option<(u8, f64, usize)> = None;
        for (index, word) in words.iter().enumerate() {
            let distance = (at(word) - time).abs();
            if distance > CUE_SEARCH {
                continue;
            }
            let Some(score) = likeness(&word.text, &wanted) else {
                continue;
            };
            if best.is_none_or(|(kept, kept_distance, _)| {
                score < kept || (score == kept && distance < kept_distance)
            }) {
                best = Some((score, distance, index));
            }
        }
        best.map(|(_, _, index)| index)
    };
    let [first_cue, last_cue] = cue;
    let first = nearest(spoken(first_cue), start, &|word: &Word| word.start);
    let last = nearest(spoken(last_cue), end + 0.5, &|word: &Word| word.end);
    let cut_in = first.and_then(|first| {
        let word = words.get(first)?;
        let before = first
            .checked_sub(1)
            .and_then(|at| words.get(at))
            .filter(|previous| previous.end <= word.start)
            .map(|previous| previous.end);
        let cut = match before {
            Some(before) if word.start - before < RUN_ON => reuse_cases::quiet(
                peaks,
                (word.start - SETTLE).max(before),
                word.start + SETTLE.min((word.end - word.start).max(0.0)) / 2.,
                word.start,
            ),
            Some(before) => (word.start - pads.0).max((before + NEIGHBOUR_GAP).min(word.start)),
            None => word.start - pads.0,
        };
        Some(cut.min(word.start + EDGE_SLACK).max(0.0))
    });
    let cut_out = last.and_then(|last| {
        let word = words.get(last)?;
        let after = words
            .get(last + 1)
            .filter(|next| next.start >= word.end)
            .map(|next| next.start);
        let cut = match after {
            Some(after) if after - word.end < RUN_ON => reuse_cases::quiet(
                peaks,
                word.end - SETTLE.min((word.end - word.start).max(0.0)) / 2.,
                (word.end + SETTLE).min(after),
                word.end,
            ),
            Some(after) => (word.end + pads.1).min((after - NEIGHBOUR_GAP).max(word.end)),
            None => word.end + pads.1,
        };
        #[allow(clippy::cast_precision_loss)]
        let letters = word
            .text
            .chars()
            .filter(|char| char.is_alphanumeric())
            .count() as f64;
        let heard = if word.end - word.start < 0.15 {
            word.start + (0.06 * letters).max(0.2)
        } else {
            word.end
        };
        Some(cut.max((heard - EDGE_SLACK).min(after.unwrap_or(f64::MAX))))
    });
    match (cut_in, cut_out) {
        (Some(cut_in), Some(cut_out)) if cut_in >= cut_out => (None, None),
        found => found,
    }
}

/// The words of media `path`, heard first when they aren't yet; `None` when they don't come within `WORDS_WAIT`.
async fn words_for(app: &Arc<App>, path: &str, has_audio: bool) -> Option<Vec<Word>> {
    if let Some(found) = crate::hearing::transcript_of(app, path) {
        return Some(found.words);
    }
    if !has_audio {
        return None;
    }
    crate::hearing::transcribe(app, path, true, &[], false, true);
    let most = *WORDS_WAIT.lock();
    let began = Instant::now();
    loop {
        if let Some(found) = crate::hearing::transcript_of(app, path) {
            return Some(found.words);
        }
        let status = app.media.status(path);
        if status
            .transcript_error
            .as_deref()
            .is_some_and(|error| crate::failure::CREDIT.is_match(error))
        {
            return None;
        }
        if matches!(
            status.transcript,
            crate::media::Stage::Failed | crate::media::Stage::Skipped
        ) || began.elapsed() >= most
        {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

// ------------------------------------------------------------------------------------------------- the layout

/// Imports the excerpts, finds each range's media and exact cut, and lays out every block it can.
async fn place(
    app: &Arc<App>,
    id: &str,
    done: &[(String, Vec<Excerpt>)],
    origins: &HashMap<PathBuf, String>,
    recut: bool,
) -> Result<(), String> {
    set_state(app, id, "placing");
    let paths: Vec<(String, Option<String>)> = done
        .iter()
        .flat_map(|(_, cut)| cut)
        .map(|excerpt| {
            (
                excerpt.path.to_string_lossy().into_owned(),
                origins.get(&excerpt.path).cloned(),
            )
        })
        .collect();
    let by_input = if !paths.is_empty() {
        let imported = {
            let (app, id) = (Arc::clone(app), id.to_owned());
            tokio::task::spawn_blocking(move || {
                crate::import::import_from(&app, &id, &paths, false, "script")
            })
            .await
            .map_err(|error| error.to_string())??
        };
        if let Some(error) = imported.errors.first() {
            return Err(error.clone());
        }
        crate::import::remember_added(app, id, &imported.added);
        imported.by_input
    } else {
        HashMap::new()
    };
    let files: HashMap<String, Vec<Excerpt>> = done.iter().cloned().collect();
    let canonical =
        |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let (live, ()) = app.store.update(id, "script", |project| {
        let by_path: HashMap<PathBuf, String> = project
            .media
            .iter()
            .map(|media| (canonical(Path::new(&media.path)), media.id.clone()))
            .collect();
        let inserting = pending_case(project);
        let placed_before: Vec<bool> = project
            .script
            .iter()
            .flat_map(|script| &script.blocks)
            .map(|block| placed(project, block))
            .collect();
        let Some(script) = project.script.as_mut() else {
            return Ok(());
        };
        for (index, block) in script.blocks.iter_mut().enumerate() {
            if inserting && placed_before.get(index).copied().unwrap_or(false) {
                continue;
            }
            let ScriptBlock::Footage {
                file,
                start,
                end,
                label,
                notes,
                media,
                media_start,
                words,
                ..
            } = block
            else {
                continue;
            };
            if words.is_none() {
                *words = preview::cue_words(notes);
            }
            let Some(found) = files.get(file.as_str()).and_then(|cut| {
                cut.iter()
                    .find(|excerpt| excerpt.from <= *start + 1e-6 && *end <= excerpt.to + 1e-6)
            }) else {
                continue;
            };
            if (preview::reused_label(label) || label == preview::WHOLE_SOURCE) && found.from == 0.0
            {
                *end = found.to;
            }
            let Some(media_id) = by_input
                .get(&found.path)
                .filter(|id| project.media.iter().any(|item| &item.id == *id))
                .or_else(|| by_path.get(&canonical(&found.path)))
            else {
                return Err(
                    "The imported footage is no longer in the project. Retry the import."
                        .to_owned(),
                );
            };
            *media = Some(media_id.clone());
            *media_start = (found.from > 0.0).then_some(found.from);
        }
        Ok(())
    })?;
    // The words that time each cut.
    set_state(app, id, "transcribing");
    let mut heard: HashMap<String, Vec<Word>> = HashMap::new();
    let mut waveforms = HashMap::new();
    let wanted: HashSet<String> = live
        .project
        .script
        .iter()
        .flat_map(|script| &script.blocks)
        .filter(|block| !pending_case(&live.project) || !placed(&live.project, block))
        .filter_map(|block| match block {
            ScriptBlock::Footage {
                media: Some(media),
                words,
                label,
                ..
            } if words.is_some() || preview::reuse_case_of(label).is_some() => Some(media.clone()),
            _ => None,
        })
        .collect();
    let mut late = 0;
    for media_id in &wanted {
        let Some(media) = live.project.media(media_id) else {
            continue;
        };
        match words_for(app, &media.path, media.has_audio).await {
            Some(words) => {
                if let Ok(peaks) = std::fs::read(app.media.paths(&media.path).peaks) {
                    waveforms.insert(media_id.clone(), peaks);
                }
                heard.insert(media_id.clone(), words);
            }
            None => {
                if let Some(error) = app
                    .media
                    .status(&media.path)
                    .transcript_error
                    .filter(|message| crate::failure::CREDIT.is_match(message))
                {
                    return Err(error);
                }
                late += 1;
            }
        }
    }
    if late > 0 {
        after_line(app, id, "words", "failed", Some(&format!("{late} of {} files' words didn't come in time: their ranges are cut on the script's times", wanted.len())));
    }
    // Find the requested case before taking the store lock. A block may have moved while we waited.
    let mut cases = HashMap::new();
    let mut problems = Vec::new();
    for block in live.project.script.iter().flat_map(|script| &script.blocks) {
        let ScriptBlock::Footage {
            file,
            label,
            media: Some(media_id),
            media_start,
            ..
        } = block
        else {
            continue;
        };
        let Some(number) = preview::reuse_case_of(label) else {
            continue;
        };
        if pending_case(&live.project) && placed(&live.project, block) {
            continue;
        }
        let Some(media) = live.project.media(media_id) else {
            continue;
        };
        let key = (media_id.clone(), number);
        if cases.contains_key(&key) {
            continue;
        }
        let result = if media_start.unwrap_or_default() != 0.0 {
            Err("only part of the video was downloaded".to_owned())
        } else {
            let words = heard.get(media_id).map_or(&[][..], Vec::as_slice);
            reuse_cases::find(app, file, number, media, words).await
        };
        let span = result.unwrap_or_else(|why| {
            problems.push(format!("Case {number} of “{}” wasn't found: {why}. The whole available video plays there. Trim it to the case on the timeline.", media.name));
            let offset=media_start.unwrap_or_default();
            [offset, offset+media.duration]
        });
        cases.insert(key, span);
    }
    if !cases.is_empty() {
        if problems.is_empty() {
            after_line(app, id, "reuse", "done", None);
        } else {
            after_line(app, id, "reuse", "failed", Some(&problems.join(" ")));
        }
    }
    set_state(app, id, "placing");
    app.store.update(id, "script", |project| {
        let inserting = pending_case(project);
        let previous: HashSet<String> = project.clips.iter().map(|clip| clip.id.clone()).collect();
        let placed_before: Vec<bool> = project
            .script
            .iter()
            .flat_map(|script| &script.blocks)
            .map(|block| placed(project, block))
            .collect();
        let Some(script) = project.script.as_mut() else { return Ok(()) };
        let shapes = script.blocks.clone();
        for (index, block) in script.blocks.iter_mut().enumerate() {
            if inserting && placed_before.get(index).copied().unwrap_or(false) {
                continue;
            }
            if let ScriptBlock::Footage { start, end, label, media: Some(media), cut, .. } = block {
                if let Some(span) = preview::reuse_case_of(label).and_then(|number| cases.get(&(media.clone(),number))) {
                    [*start, *end] = *span;
                    *cut = None;
                    continue;
                }
            }
            let ScriptBlock::Footage { start, end, label, media: Some(media), media_start, words: Some(cue), cut, .. } = block else {
                continue;
            };
            if preview::reused_label(label) {
                continue;
            }
            let Some(words) = heard.get(media.as_str()) else { continue };
            let offset = media_start.unwrap_or(0.0);
            let (cut_in, cut_out) = align_waveform(words,waveforms.get(media.as_str()).map_or(&[][..],Vec::as_slice), cue, *start - offset, *end - offset, pads_of(&shapes, index));
            *cut = if cut_in.is_some() || cut_out.is_some() {
                Some([cut_in.map_or(*start, |at| at + offset), cut_out.map_or(*end, |at| at + offset)])
            } else {
                None
            };
        }
        if recut {
            crate::script_layout::clear_layout(project);
        } else if crate::script_layout::out_of_order(project) {
            return Err("some ranges came in after the rest was laid out: Re-cut to lay the script out again (it starts the layout over)".to_owned());
        }
        crate::script_layout::lay_out(project);
        if inserting {
            crate::script_layout::finish_case(project, &previous)?;
        }
        Ok(())
    })?;
    Ok(())
}

/// Lays out again every placed range at its words (after a transcript came in): each footage clip's in and out
/// moved to its cut, what follows rippled. What changed.
pub async fn realign(app: &Arc<App>, id: &str) -> Result<Vec<Value>, String> {
    let live = app.store.get(id).ok_or("no such project")?;
    let mut heard: HashMap<String, Vec<Word>> = HashMap::new();
    let mut waveforms = HashMap::new();
    for block in live.project.script.iter().flat_map(|script| &script.blocks) {
        if let ScriptBlock::Footage {
            media: Some(media),
            words: Some(_),
            clip: Some(_),
            ..
        } = block
        {
            if heard.contains_key(media) {
                continue;
            }
            if let Some(found) = live
                .project
                .media(media)
                .and_then(|media| crate::hearing::transcript_of(app, &media.path))
            {
                if let Some(peaks) = live
                    .project
                    .media(media)
                    .and_then(|item| std::fs::read(app.media.paths(&item.path).peaks).ok())
                {
                    waveforms.insert(media.clone(), peaks);
                }
                heard.insert(media.clone(), found.words);
            }
        }
    }
    let (_, changed) = app.store.update(id, "agent", |project| {
        let fps = project.fps();
        let blocks = project
            .script
            .as_ref()
            .map(|script| script.blocks.clone())
            .unwrap_or_default();
        let mut changed = Vec::new();
        for (index, block) in blocks.iter().enumerate() {
            let ScriptBlock::Footage {
                start,
                end,
                media: Some(media),
                media_start,
                words: Some(cue),
                clip: Some(clip_id),
                cut: was,
                ..
            } = block
            else {
                continue;
            };
            let Some(words) = heard.get(media) else {
                continue;
            };
            let offset = media_start.unwrap_or(0.0);
            let (cut_in, cut_out) = align_waveform(
                words,
                waveforms.get(media).map_or(&[][..], Vec::as_slice),
                cue,
                start - offset,
                end - offset,
                pads_of(&blocks, index),
            );
            if cut_in.is_none() && cut_out.is_none() {
                continue;
            }
            let now = [
                cut_in.map_or(*start, |at| at + offset),
                cut_out.map_or(*end, |at| at + offset),
            ];
            if was
                .is_some_and(|was| (was[0] - now[0]).abs() < 1e-3 && (was[1] - now[1]).abs() < 1e-3)
            {
                continue;
            }
            let Some(clip) = project.clip(clip_id).cloned() else {
                continue;
            };
            #[allow(clippy::cast_possible_truncation)]
            let frames = (((now[1] - now[0]) * fps).round() as i64).max(1);
            let delta = frames - clip.duration;
            let source_in = now[0] - offset;
            let old_end = clip.end();
            for other in &mut project.clips {
                let partner = other.id == clip.id
                    || (clip.link.is_some()
                        && other.link == clip.link
                        && other.start == clip.start);
                if partner {
                    other.duration = frames;
                    match &mut other.content {
                        edit_core::ClipContent::Video { source_in: at, .. }
                        | edit_core::ClipContent::Audio { source_in: at, .. } => *at = source_in,
                        _ => {}
                    }
                } else if other.start >= old_end {
                    other.start += delta;
                }
            }
            if let Some(ScriptBlock::Footage { cut, .. }) = project
                .script
                .as_mut()
                .and_then(|script| script.blocks.get_mut(index))
            {
                *cut = Some(now);
            }
            changed.push(json!({"clip": clip_id, "from": was, "to": now, "frames": delta}));
        }
        Ok(changed)
    })?;
    Ok(changed)
}

// ------------------------------------------------------------------------------------------------- what follows

/// Who narrates the project's video: never anyone on a Short, its channel's narrator, else its style's.
pub fn narration_of(app: &App, project: &Project) -> &'static str {
    if crate::addons::has(project, "short-form") {
        return "none";
    }
    let channel = app.channels.channel_of(project.channel.as_deref());
    match channel
        .as_ref()
        .and_then(|channel| channel.get("narration"))
        .and_then(|narration| narration.get("kind"))
        .and_then(Value::as_str)
    {
        Some("voice") => return "house",
        Some("recorded") => return "recording",
        _ => {}
    }
    match project.style {
        Style::Bodycam => "house",
        Style::Shorts => "none",
        _ => "recording",
    }
}

/// The recording placed or the cut-ins voiced, then the case's research asked for. Each says how it went on its
/// own line; none fails the import.
async fn follow_on(app: &Arc<App>, id: &str, recut: bool, inserting: bool) {
    set_state(app, id, "voicing");
    let Some(live) = app.store.get(id) else {
        return;
    };
    match narration_of(app, &live.project) {
        "recording" => {
            let has_audio = live.project.media.iter().any(|media| {
                media.kind == edit_core::MediaKind::Audio
                    && media.library.is_none()
                    && !live
                        .project
                        .clips
                        .iter()
                        .any(|clip| clip.media_id() == Some(media.id.as_str()))
            });
            if has_audio {
                after_line(app, id, "recording", "running", None);
                match crate::voiceover::place(app, id, None).await {
                    Ok(_) => after_line(app, id, "recording", "done", None),
                    Err(error) => after_line(app, id, "recording", "failed", Some(&error)),
                }
            }
        }
        "house" => {
            after_line(app, id, "voiceover", "running", None);
            match crate::voiceover::generate(app, id, true).await {
                Ok(done) if done.get("narration_held") == Some(&Value::Bool(true)) => after_line(
                    app,
                    id,
                    "voiceover",
                    "waiting",
                    Some(
                        "Narration is held for approval: no voice is paid for until it's approved.",
                    ),
                ),
                Ok(_) => after_line(app, id, "voiceover", "done", None),
                Err(error) => {
                    diag::warn("script", &format!("{id}: the voice-over: {error} (the edit is laid out; make it again from the agent)"));
                    after_line(app, id, "voiceover", "failed", Some(&error));
                }
            }
        }
        _ => {}
    }
    let home = app.store.home();
    let researched = !crate::research::articles(home, id).is_empty()
        || !crate::research::items(home, id).is_empty()
        || app
            .project_scripts
            .get(id)
            .and_then(|job| job.get("after").cloned())
            .and_then(|after| after.as_array().cloned())
            .is_some_and(|lines| {
                lines.iter().any(|line| {
                    line.get("step") == Some(&json!("research"))
                        && line.get("state") == Some(&json!("done"))
                })
            });
    let wants = app
        .store
        .get(id)
        .is_some_and(|live| crate::addons::has(&live.project, "case-research"));
    if !recut && !inserting && !researched && wants {
        match crate::agent::send(app, id, RESEARCH, None, None, "", Vec::new()).await {
            Ok(()) => after_line(
                app,
                id,
                "research",
                "done",
                Some("The agent is researching the case."),
            ),
            Err(error) => after_line(
                app,
                id,
                "research",
                "failed",
                Some(&format!("The research didn't start: {error}")),
            ),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn word(text: &str, start: f64, end: f64) -> Word {
        Word {
            text: text.to_owned(),
            start,
            end,
            speaker: None,
            confidence: None,
        }
    }

    #[test]
    fn excerpts_keep_where_their_file_came_from() {
        assert_eq!(
            origin_of("youtube:dQw4w9WgXcQ").as_deref(),
            Some("youtube:dQw4w9WgXcQ")
        );
        assert_eq!(origin_of("youtube:short"), None);
        assert_eq!(
            origin_of("1AbCdEfGhIjKlMn").as_deref(),
            Some("drive:1AbCdEfGhIjKlMn")
        );
        assert_eq!(origin_of(&format!("sha256:{}", "a".repeat(64))), None);
        let whole = Path::new("/d/a.mp4");
        let all = Excerpt {
            path: whole.to_path_buf(),
            from: 0.0,
            to: 12.5,
        };
        assert_eq!(excerpt_origin("drive:abc", &all, whole), "drive:abc");
        let part = Excerpt {
            path: PathBuf::from("/d/excerpts/a 1.mp4"),
            from: 61.061_333,
            to: 0.1 + 0.2,
        };
        let said = excerpt_origin("drive:abc", &part, whole);
        assert_eq!(said, "drive:abc#61.061333-0.30000000000000004");
        // Read back exactly.
        let (from, to) = said.split_once('#').unwrap().1.split_once('-').unwrap();
        assert_eq!(from.parse::<f64>().unwrap(), part.from);
        assert_eq!(to.parse::<f64>().unwrap(), part.to);
    }

    #[test]
    fn spans_pad_and_merge() {
        assert_eq!(
            spans(&[(30.0, 40.0), (100.0, 110.0), (600.0, 610.0)], 700.0),
            vec![(20.0, 120.0), (590.0, 620.0)]
        );
        assert_eq!(excerpt_extension("WAV"), "m4a");
        assert_eq!(excerpt_extension("mov"), "mov");
    }

    #[test]
    fn a_range_is_cut_at_its_words() {
        let words = vec![
            word("so", 9.0, 9.2),
            word("Officers", 10.3, 10.8),
            word("arrived", 10.9, 11.3),
            word("at", 11.4, 11.5),
            word("night.", 11.6, 12.0),
            word("Then", 13.0, 13.2),
        ];
        let (cut_in, cut_out) = align(
            &words,
            &["officer".to_owned(), "night".to_owned()],
            10.0,
            12.0,
            (WORD_PAD, CUT_IN_PAD),
        );
        assert!((cut_in.unwrap() - 10.22).abs() < 1e-9);
        assert!((cut_out.unwrap() - 12.4).abs() < 1e-9);
        assert_eq!(likeness("Priuses", "prius"), Some(1));
        assert_eq!(likeness("he", "she"), None);
    }
    #[test]
    fn close_words_use_a_quiet_frame_without_trimming_speech() {
        let words = [
            word("before", 0.5, 0.9),
            word("next", 1., 1.3),
            word("now", 1.4, 2.),
            word("after", 2.1, 2.4),
        ];
        let mut peaks = vec![180; 250];
        *peaks.get_mut(97).unwrap() = 0;
        *peaks.get_mut(205).unwrap() = 0;
        let cue = ["next".to_owned(), "now".to_owned()];
        let pads = (WORD_PAD, WORD_PAD);
        assert_eq!(
            align_waveform(&words, &peaks, &cue, 1., 2., pads),
            (Some(0.97), Some(2.05))
        );
        assert_eq!(align(&words, &cue, 1., 2., pads), (Some(1.), Some(2.)));
    }

    #[test]
    fn only_missing_and_repeated_transient_files_are_offered_for_replacement() {
        use crate::failure::Kind;
        assert!(!give_up(Kind::Passing, 2));
        assert!(give_up(Kind::Passing, 3));
        assert!(give_up(Kind::Person, 1));
        for kind in [
            Kind::Quota,
            Kind::Encoder,
            Kind::Room,
            Kind::Signin,
            Kind::Limit,
        ] {
            assert!(!give_up(kind, 100));
        }
        assert!(!source_id("../dir"));
        assert!(!source_id("/absolute"));
        assert!(source_id("file_4-a"));
    }
}
