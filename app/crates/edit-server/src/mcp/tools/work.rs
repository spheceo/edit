//! Work that runs on after the tool answers (edit_tools.ts): `export` starts one into Edit's exports folder (never over
//! a file Edit didn't make), and `wait` waits once for what's running on a project (its export, its effects' renders,
//! its scan for or removal of burned-in text, its slowed clips smoothing) for as long as it says it has left, at most 240 s (below
//! the model's prompt-cache TTL), instead of the agent reading the project again and again. A project
//! chat can finish its turn and resume when a long job ends (agent/wake.rs).
//!
//! A pasted link coming in and a B-roll import (`link`, `import`: coming.rs) are waited on too, a link a minute at a
//! time so the person hears how far it is between waits.
//!
//! The footage watcher is reported while it holds this project’s watch lock.

use std::time::{Duration, Instant};

use serde_json::Value;

use super::common::{fixed, live};
use crate::jobs::{chunk_progress, key_of, State};
use crate::mcp::path_guard::{self, normalize, Want};
use crate::mcp::registry::{text, Answer, ToolCall};
use crate::App;

/// The kinds of work `wait` knows (`for`): what this server runs.
const WORK: [&str; 7] = [
    "watch", "smooth", "export", "clean", "render", "link", "import",
];
/// How many of a clean's notes for one footage `wait` says.
const NOTES_MOST: usize = 40;
/// The longest one wait (below the prompt cache's five minutes).
const MOST_S: u64 = 240;

pub async fn export(call: ToolCall) -> Answer {
    let options = crate::exports::options_of(call.arg("options"))
        .map_err(|error| format!("export options: {error}"))?;
    let found = live(&call.app, &call.project)?;
    let home = call.app.store.home().to_path_buf();
    let fallback = crate::export_folder::default_export_path(&home, &found.project);
    let folder = fallback
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| home.join("exports"));
    let path = match call
        .string("path")
        .map(str::trim)
        .filter(|given| !given.is_empty())
    {
        None => fallback,
        Some(given) if given.contains('/') => crate::files::expand_home(given),
        Some(given) => folder.join(given),
    };
    let resolved = normalize(&path);
    if call.caller.in_app {
        // Edit's own agents write in the exports folders themselves, never through a link, and over nothing but this
        // project's own exports: asked of the file it becomes (a name without its format's extension gets it).
        let file = edit_engine::export::with_extension(&resolved, options.format);
        let file = file.to_string_lossy();
        path_guard::allowed(&call.app, &call.project, &file, Want::Write).await?;
    }
    let inside =
        |dir: &std::path::Path| resolved.starts_with(normalize(dir)) && resolved != normalize(dir);
    if !inside(&folder) && !inside(&home.join("exports")) {
        return Err(format!(
            "exports go in {}: give a file name there (or no path for the default)",
            folder.display()
        )
        .into());
    }
    if resolved.exists()
        && !call
            .app
            .exports
            .exported(&home, &resolved.to_string_lossy())
    {
        return Err(format!(
            "{} exists and isn't one of this project's exports: give another name",
            resolved.display()
        )
        .into());
    }
    let drive = call.flag("drive");
    let extra = crate::exports::Extra {
        rev: Some(found.rev),
        drive,
        by_agent: call.caller.in_app,
        check: call.caller.in_app && call.flag("check") == Some(true) && drive != Some(true),
        ..crate::exports::Extra::default()
    };
    let asked =
        crate::exports::start_ready(&call.app, &call.project, options, resolved, extra, None)
            .await?;
    let mut said = match &asked.waits {
        None => format!("export started → {}", asked.path.display()),
        Some(waits) => format!(
            "export queued → {} ({waits}): it starts by itself after that, with the edit as it is then",
            asked.path.display()
        ),
    };
    match drive {
        Some(true) => said.push_str(". It's uploaded to the team's Drive when it's done (a subtitled video to Subtitles); the link is then the project's drive.url (get_edit_context)."),
        Some(false) => said.push_str(". It isn't uploaded to Drive (drive: false)."),
        None => {}
    }
    Ok(text(said))
}

/// The project's export under way, in words.
fn exporting(app: &App, project: &str) -> Option<String> {
    if app.exports.running_for(project).is_none() {
        let now = app.exports.now(project);
        let waits = now.filter(|now| now.state == "queued")?.waiting?;
        return Some(format!("the export into its file ({waits})"));
    }
    let share = app
        .exports
        .now(project)
        .filter(|now| now.state == "running")
        .map(|now| now.progress);
    Some(match share {
        #[allow(clippy::cast_possible_truncation)]
        Some(share) if share > 0.0 => format!(
            "the export into its file ({}%)",
            (share * 100.0).round() as i64
        ),
        _ => "the export into its file".to_owned(),
    })
}

/// The project's scan for or removal of burned-in text under way (its `clean` job), in words (edit_tools.ts `cleaningLine`).
fn cleaning(app: &App, project: &str) -> Option<(String, Option<u64>)> {
    let (row, action) = [("", "removing"), ("detect", "detecting")]
        .into_iter()
        .find_map(|(part, action)| {
            app.jobs
                .get(&key_of("clean", project, part))
                .filter(|row| row.live())
                .map(|row| (row, action))
        })?;
    let now = chunk_progress(&row, crate::files::now_ms());
    let share = row
        .args
        .get("percent")
        .and_then(Value::as_f64)
        .map(|percent| percent / 100.0)
        .or_else(|| now.as_ref().map(|now| now.fraction));
    let eta = now.as_ref().and_then(|now| now.eta_s);
    #[allow(clippy::cast_possible_truncation)]
    let said = format!(
        "{action} burned-in text{}{}{}",
        row.step
            .as_deref()
            .filter(|step| !step.is_empty())
            .map_or_else(String::new, |step| format!(" ({step})")),
        share.map_or_else(String::new, |share| format!(
            " {}%",
            (share * 100.0).round() as i64
        )),
        eta.map_or_else(String::new, |eta| format!(
            ", {} left",
            crate::waits::about(eta * 1000)
        ))
    );
    Some((said, eta))
}

/// Why the project's last removal of burned-in text failed, when nothing has gone well since.
pub(super) fn clean_failed(app: &App, project: &str) -> Option<String> {
    let row = app.jobs.get(&key_of("clean", project, ""))?;
    if !matches!(row.state, State::Failed | State::GivenUp) {
        return None;
    }
    let why = row.error.as_deref().or(row.given_up.as_deref());
    Some(format!(
        "the clean before this one FAILED: {}. The guides it was given weren't saved, so give the ones still needed again",
        why.unwrap_or("it stopped").trim_end_matches('.')
    ))
}

/// How the project's removal of burned-in text ended: it can take an hour, long after the call that asked for it, and
/// "done" alone read as if it had worked when it had failed (#225).
fn cleaned(app: &App, project: &str) -> Option<String> {
    let row = app.jobs.get(&key_of("clean", project, ""))?;
    if row.live() {
        return None;
    }
    let mut said = Vec::new();
    if matches!(row.state, State::Failed | State::GivenUp) {
        let why = row.error.as_deref().or(row.given_up.as_deref());
        said.push(format!(
            "The clean FAILED and didn't finish: {}. The guides it was given weren't saved. Put that right and call clean_footage again, or tell the person what's left on screen.",
            why.unwrap_or("it stopped").trim_end_matches('.')
        ));
    }
    let items: Vec<crate::clean::Item> = row
        .args
        .get("items")
        .and_then(|items| serde_json::from_value(items.clone()).ok())
        .unwrap_or_default();
    if items.is_empty() && said.is_empty() {
        said.push("The clean ended with nothing to remove: the timeline is as it was.".to_owned());
    }
    for item in items {
        let changed = match item.clips_updated {
            0 => "no clip changed".to_owned(),
            1 => format!(
                "1 clip now plays its cleaned copy ({})",
                item.cleaned_media_id
            ),
            many => format!(
                "{many} clips now play its cleaned copy ({})",
                item.cleaned_media_id
            ),
        };
        said.push(format!(
            "{} ({}): {changed}.",
            item.name, item.original_media_id
        ));
        let notes = item.notes.unwrap_or_default();
        let more = notes.len().saturating_sub(NOTES_MOST);
        said.extend(
            notes
                .into_iter()
                .take(NOTES_MOST)
                .map(|note| format!("- {note}")),
        );
        if more > 0 {
            said.push(format!("- and {more} more notes"));
        }
    }
    Some(said.join("\n"))
}

/// The project's effects being rendered, in words.
fn rendering(app: &App, project: &str) -> Option<String> {
    let names: Vec<String> = crate::effects::render::under_way(app)
        .into_iter()
        .filter(|one| one.get("project").and_then(Value::as_str) == Some(project))
        .map(|one| {
            let name = one
                .get("effect")
                .and_then(Value::as_str)
                .unwrap_or("an effect")
                .to_owned();
            let drawn = one.get("drawn").and_then(Value::as_u64).unwrap_or(0);
            let left = one.get("eta_s").and_then(Value::as_u64);
            let left = left.map_or_else(String::new, |s| {
                format!(", {} left", crate::waits::about(s.saturating_mul(1000)))
            });
            match one.get("frames").and_then(Value::as_u64) {
                Some(frames) if frames > 0 => format!("{name} ({drawn}/{frames} frames{left})"),
                _ => name,
            }
        })
        .collect();
    (!names.is_empty()).then(|| format!("rendering {}", names.join(", ")))
}

/// Jobs run in parallel, except smoothing, whose estimate already
/// includes the other projects in its queue.
fn remaining_ms(app: &App, project: &str, kinds: &[&str]) -> Option<u64> {
    let mut remaining = crate::coming::remaining_ms(app, project, kinds);
    if kinds.contains(&"watch") {
        remaining = remaining.max(app.pace.windows(project).map(|(_, _, left)| left));
    }
    if kinds.contains(&"smooth") && super::footage::smoothing_count(app, project) > 0 {
        remaining = remaining.max(app.pace.queue(Instant::now()));
    }
    if kinds.contains(&"render") {
        let left = app
            .effects
            .renders
            .all()
            .iter()
            .filter(|one| one.project == project && one.at_work())
            .filter_map(|one| one.pace().left_s)
            .max();
        remaining = remaining.max(left.map(|s| s.saturating_mul(1000)));
    }
    if kinds.contains(&"export") {
        let left = app
            .exports
            .now(project)
            .filter(|now| matches!(now.state, "running" | "queued"))
            .and_then(|now| now.eta_s);
        remaining = remaining.max(left.map(|s| s.saturating_mul(1000)));
    }
    if kinds.contains(&"clean") {
        let left = cleaning(app, project).and_then(|(_, eta)| eta);
        remaining = remaining.max(left.map(|s| s.saturating_mul(1000)));
    }
    remaining
}

/// How `kinds` came out, for a turn that starts as they end.
pub(crate) fn ended_lines(app: &App, project: &str, kinds: &[&str]) -> String {
    let mut said = Vec::new();
    if kinds.contains(&"clean") {
        said.extend(cleaned(app, project).map(|ended| format!("The last clean:\n{ended}")));
    }
    if kinds.contains(&"render") {
        said.extend(crate::effects::render::untold_failures(app, project));
    }
    said.iter().map(|line| format!("\n{line}")).collect()
}

pub(crate) fn running_line(app: &App, project: &str, kinds: &[&str]) -> Option<String> {
    let mut said = Vec::new();
    if kinds.contains(&"watch") && crate::watch::watching(app, project) {
        said.push(app.pace.windows(project).map_or_else(
            || "the watcher".to_owned(),
            |(done, total, _)| format!("the watcher ({done} of {total} windows)"),
        ));
    }
    if kinds.contains(&"smooth") {
        let smoothing = super::footage::smoothing_count(app, project);
        if smoothing > 0 {
            said.push(format!(
                "smoothing {smoothing} slowed clip{}",
                if smoothing == 1 { "" } else { "s" }
            ));
        }
    }
    if kinds.contains(&"export") {
        said.extend(exporting(app, project));
    }
    let renders = kinds
        .contains(&"render")
        .then(|| rendering(app, project))
        .flatten();
    let has_renders = renders.is_some();
    said.extend(renders);
    if kinds.contains(&"clean") {
        said.extend(cleaning(app, project).map(|(line, _)| line));
    }
    let coming: Vec<crate::coming::Kind> = kinds
        .iter()
        .filter_map(|kind| crate::coming::Kind::of(kind))
        .collect();
    said.extend(crate::coming::lines(app, project, &coming));
    if said.is_empty() {
        return None;
    }
    let mut line = said.join("; ");
    if !has_renders {
        if let Some(left) = remaining_ms(app, project, kinds) {
            if !line.contains(" left") {
                line.push_str(": done in ");
                line.push_str(&crate::waits::about(left));
            }
        }
    }
    Some(line)
}

/// Keep project reads and plan/review responses aligned with what wait
/// actually observes, including the shorter polling interval for links.
pub(super) fn report_background(app: &App, project: &str, report: &mut Value) {
    let Some(line) = running_line(app, project, &WORK) else {
        return;
    };
    let next = if crate::coming::linking(app, project) {
        crate::coming::LINK_WAIT
    } else {
        "Go on with other work. When you need it done, use wait once."
    };
    if let Some(fields) = report.as_object_mut() {
        fields.insert(
            "background".into(),
            Value::String(format!("{line}. {next}")),
        );
    }
}

pub async fn wait(call: ToolCall) -> Answer {
    live(&call.app, &call.project)?;
    let named: Vec<String> = call
        .args
        .get("for")
        .and_then(Value::as_array)
        .map(|kinds| {
            kinds
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let kinds: Vec<&str> = if named.is_empty() {
        WORK.to_vec()
    } else {
        WORK.iter()
            .copied()
            .filter(|kind| named.iter().any(|one| one == kind))
            .collect()
    };
    let (app, project) = (&call.app, call.project.as_str());
    let own_chat = call.caller.in_app && call.scope.as_deref() == Some(project);
    let running = || running_line(app, project, &kinds);
    let Some(before) = running() else {
        if own_chat {
            crate::agent::wake::forget(app, project, &kinds);
        }
        // Asked for by name: it may have ended between calls.
        let ended = named
            .iter()
            .any(|kind| kind == "clean")
            .then(|| cleaned(app, project))
            .flatten();
        return Ok(text(match ended {
            Some(ended) => format!("nothing of that is running. The last clean:\n{ended}"),
            None => "nothing of that is running: go on".to_owned(),
        }));
    };
    if call.int("at_most") == Some(0) {
        return Ok(text(format!("still running: {before}")));
    }
    let cleaning_before = kinds.contains(&"clean")
        && app
            .jobs
            .get(&key_of("clean", project, ""))
            .is_some_and(|row| row.live());
    let estimate = remaining_ms(app, project, &kinds).map(|ms| ms.div_ceil(1000));
    // While a pasted link downloads the person gets an update every minute,
    // even if the same call is also waiting on a long render.
    let linking = kinds.contains(&"link") && crate::coming::linking(app, project);
    let can_resume = own_chat && !linking;
    let resume = |seconds: Option<u64>, line: &str| {
        if can_resume
            && seconds.is_some_and(|s| s >= crate::agent::wake::LONG.as_secs())
            && crate::agent::wake::set(app, project, &kinds, line)
        {
            Some(text(format!(
                "still running: {line}. Don't wait for it. Do what can be done without it, then end your turn and tell the person in a line what's still running. Edit starts you again by itself once it's over, and you finish the task then."
            )))
        } else {
            None
        }
    };
    if let Some(answer) = resume(estimate, &before) {
        return Ok(answer);
    }
    let asked = call.int("at_most").filter(|most| *most >= 0).map_or_else(
        || estimate.map_or(MOST_S, |eta| eta + 5),
        |most| u64::try_from(most).unwrap_or(MOST_S),
    );
    // A link coming in is waited on a minute at most, so the person hears how far it is in between.
    let asked = if linking {
        let given = call.int("at_most").filter(|most| *most >= 0);
        given
            .map_or(crate::coming::LINK_WAIT_S, |most| {
                u64::try_from(most).unwrap_or(MOST_S)
            })
            .min(crate::coming::LINK_WAIT_S)
    } else {
        asked
    };
    let most = Duration::from_secs(asked.clamp(1, MOST_S));
    let started = Instant::now();
    let mut last = Some(before.clone());
    let resumed = crate::agent::while_waiting(app, project, async {
        while started.elapsed() < most {
            tokio::time::sleep(Duration::from_millis(250)).await;
            last = running();
            let line = last.as_deref()?;
            // Some jobs only have an estimate after the first few frames.
            if can_resume && estimate.is_none() {
                let left = remaining_ms(app, project, &kinds).map(|ms| ms.div_ceil(1000));
                if let Some(answer) = resume(left, line) {
                    return Some(answer);
                }
            }
        }
        None
    })
    .await;
    if let Some(answer) = resumed {
        return Ok(answer);
    }
    let waited = format!("{} s", started.elapsed().as_secs_f64().round());
    match last {
        None => {
            if own_chat {
                crate::agent::wake::forget(app, project, &kinds);
            }
            let ended = cleaning_before.then(|| cleaned(app, project)).flatten();
            let ended = ended.map_or_else(String::new, |ended| format!("\n{ended}"));
            Ok(text(format!(
                "done (waited {waited}; it was {before}){ended}"
            )))
        }
        Some(still) if kinds.contains(&"link") && crate::coming::linking(app, project) => {
            Ok(text(format!(
                "still running after {waited}: {still}. {}",
                crate::coming::LINK_WAIT
            )))
        }
        Some(still) => Ok(text(format!(
            "still running after {waited}: {still}. {}",
            what_next(remaining_ms(app, project, &kinds))
        ))),
    }
}

/// Work with longer left than this isn't watched: the agent held its turn for hours beside one render (#233).
const NOT_WATCHED_MS: u64 = 20 * 60_000;

/// What the agent does while work with `left` (ms) to go runs on.
fn what_next(left: Option<u64>) -> String {
    match left.filter(|left| *left > NOT_WATCHED_MS) {
        Some(left) => format!(
            "It has {} left: don't watch it. Edit carries on with it by itself, after your turn and after a restart, starts a render that stopped again, and a share waits for its graphics. Do what doesn't need it, then end your turn saying what's still being made.",
            crate::waits::about(left)
        ),
        None => "Go on with other work, or wait once more for that long.".to_owned(),
    }
}

/// Seconds as the agent reads them.
pub fn seconds(value: f64) -> String {
    format!("{} s", fixed(value, 2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn agent_wait_tracks_clean_detection_until_settled() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let key = app
            .jobs
            .begin("clean", "p", Default::default(), "detect", Some("file 1"));
        let (line, _) = cleaning(&app, "p").unwrap();
        assert!(line.contains("detecting burned-in text"));
        assert!(line.contains("file 1"));
        app.jobs.settle(&key, crate::jobs::State::Done, None, None);
        assert!(cleaning(&app, "p").is_none());
    }

    #[test]
    fn hours_of_work_arent_watched() {
        assert!(what_next(None).contains("wait once more"));
        assert!(what_next(Some(NOT_WATCHED_MS)).contains("wait once more"));
        let said = what_next(Some(5 * 3_600_000));
        assert!(
            said.contains("about 300 min left") && said.contains("end your turn"),
            "{said}"
        );
    }

    #[test]
    fn wait_says_how_a_clean_ended() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        assert!(cleaned(&app, "p").is_none());
        let begin = || {
            app.jobs
                .begin("clean", "p", Default::default(), "", Some("cleaning"))
        };
        let key = begin();
        assert!(cleaned(&app, "p").is_none() && clean_failed(&app, "p").is_none());
        let why =
            "Couldn't verify guide 26 at 10.00–12.00s. The timeline is unchanged for this source.";
        app.jobs.settle(&key, State::Failed, Some(why), None);
        let said = cleaned(&app, "p").unwrap();
        assert!(
            said.contains("FAILED") && said.contains("guide 26") && !said.contains(".."),
            "{said}"
        );
        assert!(clean_failed(&app, "p").unwrap().contains("guide 26"));

        begin();
        let item = serde_json::json!({
            "originalMediaId": "m1", "cleanedMediaId": "m2", "name": "cam.mp4", "clipsUpdated": 3,
            "detections": [], "stats": {}, "chunksTotal": 1, "chunksReused": 0, "chunksCleaned": 1,
            "chunksCopied": 0, "notes": ["NOT REMOVED: the subtitle guide at 8.00–10.00 s"],
        });
        let args = serde_json::json!({ "items": [item] });
        app.jobs.settle_with(
            &key,
            State::Done,
            crate::jobs::Settled {
                args: args.as_object().cloned().unwrap(),
                ..Default::default()
            },
        );
        let said = cleaned(&app, "p").unwrap();
        assert!(
            said.contains("3 clips now play its cleaned copy (m2)"),
            "{said}"
        );
        assert!(said.contains("- NOT REMOVED"), "{said}");
        assert!(clean_failed(&app, "p").is_none());
    }
}
