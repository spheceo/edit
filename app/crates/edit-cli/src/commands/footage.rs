//! `edit footage where|pull|evict <id>` and `edit footage idle` (cli_footage.ts), and `edit hold`, `edit release`,
//! `edit take` (cli_hold.ts, #35, #89), through this machine's running server (footage_map.ts and cloud_projects.ts
//! have the rules):
//!
//!   footage where <id>   which machines hold the project's footage (their last heartbeats), and how much is here
//!   footage pull <id>    its originals and whole proxies brought here now; `--wait` follows them until they're down
//!   footage evict <id>   its footage here let go now, by the cleaner's rules
//!   footage idle         what a sweep of R2 would delete: footage no machine has read in 14 days (a report)
//!   hold                 the cloud projects held here, and what keeps each
//!   release <id>         its changes pushed, then its lock let go
//!   take <id> [--wait] [--lock]   a cloud project brought here, with its footage
//!
//! Kenobi, Dec 1: nothing said it held SMART Cops while mandalorian exported it.

use std::time::Duration;

use crate::client::{Client, Project};
use crate::commands::cache::held_text;
use crate::flags::Flags;
use crate::json::J;
use crate::short_id::{encode, short_id};
use crate::table::{table_fit, width, Fit};
use crate::words::{iso_utc, js_round, now_ms, this_machine, to_fixed};
use crate::{err, obj, out, say, Fail, Res};

pub const USAGE: &str = "use edit footage where|pull|evict <project> [--json] (pull: --wait, --force), or edit footage idle [--fresh] [--json]";
const HOLD_USAGE: &str = "usage: edit hold [--json] | edit release <project> [--json] | edit take <project> [--wait] [--lock] [--json]";

fn gb(bytes: f64) -> String {
    format!(
        "{} GB",
        to_fixed(bytes.max(0.0) / 1e9, if bytes < 10e9 { 2 } else { 1 })
    )
}

fn ago(at: f64, now: f64) -> String {
    let seconds = js_round((now - at) / 1000.0).max(0.0);
    if seconds < 90.0 {
        format!("{seconds}s ago")
    } else if seconds < 5400.0 {
        format!("{}m ago", js_round(seconds / 60.0))
    } else {
        format!("{}h ago", js_round(seconds / 3600.0))
    }
}

fn num(value: &J) -> f64 {
    value.num().unwrap_or(0.0)
}

/// Which machines hold a project's footage, a line each: this machine by its own name with what it holds now, the
/// others as their heartbeats said.
pub fn where_text(footage: &J, room: usize, now: f64, name: &str) -> String {
    let here = footage.get("here");
    let yes = |value: &J| if value.is_true() { "yes" } else { "no" };
    let mut rows: Vec<J> = Vec::new();
    if num(here.get("bytes")) > 0.0 {
        rows.push(obj! { "machine" => name, "footage" => gb(num(here.get("bytes"))), "all" => yes(here.get("complete")), "seen" => "now" });
    }
    let listed = footage.get("where");
    for one in listed
        .arr()
        .iter()
        .filter(|one| one.get("machine").str() != Some(name))
    {
        rows.push(obj! { "machine" => one.get("machine").clone(), "footage" => gb(num(one.get("bytes"))), "all" => yes(one.get("complete")), "seen" => ago(num(one.get("lastSeen")), now) });
    }
    let mut lines: Vec<String> = Vec::new();
    let unknown = listed.is_null().then(|| {
        format!(
            "Other machines: not known ({}).",
            footage
                .get("whereError")
                .str()
                .unwrap_or("the farm didn't answer")
        )
    });
    if rows.is_empty() {
        lines.extend(unknown);
        lines.push("No machine holds any.".to_owned());
        return lines.join("\n");
    }
    lines.push(table_fit(
        &rows,
        &["machine", "footage", "all", "seen"],
        Fit {
            fit: &["machine"],
            room,
            drop: &[],
            middle: &["machine"],
        },
    ));
    lines.extend(unknown);
    lines.join("\n")
}

fn idle_text(report: &J) -> String {
    let since = report.get("trackingSince").num().map_or_else(
        || "?".to_owned(),
        |ms| iso_utc(ms).chars().take(10).collect(),
    );
    let at = report.get("at").num().map_or_else(
        || "?".to_owned(),
        |ms| {
            iso_utc(ms)
                .chars()
                .take(16)
                .collect::<String>()
                .replace('T', " ")
        },
    );
    let days = report.get("idleDays").num().unwrap_or(14.0);
    let mut lines = vec![format!(
        "R2 footage nobody has read in {} days: {} objects, {} (reads counted since {since}; report of {at} UTC). Nothing is deleted.",
        J::number_text(days),
        J::number_text(num(report.get("count"))),
        gb(num(report.get("bytes")))
    )];
    let biggest = report.get("biggest").arr();
    if !biggest.is_empty() {
        let now = now_ms();
        let rows: Vec<J> = biggest.iter().map(|one| obj! { "key" => one.get("key").clone(), "size" => gb(num(one.get("bytes"))), "last read" => one.get("lastUsed").num().map_or_else(|| "never seen".to_owned(), |at| ago(at, now)) }).collect();
        lines.push(table_fit(
            &rows,
            &["key", "size", "last read"],
            Fit::cut(&["key"]),
        ));
    }
    lines.join("\n")
}

fn pull_words(one: &J) -> String {
    let files = num(one.get("files"));
    if files == 0.0 {
        return "its originals are here; its proxies come down behind".to_owned();
    }
    let end = if one.get("finished").is_true() {
        match one.get("error").str() {
            None => ", done".to_owned(),
            Some(error) => format!(", stopped: {error}"),
        }
    } else {
        String::new()
    };
    format!(
        "{} originals, {} of {}{end}",
        J::number_text(files),
        gb(num(one.get("done"))),
        gb(num(one.get("total")))
    )
}

/// `edit footage …`.
pub async fn run(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if given.want_help() {
        out(USAGE);
        return Ok(());
    }
    let what = given.rest.first().map(String::as_str);
    if what == Some("idle") {
        given.check(&["fresh"], USAGE)?;
        let report = client
            .api(
                "GET",
                if given.has("fresh") {
                    "/api/footage/idle?fresh=1"
                } else {
                    "/api/footage/idle"
                },
                None,
            )
            .await?;
        say(given.json, &report, &idle_text(&report));
        return Ok(());
    }
    let (Some(what), Some(query)) = (what, given.rest.get(1)) else {
        return Err(Fail::new(USAGE));
    };
    if !["where", "pull", "evict"].contains(&what) {
        return Err(Fail::new(USAGE));
    }
    given.check(
        if what == "pull" {
            &["wait", "force"]
        } else {
            &[]
        },
        USAGE,
    )?;
    let project = client.resolve_project(query).await?;
    pull_or(client, &given, what, &project).await
}

async fn pull_or(client: &Client, given: &Flags, what: &str, project: &Project) -> Res<()> {
    let path = format!("/api/projects/{}/footage", encode(&project.id));
    if what == "where" {
        let footage = client.api("GET", &format!("{path}/where"), None).await?;
        say(
            given.json,
            &footage,
            &format!(
                "{}\n{}",
                project.name,
                where_text(&footage, width(), now_ms(), &this_machine())
            ),
        );
        return Ok(());
    }
    if what == "evict" {
        let done = client.api("POST", &format!("{path}/evict"), None).await?;
        let held = held_text(done.get("held").arr());
        let files = num(done.get("files"));
        let let_go = if files > 0.0 {
            format!(
                "let go of {} ({} files)",
                gb(num(done.get("freed"))),
                J::number_text(files)
            )
        } else {
            "nothing let go".to_owned()
        };
        let kept = match done.get("kept").str() {
            Some(kept) if held.is_empty() => format!("; {kept}."),
            _ => ".".to_owned(),
        };
        say(
            given.json,
            &done,
            &[vec![format!("{}: {let_go}{kept}", project.name)], held]
                .concat()
                .join("\n"),
        );
        return Ok(());
    }
    let mut state = client
        .api(
            "POST",
            &format!(
                "{path}/pull{}",
                if given.has("force") { "?force=1" } else { "" }
            ),
            None,
        )
        .await?;
    if !given.has("wait") {
        let warning = state
            .get("warning")
            .str()
            .map(|warning| format!(" {warning}"))
            .unwrap_or_default();
        say(
            given.json,
            &state,
            &format!("{}: {}.{warning}", project.name, pull_words(&state)),
        );
        return Ok(());
    }
    // Followed until the originals are down (or it stopped): the server says how far it's got every few seconds.
    while !state.get("finished").is_true() {
        if !given.json {
            out(&format!("{}: {}", project.name, pull_words(&state)));
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
        let footage = client.api("GET", &format!("{path}/where"), None).await?;
        let pulling = footage.get("pulling");
        state = if pulling.is_null() {
            state.clone().spread(&obj! { "finished" => true })
        } else {
            pulling.clone()
        };
    }
    say(
        given.json,
        &state,
        &format!("{}: {}.", project.name, pull_words(&state)),
    );
    if state.get("error").is_null() {
        Ok(())
    } else {
        Err(Fail::silent(1))
    }
}

/// What `edit take` did, in words: brought or already here, and who's editing it when it isn't this machine.
pub fn taken_text(project: &Project, taken: &J) -> String {
    let place = if !taken.get("cloud").is_true() {
        "is on this machine (only here, not a cloud project)"
    } else if taken.get("brought").is_true() {
        "is brought here from the cloud"
    } else {
        "was here already"
    };
    let who = taken.get("holder").str().map(|holder| format!("\n{holder} is editing it: what's changed here waits until they let go (Take over in Edit's window takes it from them)")).unwrap_or_default();
    format!("{} ({}) {place}{who}", project.name, project.short)
}

fn kept_words(one: &J) -> String {
    let keeping: Vec<String> = one.get("keeping").arr().iter().map(J::cell).collect();
    if !keeping.is_empty() {
        keeping.join("; ")
    } else if one.get("confirmed").is_true() {
        "nothing: let go within a minute".to_owned()
    } else {
        "a lock from before a restart: renewed or let go now".to_owned()
    }
}

/// `edit hold`, `edit release <id>`, `edit take <id>`.
pub async fn hold(client: &Client, command: &str, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if given.want_help() {
        out(HOLD_USAGE);
        return Ok(());
    }
    given.check(
        if command == "take" {
            &["wait", "lock"]
        } else {
            &[]
        },
        HOLD_USAGE,
    )?;
    if command == "take" {
        let [which] = given.rest.as_slice() else {
            return Err(Fail::new("usage: edit take <project> [--wait] [--lock]"));
        };
        let project = client.resolve_project(which).await?;
        let at = format!("/api/projects/{}", encode(&project.id));
        let taken = client
            .api("POST", &format!("{at}/cloud/take"), None)
            .await?;
        // --lock is the window's Take over: explicit, because a teammate's edit goes on hold when it's taken (#146).
        let locked = if given.has("lock") {
            Some(
                client
                    .api("POST", &format!("{at}/cloud/takeover"), None)
                    .await?,
            )
        } else {
            None
        };
        if given.json && !given.has("wait") {
            let footage = client
                .api("POST", &format!("{at}/footage/pull"), None)
                .await?;
            let mut value = taken.clone();
            if let Some(locked) = locked {
                value.set("lock", locked);
            }
            value.set("footage", footage);
            out(&value.pretty());
            return Ok(());
        }
        if given.json {
            err(&format!("edit: {}", taken_text(&project, &taken)));
        } else {
            out(&format!(
                "{}{}",
                taken_text(&project, &taken),
                if locked.is_some() {
                    "\nIts lock is held here now"
                } else {
                    ""
                }
            ));
        }
        let mut more = vec!["pull".to_owned(), project.id.clone()];
        if given.has("wait") {
            more.push("--wait".to_owned());
        }
        if given.json {
            more.push("--json".to_owned());
        }
        return pull_or(client, &Flags::parse(&more), "pull", &project).await;
    }
    if command == "release" {
        let Some(which) = given.rest.first() else {
            return Err(Fail::new("usage: edit release <project>"));
        };
        let project = client.resolve_project(which).await?;
        let done = client
            .api(
                "POST",
                &format!("/api/projects/{}/cloud/release", encode(&project.id)),
                None,
            )
            .await?;
        let words = if done.get("released").is_true() {
            format!(
                "Let go of {} ({}){}",
                project.name,
                project.short,
                done.get("note")
                    .str()
                    .map(|note| format!(": {note}"))
                    .unwrap_or_default()
            )
        } else {
            format!("{} ({}) isn't held here", project.name, project.short)
        };
        say(given.json, &done, &words);
        return Ok(());
    }
    if !given.rest.is_empty() {
        return Err(Fail::new("usage: edit hold, or edit release <project>"));
    }
    let answer = client.api("GET", "/api/cloud/held", None).await?;
    let held = answer.get("held");
    let words = if held.arr().is_empty() {
        "This machine holds no cloud project".to_owned()
    } else {
        let rows: Vec<J> = held
            .arr()
            .iter()
            .map(|one| {
                let unrenewed = one.get("unrenewed_s").num().map(|seconds| format!(" · NOT RENEWED for {} s of its 120 s lease (the cloud isn't answering)", J::number_text(seconds))).unwrap_or_default();
                obj! { "id" => short_id(one.get("id").text()), "name" => one.get("name").str().unwrap_or(""), "rev" => one.get("rev").clone(), "kept" => format!("{}{unrenewed}", kept_words(one)) }
            })
            .collect();
        table_fit(
            &rows,
            &["id", "name", "rev", "kept"],
            Fit::cut(&["kept", "name"]),
        )
    };
    say(given.json, held, &words);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_where_footage_is() {
        let footage = obj! { "here" => obj! { "bytes" => 12e9, "complete" => true }, "where" => J::Arr(vec![obj! { "machine" => "kenobi", "bytes" => 3e9, "complete" => false, "lastSeen" => 1_000.0 }]), "whereError" => J::Null };
        let text = where_text(&footage, 80, 61_000.0, "mandalorian");
        assert!(text.contains("mandalorian  12.0 GB  yes  now"), "{text}");
        assert!(
            text.contains("kenobi       3.00 GB  no   60s ago"),
            "{text}"
        );
        let none =
            obj! { "here" => obj! { "bytes" => 0 }, "where" => J::Null, "whereError" => "offline" };
        assert_eq!(
            where_text(&none, 80, 0.0, "m"),
            "Other machines: not known (offline).\nNo machine holds any."
        );
    }
}
