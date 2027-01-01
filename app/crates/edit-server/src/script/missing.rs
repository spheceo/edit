//! Footage still on its way holds a script's build (script/missing.ts `holding`, `buildIfWaiting`; Sphe, Nov 18: "an
//! import never stops or asks a question because of one file, and missing footage is never silently written
//! around"). An import carries on past a recording that fails and lists it on the script (`missing`, imports.rs);
//! writing waits only while one of them is still on its way: a passing failure, a busy encoder or a full disk in its
//! quick tries (failure.rs `PASSING_WAITS`: 1, 5 and 15 minutes). One that won't come by itself (a file only a person
//! can put right, a refusal the same every time, a long wait like Drive's day) or still not here after them holds
//! nothing: the build starts, and writes from what came.
//!
//! A written script still lists what didn't come (#326: it was dropped from the list as soon as the script was written,
//! so a case went missing with nothing saying so or trying again). It's tried as before, `MOST_LATE` times, unless only
//! a person can put it right; then it's `asked`, and waits for Retry or its link in a message. When it comes it's joined
//! after the footage, where no clip moves, and the agent writes it in (`write_in`), unless the script has gone on to an
//! edit or a review: then the chat says it's there. Downloads run beside the script and only joining takes its job, so
//! nobody waits for a slow one. The missing job belongs only to the computer that imported it and survives restarts.

use crate::fields::{Fields as _, WriteFields as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Map, Value};

use super::store;
use crate::failure::{self, Failure, Kind};
use crate::files::now_ms;
use crate::jobs::{Resume, Resumers, Settled, State};
use crate::{diag, App};

/// The job table's kind for a script's missing footage (Bun's `missing:<id>`).
pub const KIND: &str = "missing";
/// A busy script is looked at again this long after.
const BUSY_MS: u64 = 60_000;
/// How often a recording a written script lacks is tried by itself: some five hours.
const MOST_LATE: u64 = 12;

pub fn key_of(id: &str) -> String {
    crate::jobs::key_of(KIND, id, "")
}

fn listed(script: &Value) -> Vec<Value> {
    script.items("missing").to_vec()
}

fn kind_of(one: &Value) -> Kind {
    failure::kind_of(&Failure::new(one.text("error")))
}

fn tries(one: &Value) -> u64 {
    one.unsigned("tries").unwrap_or(0)
}

fn next_at(one: &Value) -> u64 {
    one.unsigned("nextAt").unwrap_or(0)
}

/// When a recording that failed on `error`, tried `tries` times, is tried next.
fn next_try(error: &str, tries: u64, now: u64) -> u64 {
    let failure = Failure::new(error);
    failure::next_try(
        failure::kind_of(&failure),
        tries,
        now,
        Some(&failure),
        false,
    )
    .unwrap_or(now + failure::scaled(failure::PERSON_EVERY_MS))
}

/// The missing recordings writing still waits for: those on their way (a dropped line, a busy encoder or disk) in
/// their quick tries. Not one only a person can put right, a refusal the same every time, or one a long wait away; and
/// nothing holds a script that's written already.
pub fn holding(script: &Value) -> Vec<Value> {
    if store::written(script) {
        return Vec::new();
    }
    let quick = failure::PASSING_WAITS.len() as u64;
    listed(script)
        .into_iter()
        .filter(|one| {
            matches!(kind_of(one), Kind::Passing | Kind::Encoder | Kind::Room) && tries(one) < quick
        })
        .collect()
}

/// The hold as the Build button says it.
pub fn line(holding: &[Value]) -> String {
    let titles: Vec<&str> = holding
        .iter()
        .map(|one| match one.text("title") {
            "" => "a recording",
            title => title,
        })
        .collect();
    let (list, verb) = match titles.as_slice() {
        [one] => ((*one).to_owned(), "is"),
        [rest @ .., last] => (format!("{} and {last}", rest.join(", ")), "are"),
        [] => ("the footage".to_owned(), "is"),
    };
    format!("Writing waits: {list} {verb} still on its way. It starts by itself in a few minutes, with or without it.")
}

const LEFT_OUT: &str = "Left out at the producer's word: ";
const DAMAGED: &str = "Damaged at its source: ";

/// The note a script written without a recording was left with, before it stayed on the list (until nightly-165).
fn too_late_note(title: &str) -> String {
    format!("{title} didn't come in before the script was written: add it from the footage list.")
}

/// A recording joined into the script, whoever brought it: nothing says it's missing, or gone without, any more.
pub(super) fn arrived(script: &mut Value, part: &Value) {
    let key = super::links::key_of(part.text("url"));
    let mut titles = vec![part.text("title").to_owned()];
    let fields = store::object(script);
    if let Some(list) = fields.get_mut("missing").and_then(Value::as_array_mut) {
        list.retain(|one| {
            let its = key.is_some() && super::links::key_of(one.text("url")) == key;
            if its {
                titles.push(one.text("title").to_owned());
            }
            !its
        });
        if list.is_empty() {
            fields.remove("missing");
        }
    }
    let input = part
        .unsigned("source")
        .and_then(|source| usize::try_from(source).ok()?.checked_sub(1))
        .and_then(|at| fields.get_mut("brief")?.get_mut(at));
    if let Some(input) = input {
        titles.push(input.text("title").to_owned());
        store::object(input).remove("left");
    }
    if let Some(notes) = fields.get_mut("notes").and_then(Value::as_array_mut) {
        let said: Vec<String> = titles
            .iter()
            .filter(|title| !title.is_empty())
            .flat_map(|title| [left_out_note(title), too_late_note(title)])
            .collect();
        notes.retain(|note| !said.iter().any(|one| note == one));
    }
}

/// Every missing recording due now, its tries begun again: the person pressed Retry.
pub(super) fn try_now(script: &mut Value) {
    for one in entries(script) {
        let fields = store::object(one);
        fields.remove("asked");
        fields.put("tries", 0);
        fields.put("nextAt", json!(now_ms()));
    }
}

/// The script's missing recordings, to change.
fn entries(script: &mut Value) -> impl Iterator<Item = &mut Value> {
    store::object(script)
        .get_mut("missing")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
}

/// The script's note that the producer went on without a recording.
pub fn left_out_note(title: &str) -> String {
    format!("{LEFT_OUT}{title} didn't come in.")
}

/// A case joined without one of its recordings, which came down whole but can't be played.
pub fn damaged_note(name: &str, case: &str) -> String {
    format!("{DAMAGED}{name} (in {case}) can't be played, so the case was joined without it.")
}

/// Adds a line to the script's notes, once.
pub fn add_note(script: &mut Value, said: &str) {
    let fields = store::object(script);
    let mut notes: Vec<Value> = fields.items("notes").to_vec();
    if !notes.iter().any(|one| one == said) {
        notes.push(json!(said));
    }
    fields.put("notes", json!(notes));
}

/// What the writer is told of footage not in the case: what's still missing, and what the producer went on without, so
/// it never writes around a gap without saying so. Empty when the case is whole.
pub fn for_writer(script: &Value) -> String {
    let missing: Vec<String> = listed(script)
        .iter()
        .map(|one| one.text("title").to_owned())
        .collect();
    let noted = |head: &str, tail: &str| -> Vec<String> {
        script
            .items("notes")
            .iter()
            .filter_map(|one| one.as_str()?.strip_prefix(head))
            .map(|one| one.strip_suffix(tail).unwrap_or(one).to_owned())
            .collect()
    };
    let left_out = noted(LEFT_OUT, " didn't come in.");
    let damaged = noted(
        DAMAGED,
        " can't be played, so the case was joined without it.",
    );
    if missing.is_empty() && left_out.is_empty() && damaged.is_empty() {
        return String::new();
    }
    let mut lines = Vec::new();
    if !missing.is_empty() {
        lines.push(format!(
            "Not in the footage yet: {} didn't come in, and Edit is still trying to bring {} in.",
            missing.join(", "),
            if missing.len() == 1 { "it" } else { "them" }
        ));
    }
    lines.extend(edit_formats::list_note!(
        left_out,
        ", ",
        "Not in the footage: the producer went on without {}, which didn't come in."
    ));
    lines.extend(edit_formats::list_note!(
        damaged,
        ", ",
        "Not in the footage: {} came down damaged and can't be played."
    ));
    lines.push("Don't write around the gap as if the case were whole: where the story needs what's missing, say so in your answer.".to_owned());
    lines.join(" ")
}

/// `said` with what footage isn't in the case, as Edit's note after it.
pub fn with_missing(said: &str, script: &Value) -> String {
    let note = for_writer(script);
    if note.is_empty() {
        return said.to_owned();
    }
    let said = said.trim();
    format!(
        "{said}{}(Edit's note on the footage: {note})",
        if said.is_empty() { "" } else { "\n\n" }
    )
}

/// The recordings an import run left missing (`now`), each with its tries carried from the list before the run
/// (`before`) and its next try set by what it failed on: what this run found missing again keeps counting.
pub fn carried(before: &[Value], now: Vec<Value>, at: u64) -> Vec<Value> {
    now.into_iter()
        .map(|mut one| {
            let id = one.text("id").to_owned();
            let error = one.text("error").to_owned();
            let prior = before.iter().find(|was| was.text("id") == id);
            let tried = prior.map_or(0, tries);
            let next = prior
                .map(next_at)
                .filter(|next| *next > at)
                .unwrap_or_else(|| next_try(&error, tried, at));
            let fields = store::object(&mut one);
            fields.put("tries", json!(tried));
            fields.put("nextAt", json!(next));
            one
        })
        .collect()
}

/// Script `id`'s row of tries, as its missing list says now: waiting until the soonest try while anything holds a
/// build, else crossed off. Reads the job table: off the server's thread.
pub fn schedule(app: &App, id: &str, script: &Value) {
    let key = key_of(id);
    let hold = listed(script);
    let by_itself = hold.iter().filter(|one| !one.is_true("asked"));
    let Some(at) = by_itself.map(next_at).min() else {
        if app.jobs.get(&key).is_some() {
            app.jobs.end(&key);
        }
        return;
    };
    if app.jobs.get(&key).is_none_or(|job| !job.live()) {
        let mut args = Map::new();
        args.put("title", json!(script.text("title")));
        app.jobs
            .begin(KIND, id, args, "", Some("trying again by itself"));
    }
    let mut args = Map::new();
    // Said as passing, so the connection coming back wakes it at once (jobs.rs `wake_passing`).
    args.put("waiting_on", "passing");
    app.jobs.settle_with(
        &key,
        State::Waiting,
        Settled {
            step: Some("trying again by itself".to_owned()),
            args,
            retry_at: Some(at.max(now_ms())),
            ..Settled::default()
        },
    );
}

/// The build a script waits to start, started now that nothing holds it (imports.rs `start_first_build`), after the
/// channel's teaching is read fresh. True when it started.
pub async fn build_if_waiting(app: &Arc<App>, id: &str) -> bool {
    crate::skills::refresh(app).await;
    let (app, id) = (Arc::clone(app), id.to_owned());
    crate::blocking_default(move || {
        super::imports::start_first_build(&app, &id) == super::imports::FirstBuild::Started
    })
    .await
}

/// The script in `dir` while its footage may still be brought in.
async fn open(dir: &Path) -> Result<Value, Resume> {
    let read = dir.to_path_buf();
    let script = crate::spawn_blocking(move || store::read(&read))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| Resume::Gone("the script is gone".to_owned()))?;
    if store::truthy(script.get("stoppedAt")) || script.text("status") != "ready" {
        return Err(Resume::Gone("its import isn't ready".to_owned()));
    }
    Ok(script)
}

/// Looks at script `id` again in a minute: something else is on it.
async fn later(app: &Arc<App>, id: &str, mut script: Value) {
    let (app, id) = (Arc::clone(app), id.to_owned());
    let _ = crate::spawn_blocking(move || {
        for one in entries(&mut script) {
            store::object(one).put("nextAt", json!(now_ms() + BUSY_MS));
        }
        schedule(&app, &id, &script);
    })
    .await;
}

/// Saves how tries went, by recording: one that came is off the list; one that didn't says why, and when it's next
/// tried, or that it waits for a person; `None`, not tried after all (stopped), waits for the next round.
async fn settle(
    app: &Arc<App>,
    dir: &Path,
    id: &str,
    results: Vec<(String, Option<Result<(), String>>)>,
) -> Option<Value> {
    let (app, dir, id) = (Arc::clone(app), dir.to_path_buf(), id.to_owned());
    crate::blocking_default(move || {
        let saved = app.script.update(
            &dir,
            |script| {
                let written = store::written(script);
                let of = |one: &Value| {
                    results
                        .iter()
                        .find(|(id, _)| id == one.text("id"))
                        .map(|(_, got)| got)
                };
                if let Some(list) = store::object(script)
                    .get_mut("missing")
                    .and_then(Value::as_array_mut)
                {
                    list.retain(|one| !matches!(of(one), Some(Some(Ok(())))));
                    if list.is_empty() {
                        store::object(script).remove("missing");
                    }
                }
                for one in entries(script) {
                    match of(one) {
                        Some(Some(Err(error))) => {
                            let count = tries(one) + 1;
                            let kind = failure::kind_of(&Failure::new(error.as_str()));
                            let fields = store::object(one);
                            fields.put("tries", json!(count));
                            fields.put("error", json!(error));
                            fields.put("nextAt", json!(next_try(error, count, now_ms())));
                            if written && (!failure::waits_by_itself(kind) || count >= MOST_LATE) {
                                fields.put("asked", true);
                            }
                        }
                        Some(None) => {
                            let at = now_ms() + failure::scaled(failure::PASSING_EVERY_MS);
                            store::object(one).put("nextAt", json!(at));
                        }
                        _ => {}
                    }
                }
            },
            true,
        );
        let script = saved.or_else(|_| store::read(&dir)).ok()?;
        schedule(&app, &id, &script);
        Some(script)
    })
    .await
}

/// Tries script `id`'s recordings that are due (the row's wait is over, or a restart). Each that comes is joined after
/// the footage; each that doesn't counts a try. Once nothing holds the build any more, it starts without them.
async fn try_again(app: &Arc<App>, id: &str) -> Result<(), Resume> {
    let data = super::data_of(app);
    let dir =
        store::script_dir(&data, id).map_err(|_| Resume::Gone("the script is gone".to_owned()))?;
    let script = open(&dir).await?;
    let hold = listed(&script);
    if hold.is_empty() {
        build_if_waiting(app, id).await;
        return Err(Resume::Gone("nothing holds its build any more".to_owned()));
    }
    if app.script.working(id) {
        later(app, id, script).await;
        return Ok(());
    }
    let now = now_ms();
    let due: Vec<String> = hold
        .iter()
        .filter(|one| !one.is_true("asked") && next_at(one) <= now)
        .map(|one| one.text("id").to_owned())
        .collect();
    let name = super::cloud::named(id, script.text("title"));
    let mut came = Vec::new();
    let mut failed = Vec::new();
    if !due.is_empty() {
        for (which, got) in super::imports::fetch_missing(app, &dir, id, &script, &due).await {
            match got {
                Ok((item, read)) => came.push((which, item, read)),
                Err(error) => {
                    diag::warn!(
                        "script",
                        "{name}: missing recording {which} still didn't come in: {error}"
                    );
                    failed.push((which, Some(Err(error))));
                }
            }
        }
    }
    // A download can take a while: the script as it is now.
    open(&dir).await?;
    let mut after = settle(app, &dir, id, failed).await;
    if !came.is_empty() {
        let Some(joined) = join(app, &data, id, &dir, came).await else {
            // What came is kept, so the next look finds it at once.
            if let Some(script) = after {
                later(app, id, script).await;
            }
            return Ok(());
        };
        let titles: Vec<String> = joined
            .iter()
            .filter(|(_, _, got)| matches!(got, Some(Ok(()))))
            .map(|(_, title, _)| title.clone())
            .collect();
        let results = joined.into_iter().map(|(id, _, got)| (id, got)).collect();
        after = settle(app, &dir, id, results).await;
        if let Some(script) = after.as_ref().filter(|script| store::written(script)) {
            if !titles.is_empty() {
                write_in(app, id, &dir, script, &titles);
            }
        }
    }
    if after.is_some_and(|script| !store::written(&script) && holding(&script).is_empty()) {
        diag::info!(
            "script",
            "{name}: nothing it waited for is still on its way: writing starts"
        );
        build_if_waiting(app, id).await;
    }
    Ok(())
}

/// A recording's id on the list, its title, and how joining it went (`None`: stopped before it).
type Joined = (String, String, Option<Result<(), String>>);

/// Joins what came after the script's footage, as the script's own job. None while another one runs.
async fn join(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    dir: &Path,
    came: Vec<(String, super::imports::Item, PathBuf)>,
) -> Option<Vec<Joined>> {
    let script = store::read(dir).ok()?;
    let work = super::jobs::Work {
        kind: "link",
        what: "adding footage that came late".into(),
    };
    let mut out: Vec<Joined> = came
        .iter()
        .map(|(which, item, _)| (which.clone(), item.title.clone(), None))
        .collect();
    let (send, receive) = tokio::sync::oneshot::channel();
    let (doing, folder, which) = (Arc::clone(app), dir.to_path_buf(), id.to_owned());
    app.script
        .jobs
        .start(
            data,
            id,
            script.text("title"),
            work,
            move |job| async move {
                let mut results = Vec::new();
                for (_, item, read) in came {
                    if job.is_stopped() {
                        break;
                    }
                    let late = super::links::Late {
                        source: item.source,
                        url: &item.url,
                        title: &item.title,
                    };
                    results.push(
                        super::links::rejoin(&doing, &job, &which, &folder, late, read).await,
                    );
                }
                let _ = send.send(results);
                Ok(("Added the footage that was missing.".into(), 0.0))
            },
        )
        .ok()?;
    let results = receive.await.unwrap_or_default();
    app.script.jobs.finished(id).await;
    for (one, got) in out.iter_mut().zip(results) {
        one.2 = Some(got);
    }
    Some(out)
}

/// Has the agent write footage that came late into a script it wrote without it. One that has gone on to an edit or a
/// review isn't changed under anybody: the chat says the footage is there.
fn write_in(app: &Arc<App>, id: &str, dir: &Path, script: &Value, titles: &[String]) {
    let list = titles
        .iter()
        .map(|title| format!("“{title}”"))
        .collect::<Vec<_>>()
        .join(", ");
    let verb = if titles.len() == 1 { "is" } else { "are" };
    let gone_on = !script.child("edit").text("project").is_empty()
        || !script.child("review").text("url").is_empty();
    let why = if gone_on {
        None
    } else {
        let request = format!("(Edit's note, not the producer's words: footage that hadn't come in when this script was written {verb} in it now: {list}. Write it in, from its footage and transcript above: a case of its own with its narration, where THE BRIEF's order puts it, as long as the script's other cases and written as they are. If its narration is here already, put its footage with it and take out notes that say it's missing. More footage of a case told already goes in only where it makes that case better. Leave everything else as it is. Begin your reply by saying it came in, then what you added.)");
        let task = super::recovery::Task::FollowUp {
            say: false,
            request,
            focus: Value::Null,
        };
        match super::recovery::start(app, id, task) {
            Ok(_) => return,
            Err(error) => Some(error),
        }
    };
    if let Some(why) = why {
        diag::warn!("script", "{id}: writing in {list}: {why}");
    }
    let said = format!("{list} came in late and {verb} in the footage now, but not in the script. Ask me to write it in.");
    super::chat::add(dir, super::chat::turn("editor", &said, None, false, &[]));
}

/// What starts a script's tries again after a restart, or when their wait falls due.
pub fn resumers(app: &Arc<App>) -> Resumers {
    crate::jobs::Resumers::from([crate::jobs::handler(app, KIND, |app, job| async move {
        try_again(&app, &job.project).await
    })])
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn only_footage_on_its_way_in_its_quick_tries_holds_writing() {
        let script = json!({"missing": [
            {"id": "0", "title": "Day 1", "error": "Google Drive didn't answer: connection reset"},
            {"id": "1", "title": "Day 2", "error": "Google Drive didn't answer: connection reset", "tries": 3},
            {"id": "2", "title": "Day 3", "error": "Not enough room on this Mac: 4 GB more is needed"},
        ]});
        let hold = holding(&script);
        let ids: Vec<&str> = hold.iter().map(|one| one.text("id")).collect();
        assert!(ids.contains(&"0") && !ids.contains(&"1"), "{ids:?}");
        assert_eq!(
            line(&hold[..1]),
            "Writing waits: Day 1 is still on its way. It starts by itself in a few minutes, with or without it."
        );
        assert!(line(&[
            json!({"title": "A"}),
            json!({"title": "B"}),
            json!({"title": "C"})
        ])
        .starts_with("Writing waits: A, B and C are still"));
    }

    #[test]
    fn a_written_script_waits_for_nothing_and_what_arrives_is_no_longer_missing() {
        let link = "https://www.youtube.com/watch?v=bbbbbbbbbbb";
        let mut script = json!({
            "builtAt": 1,
            "brief": [{"url": "https://youtu.be/aaaaaaaaaaa"}, {"url": link, "title": "The park", "left": true}],
            "missing": [
                {"id": "1", "title": "The park", "url": link, "error": "timed out"},
                {"id": "2", "title": "The shop", "url": "https://youtu.be/ccccccccccc", "error": "timed out"},
            ],
            "notes": [left_out_note("The park"), too_late_note("The park"), "Another note."],
        });
        assert!(holding(&script).is_empty());
        arrived(
            &mut script,
            &json!({"title": "The park", "url": "https://youtu.be/bbbbbbbbbbb", "source": 2}),
        );
        assert_eq!(script["missing"].as_array().unwrap().len(), 1, "{script}");
        assert_eq!(script["missing"][0]["title"], "The shop");
        assert_eq!(script["notes"], json!(["Another note."]));
        assert!(script["brief"][1].get("left").is_none());
        script["missing"][0]["asked"] = json!(true);
        script["missing"][0]["tries"] = json!(12);
        try_now(&mut script);
        assert!(script["missing"][0].get("asked").is_none());
        assert_eq!(script["missing"][0]["tries"], 0);
    }

    #[test]
    fn tries_carry_over_and_the_next_one_comes_by_what_it_failed_on() {
        let before = vec![
            json!({"id": "0", "title": "Day 1", "error": "timed out", "tries": 2, "nextAt": 5}),
        ];
        let now = vec![
            json!({"id": "0", "title": "Day 1", "error": "timed out"}),
            json!({"id": "1", "title": "Day 2", "error": "timed out"}),
        ];
        let kept = carried(&before, now, 1_000);
        assert_eq!(kept[0]["tries"], 2);
        assert_eq!(kept[1]["tries"], 0);
        // A first failure's first wait: a minute.
        assert_eq!(kept[1]["nextAt"], 1_000 + failure::scaled(60_000));
        assert_eq!(kept[0]["nextAt"], 1_000 + failure::scaled(15 * 60_000));
    }
}
