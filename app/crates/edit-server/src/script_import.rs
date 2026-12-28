//! A script's import (script.ts `start`, `place`, `followOn`): the pipeline `project_script` runs as the project's
//! job. Each footage file the script needs is brought to this computer (a copy the script keeps here, a shared
//! original from Edit's cloud, a Drive file through the relay, a YouTube video), only the parts the script uses are
//! cut out (`excerpts`: whole when it uses most of it), the excerpts are imported, each range is matched to the media
//! it plays from and cut at its first and last words as the transcript times them (`align`), and the script is laid
//! out (`script_layout::lay_out`). What follows the layout has its own lines (`after`): the team's recording placed
//! on the cut-ins it reads (uploaded before the import starts, or fetched from the Doc), then any unvoiced
//! cut-ins spoken in the project's voice. On recording channels, those takes stand in until a recording reads
//! their lines. Projects with the `case-research` add-on then ask the agent to research the case. The edit stays
//! laid out if any of those steps fail.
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
//! Preparing local copies can take longer than fetching them. Show the queue and the current encode separately
//! from layout. If space runs out, keep the media already prepared and resume the missing work on the room timer.

mod reuse_cases;
mod streamed;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use edit_core::{Project, ScriptBlock, Style};
use futures_util::{stream, StreamExt};
use parking_lot::Mutex;
use serde_json::{json, Map, Value};

use crate::cloud_media::local_first;
use crate::failure::Failure;
use crate::files::now_ms;
use crate::import::Preparation;
use crate::jobs::{Job, Resume, Resumers, Settled, State, Until};
use crate::project_script::{laid_out, missing_files, pending_case, placed};
use crate::script::preview;
use crate::transcribe::Word;
use crate::{diag, App};

/// The durable job kind of a script's import (Bun's `keyOf("case", id)`).
pub const KIND: &str = "case";
/// How long the layout waits for the footage's words; later, it's laid out on the Doc's times.
pub static WORDS_WAIT: Mutex<Duration> = Mutex::new(Duration::from_secs(30 * 60));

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
    // A waiting job need not be due when Edit starts. Keep its question and
    // each file's retry time visible until the producer or timer resumes it.
    for mut listed in app.jobs.list_kind(KIND) {
        // Saved as failed by a restart before that was left to carry on (nightly-160 and earlier): it does now.
        if listed.state == State::Failed
            && listed
                .error
                .as_deref()
                .is_some_and(|error| error.ends_with(local_first::STOPPING))
        {
            let wait = Settled {
                retry_at: Some(now_ms()),
                ..Settled::default()
            };
            app.jobs.settle_with(&listed.key, State::Waiting, wait);
            if let Some(waiting) = app.jobs.get(&listed.key) {
                listed = waiting;
            }
        }
        if !matches!(
            listed.state,
            State::Waiting | State::Failed | State::GivenUp
        ) || app.project_scripts.working(&listed.project)
        {
            continue;
        }
        let Some(mut shown) = listed.args.get("import").filter(|v| v.is_object()).cloned() else {
            continue;
        };
        if let Some(fields) = shown.as_object_mut() {
            fields.insert(
                "state".into(),
                json!(if listed.state == State::Waiting {
                    "waiting"
                } else {
                    "failed"
                }),
            );
            if let Some(at) = listed.retry_at {
                fields.insert("retry_at".into(), json!(at));
            }
            if let Some(error) = listed.error {
                fields.insert("error".into(), json!(error));
            }
        }
        app.project_scripts.set(&listed.project, shown);
    }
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
                crate::project_script::start_with(
                    &app,
                    &job.project,
                    recut,
                    job.args.get("import"),
                );
                Ok(())
            })
        }),
    );
    out
}

// ------------------------------------------------------------------------------------------------- the job's line

/// Changes project `id`'s import line (its moved time with it).
fn change(app: &App, id: &str, edit: impl FnOnce(&mut Map<String, Value>)) {
    app.project_scripts.change(id, |job| {
        if !job.is_object() {
            *job = json!({"state":"downloading","files":[]});
        }
        if let Some(fields) = job.as_object_mut() {
            edit(fields);
            fields.insert("moved_ms".into(), json!(now_ms()));
        }
        app.store
            .events
            .emit_value(&json!({"type":"script","id":id,"job":job}));
    });
}

fn set_state(app: &App, id: &str, state: &str) {
    change(app, id, |job| {
        job.insert("state".to_owned(), json!(state));
        job.remove("preparing");
    });
}

/// A queued copy waits for the previous file or a foreground encode. Only real encoder progress
/// refreshes the job's heartbeat, so a stalled conversion is still detectable.
fn preparing(app: &App, id: &str, key: &str, current: usize, total: usize, stage: Preparation) {
    let queued = matches!(stage, Preparation::Queued);
    let mut part = Map::from_iter([
        ("current".into(), json!(current)),
        ("total".into(), json!(total)),
        ("queued".into(), json!(queued)),
    ]);
    if let Preparation::Encoding(percent) = stage {
        part.insert("percent".into(), json!(percent));
    }
    change(app, id, |job| {
        job.insert("preparing".into(), Value::Object(part));
    });
    match stage {
        Preparation::Queued => app
            .jobs
            .queued(key, "waiting to prepare footage", Map::new()),
        Preparation::Preparing | Preparation::Encoding(0) => {
            app.jobs.step(
                key,
                &format!("preparing footage {current} of {total}"),
                Map::new(),
            );
        }
        Preparation::Encoding(_) => app.jobs.beat(key),
    }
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
        job.remove("preparing");
    });
}

// ------------------------------------------------------------------------------------------------- the run

/// Project `id`'s import, from where it is: what's missing fetched and cut, the script laid out, then what follows.
async fn run(app: Arc<App>, id: String, recut: bool) {
    let Some(live) = app.store.get(&id) else {
        return;
    };
    let case = match crate::script_layout::pending_case_id(&live.project) {
        Ok(case) => case,
        Err(error) => {
            fail(&app, &id, &error);
            return;
        }
    };
    let inserting = case.is_some();
    if recut && inserting {
        fail(
            &app,
            &id,
            "Finish the pending case insertion before Re-cut.",
        );
        return;
    }
    let began = Instant::now();
    let previous = app.jobs.get(&crate::jobs::key_of(KIND, &id, ""));
    let saved = previous.as_ref().map(|job| &job.args);
    let voice_only = !recut
        && !inserting
        && (laid_out(&live.project)
            || saved
                .and_then(|args| args.get("voice_only"))
                .and_then(Value::as_bool)
                == Some(true));
    let case = case.as_deref().or_else(|| {
        if voice_only {
            saved
                .and_then(|args| args.get("voice_case"))
                .and_then(Value::as_str)
        } else {
            None
        }
    });
    let tries = if voice_only {
        saved
            .and_then(|args| args.get("voice_tries"))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    } else {
        0
    };
    let mut args = Map::from_iter([("recut".to_owned(), json!(recut))]);
    if let Some(tries) = saved.and_then(|args| args.get("file_tries")) {
        args.insert("file_tries".into(), tries.clone());
    }
    if let Some(shown) = app.project_scripts.get(&id) {
        args.insert("import".into(), shown);
    }
    if voice_only {
        args.extend(voice_args(case, tries));
    } else if let Some(request) = case {
        // The pending receipt is removed when placement commits, before speech starts.
        args.insert("voice_case".into(), json!(request));
    }
    let key = app.jobs.begin(KIND, &id, args, "", Some("downloading"));
    let result = if voice_only {
        Ok(None)
    } else {
        import(&app, &key, &id, recut).await
    };
    let result = match result {
        Ok(None) if !voice_only || crate::voiceover::unvoiced(&live.project) => {
            app.jobs.step(&key, "voicing", voice_args(case, tries));
            Ok(follow_on(&app, &id, recut, case, tries).await)
        }
        result => result,
    };
    // Cut off by Edit stopping: neither failed nor waiting, its job stays as it was and the next start carries it on
    // (Dec 27: "Moments Before Mom Of 4's Tinder Date" was saved as failed by a restart, with nothing to press).
    if !matches!(result, Ok(None)) && app.cloud_media.stopping.load(Ordering::Acquire) {
        diag::info(
            "script",
            &format!("{id}: Edit is stopping; the import carries on after it"),
        );
        return;
    }
    match result {
        Ok(None) => {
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
        Ok(Some(mut wait)) => {
            let at = wait.retry_at;
            change(&app, &id, |job| {
                if let Some(at) = at {
                    job.insert("retry_at".to_owned(), json!(at));
                } else {
                    job.remove("retry_at");
                }
            });
            if let Some(shown) = app.project_scripts.get(&id) {
                wait.args.insert("import".into(), shown);
            }
            app.jobs.settle_with(&key, State::Waiting, wait);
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
    let saved = app.jobs.get(key).map(|job| job.args).unwrap_or_default();
    let previous = saved.get("file_tries").unwrap_or(&Value::Null);
    let rows = saved
        .get("import")
        .and_then(|job| job.get("files"))
        .and_then(Value::as_array);
    let mut attempts = Map::new();
    let mut all_lost = true;
    let mut retry_at: Option<u64> = None;
    let mut person = false;
    let now = now_ms();
    let mut pending = Vec::new();
    for (index, file) in files.iter().enumerate() {
        let row = rows.and_then(|rows| {
            rows.iter()
                .find(|row| row.get("file").and_then(Value::as_str) == Some(file.as_str()))
        });
        let tries = previous
            .get(file)
            .and_then(Value::as_u64)
            .or_else(|| row.and_then(|r| r.get("tries")?.as_u64()))
            .unwrap_or_default();
        if let Some((next, failure)) = row.and_then(|row| deferred(row, now)) {
            retry_at = Some(retry_at.map_or(next, |at| at.min(next)));
            let kind = crate::failure::kind_of(&failure);
            all_lost &= give_up(kind, tries);
            person |= !crate::failure::waits_by_itself(kind);
            attempts.insert(file.clone(), json!(tries));
            failed.push((file.clone(), failure));
        } else {
            pending.push((index, file.clone(), tries));
        }
    }
    // Poll at most three downloads at a time. Collect errors and successful excerpts in script order. Each file is got
    // ready as it lands, while the rest still come.
    let arrived = Arc::new(crate::import::Arrived::default());
    let downloads = stream::iter(pending).map(|(index, file, tries)| {
        let (project, arrived) = (Arc::clone(&project), Arc::clone(&arrived));
        async move {
            let outcome = download_file(app, key, id, &project, &file).await;
            if let Ok((_, cut)) = &outcome {
                for excerpt in cut {
                    let hear = timed_by_words(&project, &file, excerpt);
                    arrived.get_ready(app, id, &excerpt.path, hear);
                }
            }
            (index, file, tries, outcome)
        }
    });
    let mut results = downloads.buffer_unordered(3).collect::<Vec<_>>().await;
    results.sort_by_key(|(index, _, _, _)| *index);
    let now = now_ms();
    for (_, file, prior, outcome) in results {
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
                let tries = prior.saturating_add(1);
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
        Map::from_iter([
            ("file_tries".into(), Value::Object(attempts)),
            (
                "import".into(),
                app.project_scripts.get(id).unwrap_or_default(),
            ),
        ]),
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
    match place(app, key, id, &done, &origins, &arrived, recut).await {
        Err(error) if crate::failure::surely_words(&error) == Some(crate::failure::Kind::Room) => {
            let kind = crate::failure::Kind::Room;
            let retry_at = crate::failure::next_try(kind, 0, now_ms(), None, false);
            let line = crate::failure::wait_line(kind, &error, retry_at);
            diag::warn("script", &format!("{id}: {line}"));
            change(app, id, |job| {
                job.remove("preparing");
                job.insert("state".into(), json!("waiting"));
                job.insert("waiting_on".into(), json!(kind));
                job.insert("error".into(), json!(line));
            });
            Ok(Some(Settled {
                retry_at,
                args: Map::from_iter([("waiting_on".into(), json!(kind))]),
                step: Some("waiting for disk space".to_owned()),
                ..Settled::default()
            }))
        }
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

// The job table wakes the import at the earliest deadline. A later
// deadline belongs to a different file: it neither gets retried nor counts
// as another failure merely because a sibling woke the job.
fn deferred(row: &Value, now: u64) -> Option<(u64, Failure)> {
    use crate::failure::Kind;
    if !matches!(row.get("state")?.as_str()?, "waiting" | "failed") {
        return None;
    }
    let at = row.get("retry_at")?.as_u64()?;
    if at <= now {
        return None;
    }
    let kind = match row.get("why")?.as_str()? {
        "passing" => Kind::Passing,
        "quota" => Kind::Quota,
        "limit" => Kind::Limit,
        "encoder" => Kind::Encoder,
        "room" => Kind::Room,
        "signin" => Kind::Signin,
        "person" => Kind::Person,
        _ => return None,
    };
    let message = row
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("Waiting for this recording.");
    Some((at, Failure::of(kind, message)))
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
        row.remove("retry_at");
    });
    let ranges = crate::script_layout::file_ranges(project, file);
    if let Some((source, cut)) = streamed::ready(app, project, file, &ranges).await {
        let bytes: u64 = cut
            .iter()
            .filter_map(|c| std::fs::metadata(&c.path).ok())
            .map(|m| m.len())
            .sum();
        file_row(app, id, file, |row| {
            row.insert("state".into(), json!("done"));
            row.insert(
                "name".into(),
                json!(source.file_name().unwrap_or_default().to_string_lossy()),
            );
            row.insert("bytes".into(), json!(bytes));
            row.insert("total".into(), json!(bytes));
        });
        return Ok((source, cut));
    }
    let (path, drive_name) = fetch(app, key, id, project, file).await?;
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
    let cut = excerpts(&path, &ranges).await?;
    share_for_excerpts(app, file, &path, drive_name.as_deref(), &cut);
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

/// Brings footage here, with the Drive name when a relay copy can be started.
pub(crate) async fn fetch(
    app: &Arc<App>,
    key: &str,
    id: &str,
    project: &Project,
    file: &str,
) -> Result<(PathBuf, Option<String>), String> {
    if let Some(path) = script_copy(app, project, file) {
        return Ok((path, None));
    }
    if let Some(url) = preview::post_url(file) {
        return crate::script::posts::download(app, &url, &drive_dir(app).join("posts"))
            .await
            .map(|path| (path, None));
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
        return Ok((dest, None));
    }
    if let Some(hex) = file.strip_prefix("sha256:") {
        if !source_id(hex) {
            return Err("Invalid shared file id".into());
        }
        let original = shared_key(project, file)
            .filter(|original| {
                original.starts_with(&format!("edit/originals/sha256/{hex}/"))
                    && crate::cloud::valid_key(original)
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
        .await
        .map(|path| (path, None));
    }
    if !source_id(file) {
        return Err(format!(
            "Footage from {file} can't be brought in on this version of Edit's server yet: give a Drive or YouTube link for it."
        ));
    }
    let cloud = crate::cloud_media::cloud_project(app, id);
    if cloud {
        if let Some(local) = crate::cloud_media::drive_copy::ready(app, file).await {
            return Ok((local, None));
        }
    }
    let name = crate::drive_import::name_of(app, file).await?;
    let path =
        crate::drive_import::download(app, &drive_dir(app).join(file), file, &name, key, None)
            .await?;
    Ok((path, cloud.then_some(name)))
}

/// Excerpts on another machine can be cut from the relay's untouched copy. When the whole
/// file is used, the normal video import publishes its master and retains the source instead.
pub(crate) fn share_for_excerpts(
    app: &Arc<App>,
    file: &str,
    path: &Path,
    name: Option<&str>,
    cut: &[Excerpt],
) {
    if let Some(name) = name.filter(|_| !cut.is_empty() && cut.iter().all(|one| one.path != path)) {
        crate::cloud_media::drive_copy::behind(app, file, path, name, 0.);
    }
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
    if let Ok(meta) = dest.symlink_metadata() {
        if meta.is_file() && meta.len() > 0 {
            return Ok(dest);
        }
        return Err("The shared original's cache path is not a complete file.".to_owned());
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
    if answer.status().as_u16() != 200 {
        return Err(format!(
            "The shared original didn't download (HTTP {})",
            answer.status().as_u16()
        ));
    }
    let expected = answer.content_length();
    let mut received = 0u64;
    let partial = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    let mut out = tokio::fs::File::from_std(partial.reopen().map_err(|e| e.to_string())?);
    let mut pieces = answer.bytes_stream();
    let mut beat = Instant::now();
    while let Some(piece) = tokio::time::timeout(Duration::from_secs(300), pieces.next())
        .await
        .map_err(|_| "The shared recording download stopped moving for five minutes.")?
    {
        let piece = piece
            .map_err(|error| format!("Download stopped: {}", crate::service::words(&error)))?;
        out.write_all(&piece)
            .await
            .map_err(|error| error.to_string())?;
        received = received.saturating_add(piece.len() as u64);
        if beat.elapsed() > Duration::from_secs(30) {
            app.jobs.beat(key);
            beat = Instant::now();
        }
    }
    out.flush().await.map_err(|error| error.to_string())?;
    drop(out);
    if received == 0 || expected.is_some_and(|bytes| received != bytes) {
        return Err("The shared recording download stopped early.".into());
    }
    if let Err(error) = partial.persist_noclobber(&dest) {
        if error.error.kind() != std::io::ErrorKind::AlreadyExists
            || !dest
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() == received)
        {
            return Err(error.to_string());
        }
    }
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
    // The picture is copied and the sound made AAC: an AVI can't seek AAC (a DVR's excerpt slipped out of sync) and
    // an MXF can't hold it (the cut failed).
    if [
        "vob", "mpg", "mpeg", "m2p", "ps", "dat", "webm", "ogv", "asf", "wmv", "avi", "mxf",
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
    if let Some(point) = crate::mp4_index::original::before(path, time).await {
        return Ok(point);
    }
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
    let most = Duration::from_secs(600)
        .saturating_add(Duration::from_secs((to - start).max(0.).ceil() as u64));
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
async fn words_for(
    app: &Arc<App>,
    path: &str,
    has_audio: bool,
    began: Instant,
) -> Option<Vec<Word>> {
    if let Some(found) = crate::hearing::transcript_of(app, path) {
        return Some(found.words);
    }
    if !has_audio {
        return None;
    }
    crate::hearing::transcribe(app, path, true, &[], false, true);
    let most = *WORDS_WAIT.lock();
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

/// Whether one of the script's ranges in `excerpt` is cut by the words said in it.
fn timed_by_words(project: &Project, file: &str, excerpt: &Excerpt) -> bool {
    project
        .script
        .iter()
        .flat_map(|script| &script.blocks)
        .any(|block| {
            let ScriptBlock::Footage {
                file: from,
                start,
                end,
                label,
                notes,
                words,
                ..
            } = block
            else {
                return false;
            };
            from == file
                && excerpt.from <= *start + 1e-6
                && *end <= excerpt.to + 1e-6
                && (words.is_some()
                    || preview::reuse_case_of(label).is_some()
                    || preview::cue_words(notes).is_some())
                && !(pending_case(project) && placed(project, block))
        })
}

/// Imports the excerpts, finds each range's media and exact cut, and lays out every block it can.
async fn place(
    app: &Arc<App>,
    key: &str,
    id: &str,
    done: &[(String, Vec<Excerpt>)],
    origins: &HashMap<PathBuf, String>,
    arrived: &Arc<crate::import::Arrived>,
    recut: bool,
) -> Result<(), String> {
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
    let mut shortage = None;
    let by_input = if !paths.is_empty() {
        set_state(app, id, "preparing");
        app.jobs.step(key, "preparing footage", Map::new());
        let imported = {
            let (app, id, key) = (Arc::clone(app), id.to_owned(), key.to_owned());
            let arrived = Arc::clone(arrived);
            tokio::task::spawn_blocking(move || {
                crate::import::script_media(
                    &app,
                    &id,
                    &paths,
                    &arrived,
                    &|current, total, stage| {
                        preparing(&app, &id, &key, current, total, stage);
                    },
                )
            })
            .await
            .map_err(|error| error.to_string())??
        };
        if let Some(error) = imported.errors.iter().find(|message| {
            crate::failure::surely_words(message) != Some(crate::failure::Kind::Room)
        }) {
            return Err(error.clone());
        }
        shortage = imported.errors.into_iter().next();
        if imported.by_input.is_empty() {
            if let Some(error) = shortage {
                return Err(error);
            }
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
                // Only completed excerpts get a binding. The next run's missing_files will pick up
                // the rest, and no clips are placed until the entire batch is ready.
                if shortage.is_some() {
                    continue;
                }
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
    if let Some(error) = shortage {
        return Err(error);
    }
    // The words that time each cut.
    set_state(app, id, "transcribing");
    app.jobs.step(key, "transcribing", Map::new());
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
    // One budget for the whole layout. A slow file must not add another
    // half hour of waiting to each remaining file.
    let began = Instant::now();
    // All of them heard side by side, not each once the one before it is.
    for media in wanted.iter().filter_map(|id| live.project.media(id)) {
        if media.has_audio {
            crate::hearing::transcribe(app, &media.path, true, &[], false, true);
        }
    }
    for media_id in &wanted {
        let Some(media) = live.project.media(media_id) else {
            continue;
        };
        match words_for(app, &media.path, media.has_audio, began).await {
            Some(words) => {
                // The waveform places a cut between two words: it's begun with the words, and can be the later one.
                while app.media.waveform_coming(&media.path) && began.elapsed() < *WORDS_WAIT.lock()
                {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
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
    app.jobs.step(key, "placing", Map::new());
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

/// A retimed range shifts the following cut, including marks drawn
/// across it. Overlays on the shortened shot must not run into the next.
fn ripple_range(project: &mut Project, clip: &edit_core::Clip, frames: i64, source_in: f64) {
    let delta = frames - clip.duration;
    let old_end = clip.end();
    let new_end = clip.start.saturating_add(frames);
    for other in &mut project.clips {
        let partner = other.id == clip.id || (clip.link.is_some() && other.link == clip.link);
        if partner {
            other.duration = frames;
            match &mut other.content {
                edit_core::ClipContent::Video { source_in: at, .. }
                | edit_core::ClipContent::Audio { source_in: at, .. } => *at = source_in,
                _ => {}
            }
        } else if other.start >= old_end || crate::script_layout::marks_cut(other, old_end) {
            other.start = other.start.saturating_add(delta);
        } else if delta < 0 && other.start >= clip.start && other.end() > new_end {
            if other.start >= new_end {
                other.start = other.start.saturating_add(delta);
            } else {
                other.duration = (new_end - other.start).max(1);
            }
        }
    }
}

/// Lays out again every placed range at its words (after a transcript came in): each footage clip's in and out
/// moved to its cut, what follows rippled. What changed.
pub async fn realign(app: &Arc<App>, id: &str) -> Result<Vec<Value>, String> {
    let live = app.store.get(id).ok_or("no such project")?;
    let heard = hear(app, &live.project, None).await;
    let (_, changed) = app
        .store
        .update(id, "agent", |project| Ok(recut(project, &heard, None)))?;
    Ok(changed)
}

/// What `recut` lines ranges up with, by media id: its words, and their waveform.
#[derive(Default)]
pub(crate) struct Heard {
    words: HashMap<String, Vec<Word>>,
    waveforms: HashMap<String, Vec<u8>>,
}

/// The words under the project's placed ranges, or under `only` these clips' (transcribed now if they weren't).
pub(crate) async fn hear(
    app: &Arc<App>,
    project: &Project,
    only: Option<&HashSet<String>>,
) -> Heard {
    let mut heard = Heard::default();
    let began = Instant::now();
    let mut checked = HashSet::new();
    for block in project.script.iter().flat_map(|script| &script.blocks) {
        let ScriptBlock::Footage {
            media: Some(media),
            words,
            clip: Some(clip),
            ..
        } = block
        else {
            continue;
        };
        if !only.map_or_else(|| words.is_some(), |clips| clips.contains(clip))
            || !checked.insert(media)
        {
            continue;
        }
        if let Some(item) = project.media(media) {
            let words = if only.is_some() {
                words_for(app, &item.path, item.has_audio, began).await
            } else {
                crate::hearing::transcript_of(app, &item.path).map(|found| found.words)
            };
            if let Some(words) = words {
                if let Ok(peaks) = std::fs::read(app.media.paths(&item.path).peaks) {
                    heard.waveforms.insert(media.clone(), peaks);
                }
                heard.words.insert(media.clone(), words);
            }
        }
    }
    heard
}

/// Moves each placed range (or `only` these clips') to its cut and ripples what follows. What changed.
pub(crate) fn recut(
    project: &mut Project,
    heard: &Heard,
    only: Option<&HashSet<String>>,
) -> Vec<Value> {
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
            words: cue,
            clip: Some(clip_id),
            cut: was,
            label,
            ..
        } = block
        else {
            continue;
        };
        if !only.map_or_else(
            || cue.is_some() && heard.words.contains_key(media),
            |clips| clips.contains(clip_id),
        ) || (only.is_some() && preview::reused_label(label))
        {
            continue;
        }
        let offset = media_start.unwrap_or(0.0);
        let words = heard.words.get(media).map_or(&[][..], Vec::as_slice);
        let spoken = if cue.is_none() && only.is_some() {
            spoken_cue(words, start - offset, end - offset)
        } else {
            None
        };
        let (cut_in, cut_out) = cue
            .as_ref()
            .or(spoken.as_ref())
            .map_or((None, None), |cue| {
                align_waveform(
                    words,
                    heard.waveforms.get(media).map_or(&[][..], Vec::as_slice),
                    cue,
                    start - offset,
                    end - offset,
                    pads_of(&blocks, index),
                )
            });
        let limit = project
            .media(media)
            .map_or(f64::INFINITY, |item| item.duration + offset);
        let now = [
            cut_in.map_or(*start, |at| at + offset).max(offset),
            cut_out.map_or(*end, |at| at + offset).min(limit),
        ];
        if now[1] <= now[0] {
            continue;
        }
        if let Some(ScriptBlock::Footage { cut, .. }) = project
            .script
            .as_mut()
            .and_then(|script| script.blocks.get_mut(index))
        {
            *cut = (cut_in.is_some() || cut_out.is_some()).then_some(now);
        }
        let Some(clip) = project.clip(clip_id).cloned() else {
            continue;
        };
        let edit_core::ClipContent::Video {
            source_in, speed, ..
        } = &clip.content
        else {
            continue;
        };
        if *speed <= 0.0 {
            continue;
        }
        let new_in = now[0] - offset;
        let new_out = now[1] - offset;
        #[allow(clippy::cast_precision_loss)]
        let old_out = *source_in + clip.duration as f64 / fps * *speed;
        if (new_in - source_in).abs() < 0.5 / fps && (new_out - old_out).abs() < 0.5 / fps {
            continue;
        }
        #[allow(clippy::cast_possible_truncation)]
        let frames = (((new_out - new_in) / speed * fps).round() as i64).max(1);
        let delta = frames - clip.duration;
        ripple_range(project, &clip, frames, new_in);
        changed.push(json!({"clip": clip_id, "from": was, "to": now, "frames": delta,
                "first_word_found":cut_in.is_some(), "last_word_found":cut_out.is_some(),
                "frames_longer":delta, "now":[new_in,new_out], "range":label, "seconds":[source_in,old_out]}));
    }
    changed
}

fn spoken_cue(words: &[Word], from: f64, to: f64) -> Option<[String; 2]> {
    let mut inside = words
        .iter()
        .filter(|word| word.start < to && word.end > from);
    let first = inside.next()?;
    let last = inside.next_back().unwrap_or(first);
    Some([first.text.clone(), last.text.clone()])
}

pub(crate) async fn widen_range(
    app: &Arc<App>,
    id: &str,
    project: &Project,
    file: &str,
    start: f64,
    end: f64,
) -> Result<Option<(String, Excerpt)>, String> {
    // Bun widened YouTube excerpts. Drive ranges still report any missing coverage.
    let Some(video) = file
        .strip_prefix("youtube:")
        .filter(|id| crate::cloud_media::youtube_id_ok(id))
    else {
        return Ok(None);
    };
    let ranges = [(start, end)];
    if app.cloud.enabled() {
        let (cut, ids) = crate::broll::ranges::import(app, id, video, &ranges).await?;
        return cut
            .into_iter()
            .zip(ids)
            .find_map(|(excerpt, media)| {
                (excerpt.from <= start + 0.05 && excerpt.to >= end - 0.05)
                    .then_some((media, excerpt))
            })
            .map(Some)
            .ok_or("The new excerpt does not cover the full range.".into());
    }
    let (source, _) = fetch(app, "", id, project, file).await?;
    let cut = excerpts(&source, &ranges).await?;
    let excerpt = cut
        .into_iter()
        .find(|excerpt| excerpt.from <= start + 0.05 && excerpt.to >= end - 0.05)
        .ok_or("The new excerpt does not cover the full range.")?;
    let path = excerpt.path.clone();
    let origin = origin_of(file).map(|origin| excerpt_origin(&origin, &excerpt, &source));
    let imported = {
        let (app, id) = (Arc::clone(app), id.to_owned());
        tokio::task::spawn_blocking(move || {
            crate::import::import_from(
                &app,
                &id,
                &[(path.to_string_lossy().into_owned(), origin)],
                false,
                "agent",
            )
        })
        .await
        .map_err(|error| error.to_string())??
    };
    let media = imported.added.first().cloned().ok_or_else(|| {
        format!(
            "The new excerpt couldn't be imported: {}",
            imported.errors.join(", ")
        )
    })?;
    crate::import::remember_added(app, id, &imported.added);
    Ok(Some((media, excerpt)))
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

/// Downloads the Doc's recording into the project, ready to be placed by its words.
async fn fetch_recording(app: &Arc<App>, id: &str, file: &str) -> Result<(), String> {
    let name = crate::drive_import::name_of(app, file).await?;
    let key = crate::jobs::key_of(KIND, id, "");
    let path =
        crate::drive_import::download(app, &drive_dir(app).join(file), file, &name, &key, None)
            .await?;
    let (app, id, origin) = (Arc::clone(app), id.to_owned(), format!("drive:{file}"));
    tokio::task::spawn_blocking(move || {
        let imported = crate::import::import_from(
            &app,
            &id,
            &[(path.to_string_lossy().into_owned(), Some(origin))],
            false,
            "script",
        )?;
        let audio = app.store.get(&id).is_some_and(|live| {
            imported.added.iter().any(|id| {
                live.project
                    .media(id)
                    .is_some_and(|media| media.kind == edit_core::MediaKind::Audio)
            })
        });
        if !audio {
            return Err(imported
                .errors
                .into_iter()
                .next()
                .unwrap_or_else(|| "The Doc's recording didn't import as audio.".to_owned()));
        }
        crate::import::remember_added(&app, &id, &imported.added);
        Ok(())
    })
    .await
    .map_err(|error| error.to_string())?
}

async fn place_recording(app: &Arc<App>, id: &str, project: &Project, from_doc: bool) {
    // Home awaits the media upload's response (success or failure) before attaching the Doc.
    let upload_failure = app.project_scripts.get(id).and_then(|job| {
        job.get("recording_upload_error")
            .and_then(Value::as_str)
            .map(|error| format!("The recording upload failed: {error}"))
    });
    let has_audio = project.media.iter().any(|media| {
        media.kind == edit_core::MediaKind::Audio
            && media.library.is_none()
            && !crate::voiceover::is_stand_in(media)
            && !project
                .clips
                .iter()
                .any(|clip| clip.media_id() == Some(media.id.as_str()))
    });
    let linked = if from_doc && !has_audio {
        project
            .script
            .iter()
            .flat_map(|script| &script.blocks)
            .find_map(|block| {
                let ScriptBlock::Narration { notes, .. } = block else {
                    return None;
                };
                notes.iter().find_map(|note| {
                    note.strip_prefix(preview::RECORDING_NOTE)
                        .and_then(preview::drive_file_id)
                })
            })
    } else {
        None
    };
    if !has_audio && linked.is_none() {
        if let Some(note) = upload_failure {
            after_line(app, id, "recording", "failed", Some(&note));
        }
        return;
    }
    after_line(app, id, "recording", "running", upload_failure.as_deref());
    let placement = async {
        if let Some(file) = linked {
            fetch_recording(app, id, &file)
                .await
                .map_err(|error| format!("The Doc's recording couldn't be fetched: {error}"))?;
        }
        crate::voiceover::place(app, id, None).await
    }
    .await;
    match placement {
        Ok(_) => after_line(app, id, "recording", "done", upload_failure.as_deref()),
        Err(error) => {
            let note = match upload_failure {
                Some(failure) => format!("{failure}. {error}"),
                None => error,
            };
            after_line(app, id, "recording", "failed", Some(&note));
        }
    }
}

/// The recording placed or the cut-ins voiced, then the case's research asked for. Each says how it went on its
/// own line; none fails the import.
async fn follow_on(
    app: &Arc<App>,
    id: &str,
    recut: bool,
    case: Option<&str>,
    tries: u64,
) -> Option<Settled> {
    set_state(app, id, "voicing");
    let live = app.store.get(id)?;
    let mut wait = None;
    if let narration @ ("recording" | "house") = narration_of(app, &live.project) {
        if narration == "recording" {
            place_recording(app, id, &live.project, case.is_none()).await;
        }
        after_line(app, id, "voiceover", "running", None);
        let result = match case {
            Some(request) => crate::voiceover::generate_case(app, id, request).await,
            None => crate::voiceover::generate(app, id, true).await,
        };
        let result = result.and_then(|done| {
            if let Some(error) = done.pointer("/result/errors/0").and_then(Value::as_str) {
                return Err(error.to_owned());
            }
            Ok(done)
        });
        match result {
            Ok(done) if done.get("narration_held") == Some(&Value::Bool(true)) => after_line(
                app,
                id,
                "voiceover",
                "waiting",
                Some("Narration is held for approval: no voice is paid for until it's approved."),
            ),
            Ok(_) => after_line(app, id, "voiceover", "done", None),
            Err(error) => {
                let error = diag::scrub(&error);
                let cloud_down = [
                    crate::outages::Destination::Relay,
                    crate::outages::Destination::R2,
                ]
                .iter()
                .any(|dest| app.relay.outages.down(*dest));
                if let Some((at, line, step, on)) =
                    voice_wait(&error, tries, now_ms(), cloud_down, case.is_some())
                {
                    after_line(app, id, "voiceover", "waiting", Some(&line));
                    change(app, id, |job| {
                        job.insert("state".into(), json!("waiting"));
                        job.insert("error".into(), json!(line));
                    });
                    let mut args = voice_args(case, tries.saturating_add(1));
                    args.insert("waiting_on".into(), json!(on));
                    wait = Some(Settled {
                        args,
                        retry_at: Some(at),
                        step: Some(step.into()),
                        ..Settled::default()
                    });
                } else {
                    diag::warn("script", &format!("{id}: the voice-over: {error}"));
                    after_line(app, id, "voiceover", "failed", Some(&error));
                }
            }
        }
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
    if !recut && case.is_none() && !researched && wants {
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
    wait
}

fn voice_args(case: Option<&str>, tries: u64) -> Map<String, Value> {
    Map::from_iter([
        ("voice_only".into(), json!(true)),
        ("voice_case".into(), json!(case)),
        ("voice_tries".into(), json!(tries)),
        ("recut".into(), json!(false)),
    ])
}

// Dec 18: the port ended an import after the first refused voice-over. Keep its layout
// and chosen takes and let the job table wake it for its next attempt.
fn voice_wait(
    error: &str,
    tries: u64,
    now: u64,
    cloud_down: bool,
    inserting: bool,
) -> Option<(u64, String, &'static str, &'static str)> {
    use crate::failure::{self, Kind};
    let words = error.to_ascii_lowercase();
    let daily = (words.contains("voice allowance") || words.contains("voice budget"))
        && words.contains("used up");
    let credit = failure::CREDIT.is_match(error);
    let kind = if words.starts_with("sign in to edit") {
        Some(Kind::Signin)
    } else {
        failure::surely_words(error)
    };
    if credit || daily {
        if inserting {
            return None;
        }
        let at = if daily && !credit {
            failure::next_try(
                Kind::Quota,
                0,
                now,
                Some(&Failure::new("Today's allowance")),
                false,
            )?
        } else {
            now + failure::scaled(failure::QUOTA_EVERY_MS)
        };
        let clock = crate::events::clock(at);
        let clock = clock.get(..5).unwrap_or(&clock);
        let line = if credit {
            format!("ElevenLabs is out of credit: an admin adds credit, and Edit voices the cut-ins left by itself (tried again at {clock}).")
        } else {
            format!("Today's voice-over allowance is used up: Edit voices the cut-ins left by itself at {clock}, when it resets.")
        };
        return Some((at, line, "waiting for voice credit", "voice"));
    }
    if !inserting
        && (kind == Some(Kind::Signin)
            || (kind == Some(Kind::Passing) && (cloud_down || tries >= 2)))
    {
        let kind = kind?;
        let at = failure::next_try(kind, tries, now, Some(&Failure::new(error)), false)?;
        let line = if kind == Kind::Signin {
            "The voice-over waits for someone to sign in to Edit: it carries on by itself once they do.".into()
        } else {
            failure::wait_line(kind, error, Some(at)).replace(
                "Waiting for the connection",
                "The voice-over waits for the connection",
            )
        };
        return Some((at, line, "waiting for the cloud", "passing"));
    }
    if tries >= 2
        || ["used up", "allowance", "budget", "quota"]
            .iter()
            .any(|word| words.contains(word))
    {
        return None;
    }
    let delay = failure::PASSING_WAITS.get(usize::try_from(tries).ok()?)?;
    let at = now + failure::scaled(*delay);
    Some((
        at,
        format!("The voice-over couldn't be made: {error}. Edit tries again by itself."),
        "waiting to retry voice-over",
        "voice",
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn voice_retries_quickly_then_waits_for_cloud_or_credit() {
        let now = 1234;
        assert_eq!(
            voice_wait("voice failed", 0, now, false, false).unwrap().0,
            now + crate::failure::scaled(60_000)
        );
        assert_eq!(
            voice_wait("voice failed", 1, now, false, false).unwrap().0,
            now + crate::failure::scaled(300_000)
        );
        assert!(voice_wait("voice failed", 2, now, false, false).is_none());
        assert_eq!(
            voice_wait(
                "Sign in to Edit (this relay answers signed-in people only). (401)",
                0,
                now,
                false,
                false
            )
            .unwrap()
            .2,
            "waiting for the cloud"
        );
        assert_eq!(
            voice_wait("out of credit", 0, now, false, false).unwrap().3,
            "voice"
        );
        assert_eq!(
            voice_wait("Today's voice allowance is used up", 0, now, false, false)
                .unwrap()
                .0,
            crate::failure::next_midnight_utc(now) + 60_000
        );
        assert_eq!(
            voice_wait("Server returned 503", 2, now, false, false)
                .unwrap()
                .3,
            "passing"
        );
    }

    #[test]
    fn shortening_moves_the_pair_and_flash_and_trims_the_overlay() {
        let mut project = Project::new("p".into(), "case".into(), edit_core::Settings::default());
        project.clips = [
            json!({"type":"video","media":"m","link":"l","id":"picture","track":"v1","start":10,"duration":60}),
            json!({"type":"audio","media":"m","link":"l","id":"sound","track":"a4","start":10,"duration":60}),
            json!({"type":"solid","id":"flash","track":"v2","start":67,"duration":6}),
            json!({"type":"solid","id":"overlay","track":"v3","start":35,"duration":30}),
            json!({"type":"solid","id":"after","track":"v1","start":70,"duration":50})
        ].into_iter().map(|v| crate::script_layout::clip(v).unwrap()).collect();
        let picture = project.clips[0].clone();
        ripple_range(&mut project, &picture, 40, 3.0);
        assert_eq!(project.clips[1].duration, 40);
        assert_eq!(project.clips[2].start, 47);
        assert_eq!(project.clips[3].end(), 50);
        assert_eq!(project.clips[4].start, 50);
    }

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
        assert_eq!(excerpt_extension("AVI"), "mp4");
        assert_eq!(excerpt_extension("mxf"), "mp4");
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

#[test]
fn a_sibling_retry_cannot_spend_another_attempt_or_bypass_quota() {
    use crate::failure::{kind_of, Kind};
    let quota = json!({"file":"a","state":"waiting","why":"quota","error":"credit","retry_at":100});
    let quick = json!({"file":"b","state":"waiting","why":"passing","tries":2,"retry_at":20});
    let person = json!({"file":"c","state":"failed","why":"person","retry_at":95});
    assert!(deferred(&quick, 20).is_none());
    assert_eq!(
        deferred(&quota, 20).map(|(at, f)| (at, kind_of(&f))),
        Some((100, Kind::Quota))
    );
    assert_eq!(
        deferred(&person, 20).map(|(at, f)| (at, kind_of(&f))),
        Some((95, Kind::Person))
    );
    assert!(deferred(&person, 95).is_none());
    assert!(deferred(&quota, 100).is_none());
}

/// A script waiting for one recording that never comes in.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
fn waiting_project(app: &App, id: &str) {
    let mut project = Project::new(id.into(), "case".into(), edit_core::Settings::default());
    project.script = Some(
        serde_json::from_value(json!({"blocks":[
            {"kind":"footage","file":"local-a","url":"","start":0,"end":1,"label":"first"}
        ]}))
        .unwrap(),
    );
    app.store.put(project, "test").unwrap();
}

#[tokio::test]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
async fn an_import_cut_off_by_edit_stopping_is_left_to_carry_on() {
    let home = tempfile::tempdir().unwrap();
    let app = App::open(&crate::Config::new(home.path())).unwrap();
    register(&app);
    waiting_project(&app, "p1");
    app.cloud_media.stopping.store(true, Ordering::Release);
    crate::project_script::start_with(&app, "p1", false, None);
    tokio::time::timeout(Duration::from_secs(5), async {
        while app.project_scripts.working("p1") {
            tokio::task::yield_now().await
        }
    })
    .await
    .unwrap();
    let left = app.jobs.get(&crate::jobs::key_of(KIND, "p1", "")).unwrap();
    assert_eq!(left.state, State::Running);
    assert_eq!(left.error, None);

    // One an earlier Edit saved as failed for that is taken up again; any other failure stays one.
    let failed = |id: &str, error: &str| {
        waiting_project(&app, id);
        let key = app.jobs.begin(
            KIND,
            id,
            Map::from_iter([("import".to_owned(), json!({"state":"failed","files":[]}))]),
            "",
            None,
        );
        app.jobs.settle(&key, State::Failed, Some(error), None);
        key
    };
    let stopped = failed(
        "p2",
        "a.mp4 couldn't be imported: Edit is stopping the import",
    );
    let broken = failed("p3", "a.mp4 couldn't be imported: it holds no picture");
    register(&app);
    let stopped = app.jobs.get(&stopped).unwrap();
    assert_eq!(stopped.state, State::Waiting);
    assert!(stopped.retry_at.is_some_and(|at| at <= now_ms()));
    assert_eq!(app.project_scripts.get("p2").unwrap()["state"], "waiting");
    assert_eq!(app.jobs.get(&broken).unwrap().state, State::Failed);
    assert_eq!(app.project_scripts.get("p3").unwrap()["state"], "failed");
}

#[tokio::test]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
async fn automatic_import_keeps_per_file_waits_and_attempts_across_restart() {
    let home = tempfile::tempdir().unwrap();
    let app = App::open(&crate::Config::new(home.path())).unwrap();
    register(&app);
    let id = "p1";
    let mut project = Project::new(id.into(), "case".into(), edit_core::Settings::default());
    project.script = Some(
        serde_json::from_value(json!({"blocks":[
            {"kind":"footage","file":"local-a","url":"","start":0,"end":1,"label":"first"},
            {"kind":"footage","file":"local-b","url":"","start":0,"end":1,"label":"second"}
        ]}))
        .unwrap(),
    );
    app.store.put(project, "test").unwrap();
    let first = now_ms() + 60_000;
    let later = first + 60_000;
    let prior = json!({"state":"waiting","files":[
        {"file":"local-a","state":"waiting","why":"quota","error":"credit","tries":1,"retry_at":later},
        {"file":"local-b","state":"failed","why":"person","error":"not shared","tries":3,"retry_at":first}
    ]});
    crate::project_script::start_with(&app, id, false, Some(&prior));
    tokio::time::timeout(Duration::from_secs(5), async {
        while app.project_scripts.working(id) {
            tokio::task::yield_now().await
        }
    })
    .await
    .unwrap();
    let saved = app.jobs.get(&crate::jobs::key_of(KIND, id, "")).unwrap();
    assert_eq!(saved.retry_at, Some(first));
    assert_eq!(saved.args["file_tries"], json!({"local-a":1,"local-b":3}));
    assert_eq!(saved.args["import"]["files"], prior["files"]);
    assert_eq!(
        app.project_scripts.get(id).unwrap()["files"],
        prior["files"]
    );
}
