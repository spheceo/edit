//! Footage still on its way holds a script's build (script/missing.ts `holding`, `buildIfWaiting`; Sphe, Nov 18: "an
//! import never stops or asks a question because of one file, and missing footage is never silently written
//! around"). An import carries on past a recording that fails and lists it on the script (`missing`, imports.rs);
//! writing waits only while one of them is still on its way: a passing failure, a busy encoder or a full disk in its
//! quick tries (failure.rs `PASSING_WAITS`: 1, 5 and 15 minutes). One that won't come by itself (a file only a person
//! can put right, a refusal the same every time, a long wait like Drive's day) or still not here after them holds
//! nothing: the build starts, and writes from what came.
//!
//! The hold is the build kept on the script (`firstBuild`, script_agent.rs `start_build`), and what ends it is named:
//! the recording arriving (its import runs again, and starts the build as it ends ready), the person going on without
//! it (Write without it: `skip_missing`), or its quick tries running out. The tries are a row in the job table
//! (`missing:<id>`, waiting until the soonest try, `waiting_on: passing` so the connection coming back wakes it), so
//! a restart keeps them, and only the computer that ran the import has one. Each recording's tries and next try are
//! kept on its line of `missing` (`tries`, `nextAt`); a try fetches only the recordings due, and the import runs again
//! only once one of them came.
//!
//! Not here (yet), Bun's tries past the hold: a recording still missing after its quick tries was tried every 30
//! minutes for as long as the script wasn't written, then left out with a note; and one that came was joined onto the
//! case (`rejoin`) where here the import runs again whole (its recordings heard again).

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

pub fn key_of(id: &str) -> String {
    crate::jobs::key_of(KIND, id, "")
}

fn listed(script: &Value) -> Vec<Value> {
    script
        .get("missing")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn kind_of(one: &Value) -> Kind {
    failure::kind_of(&Failure::new(store::text(one, "error")))
}

fn tries(one: &Value) -> u64 {
    one.get("tries").and_then(Value::as_u64).unwrap_or(0)
}

fn next_at(one: &Value) -> u64 {
    one.get("nextAt").and_then(Value::as_u64).unwrap_or(0)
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
/// their quick tries. Not one only a person can put right, a refusal the same every time, or one a long wait away.
pub fn holding(script: &Value) -> Vec<Value> {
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
        .map(|one| match store::text(one, "title") {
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
    let mut notes: Vec<Value> = fields
        .get("notes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !notes.iter().any(|one| one == said) {
        notes.push(json!(said));
    }
    fields.insert("notes".to_owned(), json!(notes));
}

/// What the writer is told of footage not in the case: what's still missing, and what the producer went on without, so
/// it never writes around a gap without saying so. Empty when the case is whole.
pub fn for_writer(script: &Value) -> String {
    let missing: Vec<String> = listed(script)
        .iter()
        .map(|one| store::text(one, "title").to_owned())
        .collect();
    let noted = |head: &str, tail: &str| -> Vec<String> {
        script
            .get("notes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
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
    if !left_out.is_empty() {
        lines.push(format!(
            "Not in the footage: the producer went on without {}, which didn't come in.",
            left_out.join(", ")
        ));
    }
    if !damaged.is_empty() {
        lines.push(format!(
            "Not in the footage: {} came down damaged and can't be played.",
            damaged.join(", ")
        ));
    }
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
            let id = store::text(&one, "id").to_owned();
            let error = store::text(&one, "error").to_owned();
            let prior = before.iter().find(|was| store::text(was, "id") == id);
            let tried = prior.map_or(0, tries);
            let next = prior
                .map(next_at)
                .filter(|next| *next > at)
                .unwrap_or_else(|| next_try(&error, tried, at));
            let fields = store::object(&mut one);
            fields.insert("tries".to_owned(), json!(tried));
            fields.insert("nextAt".to_owned(), json!(next));
            one
        })
        .collect()
}

/// Script `id`'s row of tries, as its missing list says now: waiting until the soonest try while anything holds a
/// build, else crossed off. Reads the job table: off the server's thread.
pub fn schedule(app: &App, id: &str, script: &Value) {
    let key = key_of(id);
    let hold = holding(script);
    let Some(at) = hold.iter().map(next_at).min() else {
        if app.jobs.get(&key).is_some() {
            app.jobs.end(&key);
        }
        return;
    };
    if app.jobs.get(&key).is_none_or(|job| !job.live()) {
        let mut args = Map::new();
        args.insert("title".to_owned(), json!(store::text(script, "title")));
        app.jobs
            .begin(KIND, id, args, "", Some("trying again by itself"));
    }
    let mut args = Map::new();
    // Said as passing, so the connection coming back wakes it at once (jobs.rs `wake_passing`).
    args.insert("waiting_on".to_owned(), json!("passing"));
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
    tokio::task::spawn_blocking(move || {
        super::imports::start_first_build(&app, &id) == super::imports::FirstBuild::Started
    })
    .await
    .unwrap_or(false)
}

/// Tries script `id`'s recordings that are due (the row's wait is over, or a restart). Each that comes has the
/// import run again, which starts the held build as it ends ready; each that doesn't counts a try. Once nothing holds
/// the build any more, it starts without them.
async fn try_again(app: &Arc<App>, id: &str) -> Result<(), Resume> {
    let data = super::data_of(app);
    let dir =
        store::script_dir(&data, id).map_err(|_| Resume::Gone("the script is gone".to_owned()))?;
    let read = dir.clone();
    let script = tokio::task::spawn_blocking(move || store::read(&read))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| Resume::Gone("the script is gone".to_owned()))?;
    if store::truthy(script.get("stoppedAt")) || store::text(&script, "status") != "ready" {
        return Err(Resume::Gone("its import isn't ready".to_owned()));
    }
    if store::written(&script) {
        return Err(Resume::Gone("it's written already".to_owned()));
    }
    let hold = holding(&script);
    if hold.is_empty() {
        build_if_waiting(app, id).await;
        return Err(Resume::Gone("nothing holds its build any more".to_owned()));
    }
    let now = now_ms();
    if app.script.working(id) {
        let (app, id) = (Arc::clone(app), id.to_owned());
        let _ = tokio::task::spawn_blocking(move || {
            let mut later = script;
            for one in store::object(&mut later)
                .get_mut("missing")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                store::object(one).insert("nextAt".to_owned(), json!(now + BUSY_MS));
            }
            schedule(&app, &id, &later);
        })
        .await;
        return Ok(());
    }
    let due: Vec<String> = hold
        .iter()
        .filter(|one| next_at(one) <= now)
        .map(|one| store::text(one, "id").to_owned())
        .collect();
    let name = super::cloud::named(id, store::text(&script, "title"));
    let tried = if due.is_empty() {
        Vec::new()
    } else {
        super::imports::fetch_missing(app, &dir, id, &script, &due).await
    };
    let arrived: Vec<String> = tried
        .iter()
        .filter(|(_, got)| got.is_ok())
        .map(|(which, _)| which.clone())
        .collect();
    if !arrived.is_empty() {
        diag::info(
            "script",
            &format!(
                "{name}: {} missing recording{} came in: its import runs again",
                arrived.len(),
                if arrived.len() == 1 { "" } else { "s" }
            ),
        );
        app.jobs.end(&key_of(id));
        return super::imports::resume(app, id, &json!({"kind": "retry_missing"}))
            .await
            .map(|_| ())
            .map_err(|error| {
                Resume::Gone(format!("its import didn't run again: {}", error.message))
            });
    }
    let failed: Vec<(String, String)> = tried
        .into_iter()
        .filter_map(|(which, got)| got.err().map(|error| (which, error)))
        .collect();
    for (which, error) in &failed {
        diag::warn(
            "script",
            &format!("{name}: missing recording {which} still didn't come in: {error}"),
        );
    }
    let (doing, which) = (Arc::clone(app), id.to_owned());
    let after = tokio::task::spawn_blocking(move || {
        let saved = doing.script.update(
            &dir,
            |script| {
                for one in store::object(script)
                    .get_mut("missing")
                    .and_then(Value::as_array_mut)
                    .into_iter()
                    .flatten()
                {
                    let id = store::text(one, "id").to_owned();
                    let Some((_, error)) = failed.iter().find(|(which, _)| *which == id) else {
                        continue;
                    };
                    let count = tries(one) + 1;
                    let fields = store::object(one);
                    fields.insert("tries".to_owned(), json!(count));
                    fields.insert("error".to_owned(), json!(error));
                    fields.insert("nextAt".to_owned(), json!(next_try(error, count, now_ms())));
                }
            },
            true,
        );
        let script = saved.or_else(|_| store::read(&dir)).ok()?;
        schedule(&doing, &which, &script);
        Some(holding(&script).is_empty())
    })
    .await
    .ok()
    .flatten();
    if after == Some(true) {
        diag::info(
            "script",
            &format!(
                "{name}: its missing footage's quick tries are over: writing starts without it"
            ),
        );
        build_if_waiting(app, id).await;
    }
    Ok(())
}

/// What starts a script's tries again after a restart, or when their wait falls due.
pub fn resumers(app: &Arc<App>) -> Resumers {
    let mut out: Resumers = std::collections::HashMap::new();
    let weak = Arc::downgrade(app);
    out.insert(
        KIND.to_owned(),
        Arc::new(move |job: crate::jobs::Job| {
            let weak = weak.clone();
            Box::pin(async move {
                let Some(app) = weak.upgrade() else {
                    return Err(Resume::Gone("Edit is stopping".to_owned()));
                };
                try_again(&app, &job.project).await
            })
        }),
    );
    out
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
        let ids: Vec<&str> = hold.iter().map(|one| store::text(one, "id")).collect();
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
