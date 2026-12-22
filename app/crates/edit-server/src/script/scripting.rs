//! Claude's work on a script (script/scripting.ts), each run as a job of the script's: writing it (`build`) and changing
//! it on the producer's request (`revise`). Each reads the script again before saving, so what the producer edited
//! meanwhile stays, and says in the chat what it did or why it couldn't.
//!
//! A build, in order: the note's limit checked; another channel's style the note asks to start from brought into this
//! channel's own ("start from Female Felons' script style"), and one of the channel's styles the note names picked
//! (`style`, kept on the script); the voices named; the case researched (kept research is used again, and a case folder
//! with its incident report isn't searched); the Docs and the team's other projects the note points at read; the date
//! burned into the footage read; a compilation's reused cases' moments picked (reuse.rs); the plan written (build.rs:
//! from the channel's Script lane, or the house's guides for a script of no channel); the timeline replaced, saved as
//! Claude's version. Only the plan itself can fail a build.
//! Then, unless it was asked without (`review: false`), a second turn reads the script with fresh eyes, as the team
//! reviews it, and writes its fixes straight in; its failure keeps the script as built. It ends by saying what still
//! keeps the script from being ready to edit (ready.rs); a read that fails is tried once more, and what Edit can still
//! put right itself (a case nobody transcribed, one left out of the cut) is done once and looked at again (`settle`).
//!
//! A revision is one turn (revise.rs) with the chat's tools (turn_tools.rs): its edits saved once, a lesson it carried
//! kept in the channel's Script lane, starting over left for the producer to confirm, and the review notes it pulled
//! settled on the review (fixing.rs), or let go when it fails.
//!
//! After a build or revision, re-hear selected footage from rough transcripts
//! in one pass. The script remains available if the hearing fails.
//! The build log times evidence gathering and footage refinement alongside the model stages (asking.rs).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use serde_json::{json, Map, Value};

use super::jobs::{Job, Outcome};
use super::{
    archive, asking, audit, build, chat, edits, fixing, media, missing, naming, ready, research,
    reuse, reviews, revise, stamp, store, styles, tidy, turn_tools, versions,
};
use crate::mcp::scoped::Server;
use crate::{channels, diag, lanes, App};

const CHANGED: &str =
    "The script changed while Claude was editing it, so nothing was applied. Ask again.";

/// What a message to a script asks, as its route (or an import's first build) took it.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Message {
    pub text: String,
    /// A build's format, for a script of no channel.
    pub kind: Option<String>,
    /// Whether a build is read once more with fresh eyes.
    pub review: bool,
    /// What the producer has in front of them, for a revision.
    pub focus: Value,
    /// The files attached to it, by their upload ids (links.rs).
    pub files: Vec<String>,
}

impl Message {
    pub fn new(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            kind: None,
            review: true,
            focus: Value::Null,
            files: Vec::new(),
        }
    }
}

/// The script's footage here: its original, else its preview.
pub fn footage_path(dir: &Path, script: &Value) -> PathBuf {
    let original = PathBuf::from(store::text(script, "originalPath"));
    if original.is_file() {
        original
    } else {
        store::proxy_path(dir)
    }
}

/// The footage's 20 ms peaks, kept beside the script once read; none when there's no footage here to read.
pub async fn peaks_of(dir: &Path, script: &Value, job: &Job) -> Result<Vec<f32>, String> {
    // Kept from before footage was added (or another was put in its place), they're read again.
    let duration = script
        .get("durationMs")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let covers = |kept: &Vec<f32>| {
        #[allow(clippy::cast_precision_loss)]
        let length = kept.len() as f64 * tidy::PEAK_MS;
        duration <= 0.0 || (length - duration).abs() < 5_000.0
    };
    if let Some(kept) = tidy::read_peaks(dir).filter(covers) {
        return Ok(kept);
    }
    let footage = footage_path(dir, script);
    if !footage.is_file() {
        return Ok(Vec::new());
    }
    let read = media::peaks(footage.to_string_lossy().into_owned(), Some(job.flag())).await;
    job.check()?;
    let read = read.unwrap_or_default();
    if !read.is_empty() {
        let _ = tidy::keep_peaks(dir, &read);
    }
    Ok(read)
}

/// Each recording's date stamp, read off its footage here or the cloud's preview; none when neither is to hand.
async fn stamps_of(app: &App, data: &Path, dir: &Path, script: &Value) -> Vec<Value> {
    let footage = footage_path(dir, script);
    if footage.is_file() {
        return stamp::stamps_of(script, &footage).await;
    }
    match super::cloud::preview_url(app, data, store::text(script, "id")).await {
        Some(url) => stamp::stamps_of(script, Path::new(&url)).await,
        None => Vec::new(),
    }
}

/// A failure said in the chat too, unless the job was stopped.
pub(super) fn failed(job: &Job, dir: &Path, error: String, cost: Option<f64>) -> String {
    if !job.is_stopped() {
        job.say(dir, &error, cost, true);
    }
    error
}

/// A build's message as the chat shows it, else the message itself.
pub fn said_of(request: &str, build: bool) -> String {
    match (build, request.trim()) {
        (true, "") => "Build the script.".to_owned(),
        (true, note) => format!("Build the script. {note}"),
        (false, request) => request.to_owned(),
    }
}

/// `work`, ended early when the job is stopped.
pub(super) async fn or_stopped<T>(
    job: &Job,
    work: impl std::future::Future<Output = T>,
) -> Result<T, String> {
    tokio::select! {
        done = work => { job.check()?; Ok(done) }
        () = job.until_stopped() => Err(super::jobs::STOPPED.to_owned()),
    }
}

fn read(dir: &Path) -> Result<Value, String> {
    store::read(dir).map_err(|error| error.message)
}

/// Saves the script after Claude's work on it, as a version of Claude's.
fn save(
    app: &App,
    job: &Job,
    dir: &Path,
    expected: &Value,
    change: impl FnOnce(&mut Value),
) -> Result<(Value, Value), String> {
    let gate = app.script.save_lock(dir);
    let _held = gate.lock();
    job.check()?;
    let before = read(dir)?;
    if before.get("revision") != expected.get("revision")
        || before.get("channel") != expected.get("channel")
        || store::clips(&before) != store::clips(expected)
        || store::words(&before) != store::words(expected)
        || before.get("corrections") != expected.get("corrections")
        || store::parts(&before) != store::parts(expected)
    {
        return Err(CHANGED.into());
    }
    let after = app
        .script
        .update(dir, change, false)
        .map_err(|error| error.message)?;
    versions::keep(dir, versions::Author::Claude, &before, &after);
    Ok((before, after))
}

// ------------------------------------------------------------------------------------------------- the build

/// A build note that names one of the channel's script styles ("…in the Dr Insanity style") writes the script in it from
/// now on.
fn style_named(app: &App, dir: &Path, script: Value, note: &str) -> Result<Value, String> {
    let channel = store::text(&script, "channel");
    if channel.is_empty() || note.trim().is_empty() {
        return Ok(script);
    }
    let Some(named) = styles::named_in(&lanes::lessons_of(app, channel, "script"), note) else {
        return Ok(script);
    };
    if named.name == store::text(&script, "style") {
        return Ok(script);
    }
    diag::info(
        "script",
        &format!(
            "{} style asked for in the note: {} is written in it",
            named.title,
            store::text(&script, "title")
        ),
    );
    app.script
        .update(
            dir,
            |now| {
                store::object(now).insert("style".to_owned(), json!(named.name));
            },
            true,
        )
        .map_err(|error| error.message)
}

/// What bringing another channel's style did, for the build's report (`report`) and the writer (`writer`).
#[derive(Default)]
struct Brought {
    report: String,
    writer: String,
}

/// The lessons of a style not brought, each with why.
fn why_held(held: &[String], unread: &[String]) -> String {
    let own: Vec<&str> = held
        .iter()
        .filter(|name| !unread.contains(name))
        .map(String::as_str)
        .collect();
    let mut parts = Vec::new();
    if !own.is_empty() {
        parts.push(format!(
            "{}, held back for this channel's own",
            own.join(", ")
        ));
    }
    if !unread.is_empty() {
        parts.push(format!(
            "{}, which couldn't be read just now",
            unread.join(", ")
        ));
    }
    parts.join("; and ")
}

/// A build note that asks to start from another channel's style brings that channel's Script lane into this one's own
/// first, as the chat's other_channels would with bring "all", so the script is written from it.
async fn bring_asked(
    app: &Arc<App>,
    script: &Value,
    note: &str,
    job: &Job,
) -> Result<Brought, String> {
    let channel = store::text(script, "channel");
    if channel.is_empty() || note.trim().is_empty() {
        return Ok(Brought::default());
    }
    let Some(from) = lanes::style_asked_from(app, channel, note) else {
        return Ok(Brought::default());
    };
    let title = channels::title_of(&from).to_owned();
    let theirs = if title.to_lowercase().ends_with('s') {
        format!("{title}'")
    } else {
        format!("{title}'s")
    };
    let script_title = store::text(script, "title");
    job.stage(&format!("Bringing in {theirs} script style"));
    let args = json!({ "channel": channels::key_of(&from), "bring": "all" });
    let outcome = lanes::other_channels(app, channel, "script", &args).await;
    job.check()?;
    Ok(match outcome {
        Ok(done) => {
            diag::info(
                "script",
                &format!(
                    "{script_title}: {theirs} script style asked for in the note: {}",
                    done.said.lines().next().unwrap_or_default()
                ),
            );
            let held = why_held(&done.held, &done.unread);
            let writer = if done.held.is_empty() {
                format!("(Edit's note: {theirs} script style was brought into this channel's own before this build, so this channel's style you're given is the one asked for. Write from it, and don't say it's missing.)")
            } else if done.brought.is_empty() && done.here.is_empty() {
                format!("(Edit's note: {theirs} script style was asked for, but none of it came into this channel's own: {held}. Write from the style you're given, and say in your report that {theirs} style wasn't brought.)")
            } else {
                format!("(Edit's note: {theirs} script style was brought into this channel's own before this build, all but {held}. Write from the style you're given.)")
            };
            Brought {
                report: format!("From {title}: {}", done.said),
                writer,
            }
        }
        Err(error) => {
            diag::warn(
                "script",
                &format!("{script_title}: {theirs} script style wasn't brought in: {error}"),
            );
            Brought {
                report: format!("{theirs} script style wasn't brought in: {error}"),
                writer: String::new(),
            }
        }
    })
}

/// Names for the voices, when the script has none: the script with them, or as it was.
async fn named_voices(app: &App, dir: &Path, script: Value, job: &Job) -> Result<Value, String> {
    let has = script
        .get("speakers")
        .and_then(Value::as_object)
        .is_some_and(|names| !names.is_empty());
    if has {
        return Ok(script);
    }
    job.stage("Naming the speakers");
    match or_stopped(job, naming::name_voices(app, &script)).await? {
        Ok((speakers, suspects)) => {
            let gate = app.script.save_lock(dir);
            let _held = gate.lock();
            job.check()?;
            let current = read(dir)?;
            if current.get("revision") != script.get("revision")
                || current.get("channel") != script.get("channel")
                || store::words(&script) != store::words(&current)
                || current.get("speakers") != script.get("speakers")
            {
                return Err(CHANGED.into());
            }
            app.script
                .update(
                    dir,
                    |now| {
                        let fields = store::object(now);
                        fields.insert("speakers".into(), Value::Object(speakers));
                        if let Some(suspects) = suspects {
                            fields.insert("suspects".into(), json!(suspects));
                        }
                    },
                    true,
                )
                .map_err(|error| error.message)
        }
        Err(error) => {
            diag::warn(
                "script",
                &format!(
                    "{}: the speakers weren't named: {error}",
                    store::text(&script, "title")
                ),
            );
            Ok(script)
        }
    }
}

/// What the writer is given beside the footage: the case's research, what the note points at, and the footage's date.
async fn evidence_of(
    app: &Arc<App>,
    data: &Path,
    dir: &Path,
    script: &Value,
    note: &str,
    job: &Job,
) -> Result<Value, String> {
    let (id, title) = (store::text(script, "id"), store::text(script, "title"));
    or_stopped(job, super::casefiles::read(app, dir, script, &job.flag())).await?;
    let found = match research::kept_for_build(dir) {
        Some(found) => research::with_documents(dir, found),
        None => {
            job.stage("Researching the case");
            or_stopped(job, research::again(app, data, id))
                .await?
                .unwrap_or_else(
                    |problem| json!({ "articles": [], "queries": [], "problem": problem }),
                )
        }
    };
    let found = or_stopped(job, research::with_note_docs(app, note, found, title)).await?;
    let mut found = or_stopped(
        job,
        research::with_note_projects(app, note, found, id, title),
    )
    .await?;
    job.stage("Reading the footage's date");
    let stamps = or_stopped(job, stamps_of(app, data, dir, script)).await?;
    if !stamps.is_empty() {
        store::object(&mut found).insert("stamps".to_owned(), json!(stamps));
    }
    Ok(found)
}

async fn prepare_brief(
    app: &Arc<App>,
    job: &Job,
    data: &Path,
    dir: &Path,
    asked: &Message,
) -> Result<(build::Brief, String), String> {
    let note = asked.text.as_str();
    build::check_note(note, true).map_err(|error| failed(job, dir, error, None))?;
    lanes::refresh(app).await;
    let brought = bring_asked(app, &read(dir)?, note, job).await?;
    let mut script = style_named(app, dir, read(dir)?, note)?;
    let kind = asked.kind.as_deref().unwrap_or_default();
    if !kind.is_empty()
        && kind != store::text(&script, "kind")
        && !super::can::is_channel_script(&script)
    {
        script = app
            .script
            .update(
                dir,
                |now| {
                    store::object(now).insert("kind".to_owned(), json!(kind));
                },
                true,
            )
            .map_err(|error| error.message)?;
    }
    crate::clean::prepare::script(app, dir, &script, job.flag());
    let script = named_voices(app, dir, script, job).await?;
    let reading = Instant::now();
    let found = evidence_of(app, data, dir, &script, note, job).await;
    diag::info(
        "script",
        &format!(
            "{}: reading case evidence took {:.3} s",
            job.id,
            reading.elapsed().as_secs_f64()
        ),
    );
    let found = found?;
    let script = reuse::picked(app, job, dir, script).await?;
    let peaks = peaks_of(dir, &script, job).await?;
    let names = or_stopped(job, super::names::of(app, dir, &script, Some(&found))).await?;
    let told = if brought.writer.is_empty() {
        note.to_owned()
    } else {
        format!("{}\n\n{}", note.trim(), brought.writer)
    };
    Ok((
        build::Brief {
            // Footage not in the case is said with the note, so the writer never writes around it unsaid.
            note: archive::with_gone(missing::with_missing(&told, &script), dir),
            script,
            research: Some(found),
            names,
            peaks,
            review: asked.review,
        },
        brought.report,
    ))
}

/// Claude plans the whole script and the timeline is replaced with it. The script is read again afterwards, so an edit
/// made during the build to anything but the timeline stays.
async fn build_once(
    app: &Arc<App>,
    job: &Job,
    data: &Path,
    dir: &Path,
    asked: &Message,
) -> Outcome {
    use super::trial::{Mode, Trial};
    let trial = Trial::of(app, &job.id);
    let live;
    let (brief, brought_report) = match &trial {
        Some(trial) if trial.mode == Mode::Outline => trial.load("brief.json")?,
        _ => {
            let prepared = prepare_brief(app, job, data, dir, asked).await?;
            if let Some(trial) = &trial {
                let choice = app.agent.choice();
                if asking::lower_effort(&choice.effort).is_none() {
                    return Err("The baseline effort has no lower setting.".into());
                }
                trial.keep("effort.json", &choice.effort)?;
                trial.keep("revision-model.json", &choice.revision)?;
                trial.keep("brief.json", &prepared)?;
            }
            prepared
        }
    };
    let expected = if trial
        .as_ref()
        .is_some_and(|trial| trial.mode == Mode::Outline)
    {
        live = read(dir)?;
        &live
    } else {
        &brief.script
    };
    let built = build::build(app, job, &brief, dir)
        .await
        .map_err(|error| failed(job, dir, error, None))?;
    job.check()?;
    let now = read(dir)?;
    let duration = now.get("durationMs").and_then(Value::as_f64).unwrap_or(0.0);
    let clips = edits::check_clips(built.clips, duration)
        .map_err(|error| failed(job, dir, error.message, Some(built.cost)))?;
    job.stage("Saving");
    let mut muted = 0;
    let (_, saved) = save(app, job, dir, expected, |script| {
        if trial
            .as_ref()
            .is_some_and(|trial| trial.mode == Mode::Outline)
        {
            super::trial::restore_evidence(script, &brief.script);
        }
        let fields = store::object(script);
        fields.insert("clips".to_owned(), json!(clips));
        fields.insert("proposals".to_owned(), json!([]));
        fields.remove("runFailed");
        if fields.get("builtAt").is_none_or(Value::is_null) {
            fields.insert("builtAt".to_owned(), json!(crate::files::now_ms()));
        }
        muted = audit::with_mute_notes(script);
        ready::set(script, built.blockers, asked.review);
    })
    .map_err(|error| failed(job, dir, error, Some(built.cost)))?;
    let mut report = Vec::new();
    if !brought_report.is_empty() {
        report.push(brought_report);
    }
    report.push(built.report.trim().to_owned());
    report.push(research::line(
        brief.research.as_ref().unwrap_or(&Value::Null),
    ));
    if muted > 0 {
        report.push(format!(
            "Mute notes for the editor on {muted} footage clip{} (sex and rape-type words).",
            if muted == 1 { "" } else { "s" }
        ));
    }
    super::recovery::checkpoint(
        job,
        &saved,
        Some(super::recovery::Task::Finish {
            report: report.join("\n\n"),
            cost: built.cost,
            review: asked.review,
        }),
    );
    // Preserve the accepted plan's positions only for the transcript it named.
    let recut =
        (store::words(&brief.script) == store::words(&saved)).then_some(super::exact::Build {
            plan: built.plan,
            revision: saved.get("revision").cloned().unwrap_or_default(),
            peaks: brief.peaks,
        });
    let refining = Instant::now();
    let refined = super::exact::refine_with(app, dir, recut, Some(job)).await;
    diag::info(
        "script",
        &format!(
            "{}: refining footage timings took {:.3} s",
            job.id,
            refining.elapsed().as_secs_f64()
        ),
    );
    match refined {
        Ok(Some(said)) => report.push(said),
        Ok(None) => {}
        Err(error) => {
            job.check()?;
            report.push(format!(
                "The chosen footage still has rough timings: {error}"
            ));
        }
    }
    let report = report.join("\n\n");
    job.say(dir, &report, Some(built.cost), false);
    Ok((report, built.cost))
}

/// What the fresh read is asked: a channel's script is read against what the channel was taught, nothing of the house's.
fn fresh_eyes_request(courtroom: bool, taught: bool) -> String {
    if taught {
        return "Read this script once more with fresh eyes, as the team reviews it before recording, against everything this channel has been taught, and fix what falls short of it. Change only what needs it; keep what already works, and say in a few lines what you changed and why.".to_owned();
    }
    let blocks = if courtroom {
        "Every footage block: as the courtroom shape paces it (tight early, relaxed later), no cut-in after less than about a minute of footage, no crumbs."
    } else {
        "Every footage block: none past about three minutes (break it where the conversation turns, with a cut-in that adds what the footage can't), no cut-in after less than about a minute of footage, no crumbs, no procedure or sound-only stretch holding the picture back."
    };
    let opening = if courtroom {
        "The intro clips: the moments the title promises?"
    } else {
        "The very first clip: the title's moment, with picture?"
    };
    format!("Read this script once more with fresh eyes, as the team reviews it before recording, and fix what they would flag. {opening} {blocks} Every cut-in: does it turn what the viewer just saw rather than describe it again, carry what the footage can't show (the people's life, the motive, what changed), introduce anyone it speaks of? The format's shape and guides hold throughout. Change only what needs it; keep what already works, and say in a few lines what you changed and why.")
}

/// A build, then (unless asked not to) the fresh read. `said`: what the chat shows of the request, when it isn't there
/// already.
pub(crate) async fn build(
    app: &Arc<App>,
    job: &Job,
    id: &str,
    dir: &Path,
    asked: &Message,
    said: Option<&str>,
) -> Outcome {
    if let Some(trial) = super::trial::Trial::of(app, id) {
        match trial.mode {
            super::trial::Mode::Fresh => {
                job.stage("Reading the baseline draft with fresh eyes");
                return revise::replay_fresh(app, job, &trial).await;
            }
            super::trial::Mode::Baseline => trial.keep("build-chat.json", &chat::read(dir))?,
            super::trial::Mode::Outline => {}
        }
    }
    let data = super::data_of(app);
    if let Some(said) = said {
        chat::asked(dir, said, false, &[]);
    }
    super::recovery::checkpoint(
        job,
        &read(dir)?,
        Some(super::recovery::Task::Build {
            asked: asked.clone(),
            say: false,
        }),
    );
    remember(dir, asked);
    let result = build_once(app, job, &data, dir, asked).await;
    let _ = std::fs::remove_file(dir.join(RESUME));
    let (report, cost) = result?;
    if !asked.review {
        return Ok((report, cost));
    }
    super::recovery::checkpoint(
        job,
        &read(dir)?,
        Some(super::recovery::Task::Fresh {
            report: report.clone(),
            cost,
        }),
    );
    fresh(app, job, id, dir, report, cost, false).await
}

/// The final read and what it leaves to put right; however it ends, the script's check ends with it.
pub(super) async fn fresh(
    app: &Arc<App>,
    job: &Job,
    id: &str,
    dir: &Path,
    report: String,
    cost: f64,
    resumed: bool,
) -> Outcome {
    let done = final_read(app, job, id, dir, report, cost, resumed).await;
    ready::close(app, dir);
    done
}

async fn final_read(
    app: &Arc<App>,
    job: &Job,
    id: &str,
    dir: &Path,
    report: String,
    cost: f64,
    resumed: bool,
) -> Outcome {
    job.check()?;
    job.stage("Reading it with fresh eyes");
    let built = read(dir)?;
    let taught = !store::text(&built, "channel").is_empty();
    if resumed && store::written(&built) {
        chat::asked(dir, chat::FRESH_EYES, true, &[]);
    }
    let trial = super::trial::Trial::of(app, id);
    let mut fresh = Revision {
        request: fresh_eyes_request(store::text(&built, "kind") == "courtroom", taught),
        focus: Value::Null,
        said: (!resumed).then(|| chat::FRESH_EYES.to_owned()),
        own: true,
    };
    let mut read_through = revise(app, job, id, dir, &fresh).await;
    if let (Err(error), None) = (&read_through, &trial) {
        job.check()?;
        diag::warn(
            "script",
            &format!(
                "{}: the fresh read didn't finish, so it's read once more: {error}",
                store::text(&built, "title")
            ),
        );
        job.stage("Reading it with fresh eyes again");
        fresh.said = None;
        read_through = revise(app, job, id, dir, &fresh).await;
    }
    match read_through {
        Ok((again, more)) => {
            let report = format!("{report}\n\nFresh eyes: {again}");
            if let Some(trial) = trial {
                trial.output(&read(dir)?)?;
                return Ok((report, cost + more));
            }
            settle(app, job, id, dir, report, cost + more, None).await
        }
        Err(error) => {
            job.check()?;
            if trial.is_some() {
                return Err(error);
            }
            diag::warn(
                "script",
                &format!(
                    "{}: the fresh read didn't finish: {error}",
                    store::text(&built, "title")
                ),
            );
            settle(app, job, id, dir, report, cost, Some(error)).await
        }
    }
}

/// Ends a build's check: what the final read left that Edit can put right itself is done once, then the script is
/// ready, or needs someone, with why said in the chat. `unread`: why the final read didn't finish.
async fn settle(
    app: &Arc<App>,
    job: &Job,
    id: &str,
    dir: &Path,
    mut report: String,
    mut cost: f64,
    unread: Option<String>,
) -> Outcome {
    let built = read(dir)?;
    // Nothing written is nothing to check: its row says that already.
    if !store::written(&built) {
        return Ok((report, cost));
    }
    let title = store::text(&built, "title").to_owned();
    let of = |script: &Value, kind: &str| {
        ready::standing(script)
            .iter()
            .any(|one| store::text(one, "type") == kind)
    };
    super::recovery::checkpoint(job, &read(dir)?, None);
    if of(&read(dir)?, "missing_transcript") {
        // It says so in its own stages; one that hears nothing leaves the case to someone.
        if let Err(error) = super::work::complete_now(app, job.clone(), id, dir).await {
            job.check()?;
            diag::warn(
                "script",
                &format!("{title}: transcribing what was missed: {error}"),
            );
        }
        super::recovery::checkpoint(job, &read(dir)?, None);
    }
    let left: Vec<String> = ready::gaps(&read(dir)?)
        .iter()
        .filter(|gap| ready::fillable(gap))
        .map(|gap| format!("- {}", store::text(gap, "reason")))
        .collect();
    if !left.is_empty() {
        job.stage("Writing in what was left out");
        let more = Revision {
            request: format!("The final check found this still missing from the script:\n{}\nPut it in now, from the footage and transcript above: each case's own footage with its narration, as long as the script's other cases and written as they are, where THE BRIEF's order puts it. Leave everything else as it is, and say in a line what you added.", left.join("\n")),
            focus: Value::Null,
            said: None,
            own: true,
        };
        match revise(app, job, id, dir, &more).await {
            Ok((added, more)) => {
                report = format!("{report}\n\nFinal check: {added}");
                cost += more;
            }
            Err(error) => {
                job.check()?;
                diag::warn(
                    "script",
                    &format!("{title}: writing in what was left out: {error}"),
                );
            }
        }
    }
    let script = app
        .script
        .update(
            dir,
            |script| {
                let mut blockers = ready::left(script);
                if let Some(why) = &unread {
                    blockers.push(ready::unread(&format!(
                        "The final read didn't finish: {why}"
                    )));
                }
                ready::set(script, blockers, false);
            },
            true,
        )
        .map_err(|error| error.message)?;
    let open: Vec<String> = ready::standing(&script)
        .iter()
        .map(|one| store::text(one, "reason").to_owned())
        .collect();
    if !open.is_empty() {
        let said = format!("Not ready to edit yet: {}", open.join(" "));
        job.say(dir, &said, None, false);
        report = format!("{report}\n\n{said}");
    }
    Ok((report, cost))
}

// ------------------------------------------------------------------------------------------------- a revision

/// One revision asked.
pub(crate) struct Revision {
    pub request: String,
    pub focus: Value,
    /// What the chat shows of it, when it isn't there already.
    pub said: Option<String>,
    /// A pass of Edit's own (the fresh read): it works from what it has, with no tools, and writes rewrites of saved
    /// narration straight in rather than proposing them.
    pub own: bool,
}

/// Claude revises a built script on the producer's request.
pub(crate) async fn revise(
    app: &Arc<App>,
    job: &Job,
    id: &str,
    dir: &Path,
    asked: &Revision,
) -> Outcome {
    let data = super::data_of(app);
    let script = read(dir)?;
    if !store::written(&script) {
        return Err("Build the script first; then ask for changes.".to_owned());
    }
    let earlier = match asked
        .own
        .then(|| super::trial::Trial::of(app, id))
        .flatten()
    {
        Some(trial) if trial.mode == super::trial::Mode::Outline => {
            let mut turns: Vec<Value> = trial.load("build-chat.json")?;
            if let Some(report) = chat::read(dir).pop() {
                turns.push(report);
            }
            chat::recent_from(&turns)
        }
        _ => chat::recent(dir),
    };
    if let Some(said) = &asked.said {
        chat::asked(dir, said, false, &[]);
    }
    let script = reuse::picked(app, job, dir, script).await?;
    if asked.own {
        return turn(app, job, dir, &script, asked, &earlier, None).await;
    }
    let token = crate::ideas::types::hex_token(16);
    let session = Arc::new(turn_tools::Session::new(app, &data, &script));
    app.mcp.scoped.open(
        Server::ScriptTurn,
        &token,
        Arc::new(turn_tools::Tools(Arc::clone(&session))),
    );
    let tools = Some((token.as_str(), session.as_ref()));
    let done = turn(app, job, dir, &script, asked, &earlier, tools).await;
    app.mcp.scoped.close(Server::ScriptTurn, &token);
    // The notes it pulled are settled on the review as it saves; a turn that failed or starts over lets them go.
    let held: Vec<String> = session
        .unsettled()
        .iter()
        .map(|note| store::text(note, "id").to_owned())
        .collect();
    if !held.is_empty() {
        if let Err(error) = reviews::release(app, &held).await {
            diag::warn(
                "script",
                &format!(
                    "{id}: letting go of {} review notes after the turn: {error}",
                    held.len()
                ),
            );
        }
    }
    done
}

async fn turn(
    app: &Arc<App>,
    job: &Job,
    dir: &Path,
    script: &Value,
    asked: &Revision,
    earlier: &str,
    tools: Option<(&str, &turn_tools::Session)>,
) -> Outcome {
    let data = super::data_of(app);
    let peaks = peaks_of(dir, script, job).await?;
    let trial = asked
        .own
        .then(|| super::trial::Trial::of(app, &job.id))
        .flatten();
    let found = match &trial {
        Some(trial) if trial.mode == super::trial::Mode::Outline => {
            trial.load("fresh-research.json")?
        }
        trial => {
            let found = research::shown(dir);
            if let Some(trial) = trial {
                trial.keep("fresh-research.json", &found)?;
            }
            found
        }
    };
    let found = (!found.is_null()).then_some(found);
    let names = match &trial {
        Some(trial) if trial.mode == super::trial::Mode::Outline => {
            trial.load("fresh-names.json")?
        }
        _ => {
            let names = or_stopped(job, super::names::of(app, dir, script, found.as_ref())).await?;
            if let Some(trial) = &trial {
                trial.keep("fresh-names.json", &names)?;
            }
            names
        }
    };
    let request = archive::with_gone(missing::with_missing(&asked.request, script), dir);
    let ask = revise::Ask {
        request: &request,
        focus: &asked.focus,
        chat: earlier,
        research: found.as_ref(),
        names: &names,
        peaks: &peaks,
        direct: asked.own,
        tools,
    };
    let done = revise::revise(app, job, script, &ask)
        .await
        .map_err(|error| failed(job, dir, error, None))?;
    job.check()?;
    let noted = if trial.is_some() {
        if done.start_over {
            return Err(
                "Fresh eyes asked to start over instead of reviewing the draft.".to_owned(),
            );
        }
        String::new()
    } else {
        revise::keep_lesson(app, script, done.lesson.as_ref()).await
    };
    job.check()?;
    let cost = done.cost;
    // Starting over waits for the producer to confirm it in the chat.
    if done.start_over {
        let answer = format!("{}{noted}", done.answer);
        chat::ask_reset(dir, &answer, Some(cost)).map_err(|error| error.to_string())?;
        return Ok((answer, cost));
    }
    // Edits made by hand while Claude worked would be lost: ask again instead.
    let now = read(dir)?;
    if now.get("revision") != script.get("revision") {
        return Err(failed(job, dir, CHANGED.to_owned(), Some(cost)));
    }
    let pending = done.proposals.len();
    // A pass of Edit's own that doesn't say what's left hasn't checked it.
    let blockers = match done.blockers {
        None if asked.own => Some(vec![ready::unread(
            "The final read didn't say whether anything is missing.",
        )]),
        said => said,
    };
    let clips =
        revision_clips(&now, done.clips).map_err(|said| failed(job, dir, said, Some(cost)))?;
    let (before, after) = save(app, job, dir, script, |script| {
        apply_revision(script, clips, done.corrections, done.proposals, blockers);
    })
    .map_err(|error| failed(job, dir, error, Some(cost)))?;
    let pulled = tools
        .map(|(_, session)| session.settle())
        .unwrap_or_default();
    let open = if pulled.is_empty() {
        0
    } else {
        fixing::settle(app, &data, &before, &after, &pulled, &done.feedback).await
    };
    let open = match open {
        0 => String::new(),
        1 => "\n\nOne note is still open on the review, with why under it.".to_owned(),
        many => format!("\n\n{many} notes are still open on the review, with why under each."),
    };
    let answer = format!("{}{noted}{open}", done.answer);
    if store::truthy(after.get("rough")) || store::truthy(after.get("captions")) {
        super::exact::after_revision(app, store::text(&after, "id"), dir);
    }
    job.say(dir, &answer, Some(cost), false);
    // Pending wording proposals with the command that accepts them, in the job's report only, which the CLI prints.
    let pending = match pending {
        0 => String::new(),
        many => format!(
            "\n\n{many} wording change{} pending as proposal{} (not applied yet): run `edit script proposals {} accept` (or accept them in Edit).",
            if many == 1 { " is" } else { "s are" },
            if many == 1 { "" } else { "s" },
            crate::routes::short_id(store::text(script, "id"))
        ),
    };
    Ok((format!("{answer}{pending}"), cost))
}

pub(super) fn revision_clips(script: &Value, clips: Vec<Value>) -> Result<Vec<Value>, String> {
    let duration = script
        .get("durationMs")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    edits::check_clips(clips, duration).map_err(|error| {
        format!(
            "Claude's edits left the timeline unusable ({}), so nothing was applied. Ask again.",
            error.message
        )
    })
}

pub(super) fn apply_revision(
    script: &mut Value,
    clips: Vec<Value>,
    corrections: Map<String, Value>,
    proposals: Vec<Value>,
    blockers: Option<Vec<Value>>,
) {
    let fields = store::object(script);
    fields.insert("clips".to_owned(), json!(clips));
    fields.insert("corrections".to_owned(), Value::Object(corrections));
    fields.insert("proposals".to_owned(), json!(proposals));
    audit::with_mute_notes(script);
    // A script from before there were checks is left as it was.
    if let Some(blockers) = blockers.filter(|_| script.get("check").is_some()) {
        let pending = script.pointer("/check/pending") == Some(&json!(true));
        ready::set(script, blockers, pending);
    }
}

// Local only. A stopped or finished build clears this marker. Only a job
// whose process disappeared while running can resume, and never over a
// timeline someone has edited in the meantime.
const RESUME: &str = ".resume-build.json";

fn remember(dir: &Path, asked: &Message) {
    if let Ok(script) = read(dir) {
        let saved =
            json!({"request":asked,"clips":script.get("clips"),"at":crate::files::now_ms()});
        let _ = crate::files::write_atomic(&dir.join(RESUME), saved.to_string().as_bytes());
    }
}

pub(super) fn resume(app: &Arc<App>, data: &Path, id: &str) -> bool {
    let Ok(dir) = store::script_dir(data, id) else {
        return false;
    };
    let path = dir.join(RESUME);
    if !path.is_file() {
        return false;
    }
    let load = |file: &Path| {
        std::fs::read(file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    };
    let Some(saved) = load(&path) else {
        return false;
    };
    let Some(status) = load(&dir.join("build.json")) else {
        return false;
    };
    let at = saved.get("at").and_then(Value::as_u64).unwrap_or_default();
    if status.get("resume").is_some()
        || status.get("running") != Some(&Value::Bool(true))
        || status
            .get("startedAt")
            .and_then(Value::as_u64)
            .is_none_or(|started| started > at)
        || crate::files::now_ms().saturating_sub(at) > 6 * 3600 * 1000
    {
        let _ = std::fs::remove_file(path);
        return false;
    }
    let Ok(script) = read(&dir) else {
        return false;
    };
    if script.get("clips") != saved.get("clips")
        || store::text(&script, "status") != "ready"
        || store::truthy(script.get("stoppedAt"))
    {
        return false;
    }
    let Some(asked) = saved
        .get("request")
        .cloned()
        .and_then(|v| serde_json::from_value::<Message>(v).ok())
    else {
        return false;
    };
    let work = super::jobs::Work {
        kind: "build",
        what: "continuing the interrupted build".into(),
    };
    let (doing, which) = (Arc::clone(app), id.to_owned());
    let started = app.script.jobs.start(
        data,
        id,
        store::text(&script, "title"),
        work,
        move |job| async move {
            job.stage("Continuing the interrupted build");
            remember(&dir, &asked);
            let script = read(&dir)?;
            super::can::require_script(&script, &doing.store.signed.snapshot())?;
            if doing.relay.cloud_enabled()
                && !super::locks::may_push(&doing, &which, &super::cloud::lock_holder(&doing)).await
            {
                return Err("The script is open elsewhere. Finish the build there.".into());
            }
            job.check()?;
            if read(&dir)?.get("clips") != saved.get("clips") {
                return Err(CHANGED.into());
            }
            let done = build(&doing, &job, &which, &dir, &asked, None).await;
            ready::close(&doing, &dir);
            done
        },
    );
    started.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_style_not_brought_whole_says_why() {
        let held = ["lesson pacing".to_owned(), "lesson hooks".to_owned()];
        assert_eq!(
            why_held(&held, &held[1..]),
            "lesson pacing, held back for this channel's own; and lesson hooks, which couldn't be read just now"
        );
    }

    #[test]
    fn the_fresh_read_of_a_channels_script_asks_only_for_what_it_was_taught() {
        let taught = fresh_eyes_request(false, true);
        assert!(taught.contains("against everything this channel has been taught"));
        assert!(!taught.contains("three minutes"));
        assert!(fresh_eyes_request(true, false).contains("courtroom shape"));
    }
}
