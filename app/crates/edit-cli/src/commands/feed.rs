//! `edit events [-f] [--project <p>] [--since 30m] [--changes] [--json]` (cli_events.ts, #38): what's happening in
//! this Edit, one line each (events.rs `line`): the last minutes, and with -f each as it comes, through a server
//! that stops and starts again (said). A harness attaches it as one background command and wakes on the lines it
//! cares about, instead of polling. Any failure exits 1.

use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;

use crate::client::{alive, Client};
use crate::events;
use crate::flags::Flags;
use crate::json::J;
use crate::wait::{came_back, form, ndjson, Unread, VALUED};
use crate::words::{duration, js_round, now_ms};
use crate::{obj, out, Fail, Res};

const USAGE: &str =
    "usage: edit events [-f|--follow] [--project <id>] [--since 30m] [--changes] [--json]";

/// An event's identity for --changes: the work it is about, not the moment it was said.
fn identity_of(event: &J) -> String {
    let data = event.get("data");
    let work = [
        data.get("job"),
        data.get("task"),
        data.get("short"),
        data.get("effect"),
    ]
    .into_iter()
    .find(|one| !one.is_null())
    .map(J::cell)
    .unwrap_or_default();
    format!(
        "{}:{}:{work}",
        event.get("kind").text(),
        event.get("project").get("id").text()
    )
}

/// Its words with the time-passing parts taken out ("working · 4 min so far", "12s ago"), which change on every poll.
pub fn steady_words(text: &str) -> String {
    static TIME: OnceLock<Option<Regex>> = OnceLock::new();
    static SPACE: OnceLock<Option<Regex>> = OnceLock::new();
    let time = TIME.get_or_init(|| Regex::new(r"(?-u:\b)(?:<1|\d+)\s?(?:s|sec|seconds|min|minutes|h|hr|hours)(?:\s+\d+\s?(?:s|min|h))?(?:\s+so far|\s+ago)?(?-u:\b)").ok());
    let space = SPACE.get_or_init(|| Regex::new(r"\s+").ok());
    let (Some(time), Some(space)) = (time, space) else {
        return text.trim().to_owned();
    };
    let steady = time.replace_all(text, "<time>");
    space.replace_all(&steady, " ").trim().to_owned()
}

/// Whether this event says something new for its work; `seen` is what was printed for each.
pub fn changed(event: &J, seen: &mut Vec<(String, String)>) -> bool {
    let progress = event
        .get("data")
        .get("progress")
        .num()
        .map(|share| J::number_text(js_round(share * 1000.0) / 1000.0))
        .unwrap_or_default();
    let now = format!(
        "{}:{}:{progress}",
        event.get("severity").text(),
        steady_words(event.get("text").text())
    );
    let key = identity_of(event);
    match seen.iter_mut().find(|(one, _)| *one == key) {
        Some(one) if one.1 == now => false,
        Some(one) => {
            one.1 = now;
            true
        }
        None => {
            seen.push((key, now));
            true
        }
    }
}

/// `edit events …`.
pub async fn run(client: &Client, args: &[String]) -> Res<()> {
    run_given(client, args).await.map_err(|fail| {
        if fail.message.is_empty() {
            fail
        } else {
            fail.with_code(1)
        }
    })
}

async fn run_given(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse_with(args, VALUED);
    if given.want_help() {
        out(USAGE);
        return Ok(());
    }
    given.check(&["f", "follow", "project", "since", "changes"], USAGE)?;
    let follow = args.iter().any(|one| one == "-f") || given.has("follow");
    let back = match given.get("since") {
        None => 10.0 * 60_000.0,
        Some(text) => duration(&text)
            .ok_or_else(|| Fail::new(format!("--since {text}: say it as 30m, 2h or 45s")))?,
    };
    let project = match given.get("project") {
        Some(asked) => Some(client.resolve_project(&asked).await?.id),
        None => None,
    };
    let json = given.json;
    // What this command sees of the server itself, said as the server's own lines are.
    let say = |severity: &str, text: &str| {
        let event = obj! { "seq" => 0, "at" => now_ms().floor(), "severity" => severity, "kind" => "server", "project" => J::Null, "text" => text };
        out(&if json {
            event.compact()
        } else {
            events::line(&event)
        });
    };
    let mut since = (now_ms() - back).floor();
    let mut pid: Option<f64> = None;
    let mut reason: Option<String> = None;
    let mut printed: Vec<(String, String)> = Vec::new();
    let changes = given.has("changes");
    loop {
        let (base, _) = client.server(false, false).await?;
        let mut query = vec![("since".to_owned(), J::number_text(since))];
        if let Some(project) = &project {
            query.push(("project".to_owned(), project.clone()));
        }
        if follow {
            query.push(("follow".to_owned(), "1".to_owned()));
        }
        let url = format!("{base}/api/events?{}", form(&query));
        let mut on_line = |line: &J| -> bool {
            let hello = line.get("hello");
            if !hello.is_null() {
                let said = hello.get("pid").num();
                if let Some(was) = pid.filter(|was| said != Some(*was)) {
                    say(
                        "info",
                        &format!(
                            "Edit is back (pid {}, was {})",
                            said.map_or_else(|| "?".to_owned(), J::number_text),
                            J::number_text(was)
                        ),
                    );
                }
                pid = said.or(pid);
                return false;
            }
            let event = line.get("event");
            if event.is_null() {
                return false;
            }
            // A line once: the replay after a restart starts after the last one heard.
            since = since.max(event.get("at").num().unwrap_or(0.0) + 1.0);
            if event.get("kind").str() == Some("server") {
                reason = Some(
                    event
                        .get("data")
                        .get("why")
                        .str()
                        .unwrap_or(event.get("text").text())
                        .to_owned(),
                );
            }
            if !changes || changed(event, &mut printed) {
                out(&if json {
                    event.compact()
                } else {
                    events::line(event)
                });
            }
            false
        };
        if let Err(Unread::Refused(words)) = ndjson(client, &url, &mut on_line).await {
            return Err(Fail::new(words));
        }
        if !follow {
            return Ok(());
        }
        if pid.is_some_and(|pid| alive(pid as i32)) {
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        }
        let was = pid
            .map(|pid| format!(" (pid {})", J::number_text(pid)))
            .unwrap_or_default();
        let why = reason
            .take()
            .map(|why| format!(": {why}"))
            .unwrap_or_default();
        say(
            "error",
            &format!("Edit stopped{was}{why}; waiting for it to come back"),
        );
        // Followed for as long as asked (Ctrl-C ends it): the next server's events from where these left off.
        while !came_back(client, Duration::from_secs(60)).await {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steady_words_drop_the_time_passing() {
        assert_eq!(steady_words("working · 4 min so far"), "working · <time>");
        assert_eq!(
            steady_words("uploaded 12s ago,  then"),
            "uploaded <time>, then"
        );
        assert_eq!(steady_words("render 1h 20min"), "render <time>");
        let mut seen = Vec::new();
        let event = obj! { "kind" => "job", "severity" => "info", "text" => "exporting · 3 min so far", "data" => obj! { "job" => "e1" } };
        assert!(changed(&event, &mut seen));
        let later = obj! { "kind" => "job", "severity" => "info", "text" => "exporting · 4 min so far", "data" => obj! { "job" => "e1" } };
        assert!(!changed(&later, &mut seen));
    }
}
