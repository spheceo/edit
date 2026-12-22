//! `edit feedback` (cli_feedback.ts, #36): a project's review notes from a shell.
//!
//!   edit feedback <project|review link>          its notes, read only (nothing is taken, no agent starts)
//!   edit feedback done <note> "<summary>"        fixed: what changed for it (the agent's feedback_done); one done
//!                                                already is refused unless --replace (#112)
//!   edit feedback unfixed <note> "<reason>"      left open, saying why (feedback_unfixed)
//!   edit feedback answer <note> "<answer>"       a question answered (feedback_answer)
//!   edit feedback <ref> --wait …                 `edit wait feedback <ref> …`
//!
//! A note is its id as listed (the start of a review note's, or app:<id> for the team's own notes in Edit); the
//! project is found from it when this machine has heard the review, else given with --project. A script's
//! review link or id lists that script's notes (#50), and they're marked the same way (#209): the script is found from
//! the note too, else given with --script.

use crate::client::{is_review_link, Client};
use crate::commands::tool::call_tool;
use crate::flags::Flags;
use crate::json::J;
use crate::short_id::encode;
use crate::table::terminal_columns;
use crate::{obj, out, Fail, Res};

const USAGE: &str = "usage:
  edit feedback <project|script|review link> [--wait [--idle 30m] [--open] [--timeout 8h] [--notify] [--then '<cmd>'] [--detach]] [--json]
  edit feedback done|unfixed|answer <note> \"<words>\" [--project <p> | --script <s>] [--replace] [--json]";

fn chars(text: &str) -> usize {
    text.chars().count()
}

fn take(text: &str, most: usize) -> String {
    text.chars().take(most).collect()
}

fn flat(text: &str) -> String {
    let mut out = String::new();
    let mut space = false;
    for one in text.chars() {
        if one.is_whitespace() {
            if !space {
                out.push(' ');
            }
            space = true;
        } else {
            out.push(one);
            space = false;
        }
    }
    out
}

fn replies(note: &J) -> String {
    let count = note.get("replies").arr().len();
    if count == 0 {
        String::new()
    } else {
        format!(" (+{count} repl{})", if count == 1 { "y" } else { "ies" })
    }
}

/// One line for a script review note (#50).
pub fn script_note_line(note: &J, width: usize) -> String {
    let id = note.get("id").text();
    let id = if chars(id) > 12 {
        take(id, 10)
    } else {
        id.to_owned()
    };
    let head = format!("v{}  {id}  ", note.get("version").cell());
    let quote = note
        .get("quote")
        .str()
        .filter(|quote| !quote.is_empty())
        .map(|quote| format!("on “{}”: ", take(&flat(quote), 32)))
        .unwrap_or_default();
    let text = note.get("text").text();
    let body = match note.get("replacement").str() {
        Some(replacement) if note.get("intent").str() == Some("suggestion") => format!(
            "{}“{replacement}”",
            if text.is_empty() {
                "suggest: ".to_owned()
            } else {
                format!("{text} → ")
            }
        ),
        _ => text.to_owned(),
    };
    let author = note.get("author").text();
    let said = format!(
        "{}{quote}{}{}",
        if author.is_empty() {
            String::new()
        } else {
            format!("{author}: ")
        },
        flat(&body),
        replies(note)
    );
    let tail = format!("  [{}]", note.get("status").text());
    let room = width.saturating_sub(chars(&head) + chars(&tail)).max(16);
    format!(
        "{head}{}{tail}",
        if chars(&said) > room {
            format!("{}…", take(&said, room - 1))
        } else {
            said
        }
    )
}

/// 74 → "1:14".
pub fn clock(seconds: f64) -> String {
    let whole = seconds.floor().max(0.0) as u64;
    let (hours, minutes, rest) = (whole / 3600, (whole % 3600) / 60, whole % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{rest:02}")
    } else {
        format!("{minutes}:{rest:02}")
    }
}

/// Whether a note is still to do: open on the review or in Edit, or left open with a reason.
pub fn is_open(note: &J) -> bool {
    let status = note.get("status").text();
    status == "open" || status == "queued" || status.starts_with("left open")
}

/// One line a note, cut to `width` columns: "0:14  abc123  Dave's bodycam  Marc: cut the pause here  [open]". What
/// was said always shows: a long status ("left open: <its reason>") is what's shortened (#41).
pub fn note_line(note: &J, width: usize) -> String {
    let id = note.get("id").text();
    let id = if note.get("on").str() == Some("review") && chars(id) > 12 {
        take(id, 10)
    } else {
        id.to_owned()
    };
    let at = note
        .get("at")
        .num()
        .map_or_else(|| "    ".to_owned(), |at| format!("{:>5}", clock(at)));
    let clip = note
        .get("clip")
        .str()
        .map(|clip| format!("{}  ", take(clip, 28)))
        .unwrap_or_default();
    let head = format!("{at}  {id}  {clip}");
    let author = note.get("author").text();
    let said = format!(
        "{}{}{}",
        if author.is_empty() {
            String::new()
        } else {
            format!("{author}: ")
        },
        flat(note.get("text").text()),
        replies(note)
    );
    let room = width.saturating_sub(chars(&head)).max(16);
    let status = flat(note.get("status").text());
    // The words come first; the status takes the rest, up to 30 columns, more when the words leave it room.
    let need = chars(&status) + 4;
    let words = chars(&said).min(room.saturating_sub(need.min(30)).max(10));
    let status_room = need.min(room.saturating_sub(words).max(16));
    let tail = if chars(&status) + 4 <= status_room {
        format!("  [{status}]")
    } else {
        format!(
            "  [{}…]",
            take(&status, status_room.saturating_sub(5)).trim_end()
        )
    };
    let left = room.saturating_sub(chars(&tail)).max(10);
    format!(
        "{head}{}{tail}",
        if chars(&said) > left {
            format!("{}…", take(&said, left - 1))
        } else {
            said
        }
    )
}

/// What marking a note said, in words: feedback_done answers JSON (how it stands, what changed, a warning).
pub fn said_line(said: &str) -> String {
    let Ok(value @ J::Obj(_)) = J::parse(said) else {
        return said.to_owned();
    };
    let changed: Vec<String> = value.get("changed").arr().iter().map(J::cell).collect();
    let changed = if changed.is_empty() {
        String::new()
    } else {
        format!(" (changed: {})", changed.join(", "))
    };
    let mut lines = vec![format!(
        "{}: {}{changed}",
        value.get("note").str().unwrap_or("the note"),
        value.get("status").str().unwrap_or("done")
    )];
    lines.extend(
        ["warning", "check", "teach"]
            .iter()
            .filter_map(|key| value.get(key).str().map(str::to_owned)),
    );
    lines.join("\n")
}

/// `done|unfixed|answer` on a script's review note (#209).
async fn mark_script_note(
    client: &Client,
    script: &str,
    action: &str,
    note: &str,
    words: &[String],
    given: &Flags,
) -> Res<()> {
    let mut body = obj! { "note" => note, "action" => action, "words" => words.join(" ") };
    if given.has("replace") {
        body.set("replace", J::Bool(true));
    }
    let answer = client
        .api(
            "POST",
            &format!("/api/host/scripts/{}/feedback", encode(script)),
            Some(&body),
        )
        .await?;
    if given.json {
        out(&answer.pretty());
    } else {
        out(&said_line(&answer.pretty()));
    }
    Ok(())
}

fn width() -> usize {
    terminal_columns(libc::STDOUT_FILENO).unwrap_or(120)
}

/// `edit feedback …`.
pub async fn run(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse_with(args, crate::wait::VALUED);
    if given.want_help() {
        out(USAGE);
        return Ok(());
    }
    let Some((first, rest)) = given.rest.split_first() else {
        return Err(Fail::new(USAGE));
    };
    let action = match first.as_str() {
        "done" => Some(("feedback_done", "summary")),
        "unfixed" => Some(("feedback_unfixed", "reason")),
        "answer" => Some(("feedback_answer", "answer")),
        _ => None,
    };
    if let Some((tool, key)) = action {
        given.check(&["project", "script", "replace"], USAGE)?;
        let Some((note, words)) = rest.split_first().filter(|(_, words)| !words.is_empty()) else {
            return Err(Fail::new(format!(
                "usage: edit feedback {first} <note> \"<{key}>\" [--project <p> | --script <s>]"
            )));
        };
        if let Some(script) = given.get("script") {
            let script = client.resolve_script(&script).await?;
            return mark_script_note(client, script.get("id").text(), first, note, words, &given)
                .await;
        }
        let (project, id) = match given.get("project") {
            Some(scope) => (client.resolve_project(&scope).await?.id, note.clone()),
            None if note.starts_with("app:") => {
                return Err(Fail::new(
                    "a note of the team's own in Edit needs its project: --project <p>",
                ))
            }
            None => {
                let found = client
                    .api(
                        "GET",
                        &format!("/api/host/note-project?note={}", encode(note)),
                        None,
                    )
                    .await?;
                if let Some(script) = found.get("script").str() {
                    let note = found.get("note").text();
                    return mark_script_note(client, script, first, note, words, &given).await;
                }
                (found.get("id").cell(), found.get("note").cell())
            }
        };
        let mut body = obj! { "project_id" => project.as_str(), "note" => id.as_str() };
        body.set(key, J::from(words.join(" ")));
        if given.has("replace") {
            body.set("replace", J::Bool(true));
        }
        let parts = call_tool(client, tool, body, Some(&project)).await?;
        let said = parts
            .iter()
            .map(|part| part.get("text").cell())
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned();
        if given.json {
            out(&obj! { "note" => id.as_str(), "project" => project.as_str(), "said" => said.as_str() }.pretty());
        } else {
            let line = said_line(&said);
            out(if line.is_empty() { "done" } else { &line });
        }
        return Ok(());
    }
    given.check(
        &[
            "wait", "idle", "open", "timeout", "since", "notify", "then", "detach",
        ],
        USAGE,
    )?;
    if !rest.is_empty() {
        return Err(Fail::new(USAGE));
    }
    // Shorthand for `edit wait feedback <id|link> [--idle 30m] …`: waits until feedback arrives and settles quiet.
    if given.has("wait") {
        let forward: Vec<String> = std::iter::once("feedback".to_owned())
            .chain(args.iter().filter(|one| *one != "--wait").cloned())
            .collect();
        return crate::wait::run(client, "wait", &forward).await;
    }
    // A script's review link or id: the script's review notes (#50).
    if let Ok(found) = client.resolve_script(first).await {
        if is_review_link(first) || found.get("editProject").is_null() {
            let answer = client
                .api(
                    "GET",
                    &format!(
                        "/api/host/scripts/{}/feedback",
                        encode(found.get("id").text())
                    ),
                    None,
                )
                .await?;
            let script = answer.get("script");
            let notes = answer.get("notes").arr();
            if given.json {
                out(&obj! { "script" => script.get("id").clone(), "title" => script.get("title").clone(), "editProject" => script.get("editProject").clone(), "notes" => J::Arr(notes.to_vec()) }.pretty());
                return Ok(());
            }
            let project = script.get("editProject");
            let linked = if project.is_null() {
                " · no edit yet (edit new starts one)".to_owned()
            } else {
                format!(" · edit: {}", project.get("short").text())
            };
            let (title, short) = (script.get("title").text(), script.get("short").text());
            if notes.is_empty() {
                out(&format!("{title} ({short}, script{linked}): no notes"));
                return Ok(());
            }
            let open = notes
                .iter()
                .filter(|note| note.get("status").str() != Some("done"))
                .count();
            out(&format!(
                "{title} ({short}, script{linked}): {} note{}, {open} open",
                notes.len(),
                if notes.len() == 1 { "" } else { "s" }
            ));
            let room = width();
            for note in notes {
                out(&script_note_line(note, room));
            }
            return Ok(());
        }
    }
    let found = client.resolve_project(first).await?;
    let answer = client
        .api(
            "GET",
            &format!("/api/host/projects/{}/feedback", encode(&found.id)),
            None,
        )
        .await?;
    let notes = answer.get("notes").arr();
    if given.json {
        out(&obj! { "project" => found.id.as_str(), "notes" => J::Arr(notes.to_vec()) }.pretty());
        return Ok(());
    }
    if notes.is_empty() {
        out(&format!("{} ({}): no notes", found.name, found.short));
        return Ok(());
    }
    let open = notes.iter().filter(|note| is_open(note)).count();
    out(&format!(
        "{} ({}): {} note{}, {open} open",
        found.name,
        found.short,
        notes.len(),
        if notes.len() == 1 { "" } else { "s" }
    ));
    let room = width();
    for note in notes {
        out(&note_line(note, room));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_lines_keep_the_words() {
        let note = obj! { "id" => "0123456789abcdef", "on" => "review", "at" => 74, "clip" => J::Null, "author" => "Marc", "text" => "cut the pause here", "status" => "left open: the footage there is the only angle we have of it", "replies" => J::Arr(Vec::new()) };
        let line = note_line(&note, 80);
        assert!(
            line.starts_with(" 1:14  0123456789  Marc: cut the pause here  [left open"),
            "{line}"
        );
        assert!(chars(&line) <= 80, "{line}");
        assert_eq!(clock(3725.0), "1:02:05");
        assert_eq!(
            said_line(r#"{"note":"n1","status":"fixed","changed":["c1"],"warning":"careful"}"#),
            "n1: fixed (changed: c1)\ncareful"
        );
        assert_eq!(said_line("plain"), "plain");
    }
}
