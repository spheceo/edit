//! `edit chat`, `edit lessons`, `edit channels`, `edit channel` and `edit remember` (cli_teaching.ts, #42): what a
//! project's agent was told and what its channel is taught, read from a shell without opening anything (the
//! server's side is teaching_read.ts). Only `remember`, `lessons add` and a channel's watermark change anything.
//!
//!   chat <id|link> [--user] [--teaching] [--since 7d] [--last | -n N]
//!   lessons <channel|project> [<name>]
//!   lessons check <project> [--since 7d] | lessons check --channel <name|key> | lessons check <channel>
//!   lessons add "<lesson>" --channel <name|key> [--name <slug>] [--note "…"] [--reason "…"] [--for group|channel]
//!   lessons waiting
//!   lessons export [<channel> …] [-o <file.zip>]
//!   channels
//!   channel <name|key> [--open]
//!   channel <name|key> watermark <file> | preview | clear | --opacity … (its look)
//!   remember <project> <name> "<lesson>" | --old "<words>" --new "<words>"  --reason "<their words>" [--dry-run]
//!
//! On a terminal each row is a line cut to its width; piped, lines are whole. `--json` gives the server's answer.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::client::Client;
use crate::commands::host::open_page;
use crate::commands::make::{parse_time, At};
use crate::commands::tool::call_tool;
use crate::flags::Flags;
use crate::json::J;
use crate::short_id::encode;
use crate::table::{clip, table, table_fit, width, Fit, ANY};
use crate::words::{ago, ago_of, duration, now_ms, to_fixed};
use crate::{err, obj, out, Fail, Res};

const CHAT_USAGE: &str =
    "usage: edit chat <project|link> [--user] [--teaching] [--since 7d] [--last | -n N] [--json]";
const LESSONS_USAGE: &str = "usage: edit lessons <channel|project> [<name>] [--json]
       edit lessons check <project> [--since 7d] [--json]
       edit lessons check --channel <name|key> [--json]
       edit lessons add \"<lesson>\" --channel <name|key> [--name <slug>] [--note \"…\"] [--reason \"…\"] [--for group|channel] [--json]
       edit lessons waiting [--json]
       edit lessons export [<channel> …] [-o <file.zip>] [--json]";
const CHANNELS_USAGE: &str = "usage: edit channels [--json]";
const CHANNEL_USAGE: &str = "usage: edit channel <name|key> [--open] [--json]
       edit channel <name|key> watermark <file> [--opacity 0.02..1] [--size 0.03..0.5] [--speed 0..0.5] [--still|--moving] [--reset-look] [--preview] [--project <id>] [--at <time>] [-o <file>] [--open] [--json]
       edit channel <name|key> watermark preview [--file <path>] [--project <id>] [--at <time>] [--opacity …] [--size …] [--speed …] [--still|--moving] [-o <file>] [--max-size <px>] [--open] [--json]
       edit channel <name|key> watermark --opacity <n> [--size <n>] [--speed <n>] [--still|--moving] [--reset-look] [--preview] [--open] [--json]
       edit channel <name|key> watermark clear [--json]";
const REMEMBER_USAGE: &str = "usage: edit remember <project> <name> \"<lesson>\" --reason \"<what the person said>\" [--note \"<when to read it>\"] [--for group|channel] [--settled \"<their answer>\"] [--dry-run] [--json]
       edit remember <project> <name> --old \"<its words now>\" --new \"<what they become>\" --reason \"…\" [--dry-run] [--json]";

/// A channel's watermark look when it sets none, and what a teacher may set (@edit/types/watermark).
const HOUSE_LOOK: (f64, f64, f64, bool) = (0.1, 0.14, 0.04, true);
const LOOK_RANGE: [(&str, f64, f64); 3] = [
    ("opacity", 0.02, 1.0),
    ("size", 0.03, 0.5),
    ("speed", 0.0, 0.5),
];

/// `edit chat|lessons|channels|channel|remember …`.
pub async fn run(client: &Client, command: &str, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if given.want_help() {
        out(match command {
            "chat" => CHAT_USAGE,
            "lessons" => LESSONS_USAGE,
            "remember" => REMEMBER_USAGE,
            _ => CHANNEL_USAGE,
        });
        return Ok(());
    }
    match command {
        "remember" => {
            given.check(
                &["reason", "note", "for", "settled", "old", "new", "dry-run"],
                REMEMBER_USAGE,
            )?;
            remember(client, &given).await
        }
        "chat" => {
            given.check(&["user", "teaching", "since", "last", "n"], CHAT_USAGE)?;
            chat(client, &given).await
        }
        "channels" => {
            given.check(&[], CHANNELS_USAGE)?;
            let list = channels(client).await?;
            print(&given, &J::Arr(list.clone()), || {
                channels_table(&list, width())
            });
            Ok(())
        }
        "lessons" => match given.rest.first().map(String::as_str) {
            Some("check") => {
                given.check(&["since", "channel"], LESSONS_USAGE)?;
                check(client, &given).await
            }
            Some("add") => {
                given.check(&["channel", "name", "note", "reason", "for"], LESSONS_USAGE)?;
                add_lesson(client, &given).await
            }
            Some("waiting") => {
                given.check(&[], LESSONS_USAGE)?;
                waiting(client, &given).await
            }
            Some("export") => {
                given.check(&["o", "out"], LESSONS_USAGE)?;
                export(client, &given).await
            }
            _ => {
                given.check(&[], LESSONS_USAGE)?;
                lessons(client, &given).await
            }
        },
        _ if given.rest.get(1).map(String::as_str) == Some("watermark") => {
            given.check(
                &[
                    "opacity",
                    "size",
                    "speed",
                    "still",
                    "moving",
                    "reset-look",
                    "preview",
                    "file",
                    "project",
                    "at",
                    "o",
                    "out",
                    "max-size",
                    "open",
                ],
                CHANNEL_USAGE,
            )?;
            channel_watermark(client, &given).await
        }
        _ => {
            given.check(&["open"], CHANNEL_USAGE)?;
            channel(client, &given).await
        }
    }
}

fn print(given: &Flags, value: &J, words: impl FnOnce() -> String) {
    out(&if given.json { value.pretty() } else { words() });
}

/// `--since 7d` as the time it means (ms), 0 when not given.
fn since_of(given: &Flags) -> Res<f64> {
    match given.get("since") {
        None => Ok(0.0),
        Some(text) => duration(&text)
            .map(|back| now_ms() - back)
            .ok_or_else(|| Fail::new(format!("--since {text}: say it as 7d, 36h or 90m"))),
    }
}

/// "11-26 14:03", in this machine's time.
pub fn when(ms: f64) -> String {
    let seconds = (ms / 1000.0).floor() as libc::time_t;
    // SAFETY: localtime_r only writes the `tm` it's given, which lives for the call.
    let local = unsafe {
        let mut local: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&seconds, &mut local).is_null() {
            return String::new();
        }
        local
    };
    format!(
        "{:02}-{:02} {:02}:{:02}",
        local.tm_mon + 1,
        local.tm_mday,
        local.tm_hour,
        local.tm_min
    )
}

fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ---------------------------------------------------------------- edit chat

/// The messages `--last` and `-n` keep (#97): the agent's latest message alone, or the last `n`; all without either.
pub fn last_of(messages: &[J], last: bool, n: Option<usize>) -> Vec<J> {
    if last {
        return messages
            .iter()
            .rev()
            .find(|one| one.get("who").str() == Some("agent"))
            .cloned()
            .into_iter()
            .collect();
    }
    match n {
        None => messages.to_vec(),
        Some(n) => messages
            .get(messages.len().saturating_sub(n)..)
            .unwrap_or(&[])
            .to_vec(),
    }
}

/// The conversation, a message a paragraph: on a terminal the agent's answers cut to a line, the person's whole.
pub fn talk_text(messages: &[J], room: usize) -> String {
    messages
        .iter()
        .map(|one| {
            let count = one.get("tools").num().unwrap_or(0.0);
            let tools = if count > 0.0 {
                format!(
                    "  ({} tool call{})\n",
                    J::number_text(count),
                    if count == 1.0 { "" } else { "s" }
                )
            } else {
                String::new()
            };
            let who = match one.get("who").text() {
                "person" => "Person",
                "agent" => "Agent",
                _ => "Edit",
            };
            let head = format!("{}  {who}: ", when(one.get("at").num().unwrap_or(0.0)));
            let said = one.get("text").text();
            let text = if one.get("who").str() == Some("agent") && room != ANY {
                let joined = said
                    .split('\n')
                    .map(str::trim)
                    .collect::<Vec<_>>()
                    .join(" ");
                clip(&joined, room.saturating_sub(head.chars().count()).max(20))
            } else {
                said.to_owned()
            };
            format!("{tools}{head}{text}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The teaching calls, one a line: when, the tool, what of, what it answered, what it did, the person's words.
pub fn calls_text(calls: &[J], room: usize) -> String {
    if calls.is_empty() {
        return "No teaching calls".to_owned();
    }
    let rows: Vec<J> = calls
        .iter()
        .map(|call| {
            let first = call.get("result").text().split('\n').find(|line| !line.trim().is_empty()).unwrap_or("").trim().to_owned();
            let answer = format!("{}{}{}", call.get("status").text(), if call.get("in_batch").is_true() { " (batch)" } else { "" }, if first.is_empty() { String::new() } else { format!(": {first}") });
            let quote = call.get("quote").str().map(|quote| format!("\"{quote}\"")).unwrap_or_default();
            obj! { "when" => when(call.get("at").num().unwrap_or(0.0)), "tool" => call.get("tool").clone(), "of" => call.get("name").clone(), "answer" => answer, "what" => call.get("what").clone(), "quote" => quote }
        })
        .collect();
    table_fit(
        &rows,
        &["when", "tool", "of", "answer", "what", "quote"],
        Fit {
            fit: &["quote", "what", "answer", "of"],
            room,
            drop: &[],
            middle: &[],
        },
    )
}

async fn chat(client: &Client, given: &Flags) -> Res<()> {
    let Some(query) = given.rest.first() else {
        return Err(Fail::new(CHAT_USAGE));
    };
    let last = given.has("last");
    let count = given.get("n");
    if count.as_ref().is_some_and(|count| {
        count.is_empty() || count.starts_with('0') || !count.bytes().all(|one| one.is_ascii_digit())
    }) {
        return Err(Fail::new("-n is how many of the last messages: a number"));
    }
    if last && (count.is_some() || given.has("user")) {
        return Err(Fail::new(
            "--last is the agent's latest message: it goes without -n and --user",
        ));
    }
    let found = client.resolve_project(query).await?;
    let since = since_of(given)?;
    let views: Vec<&str> = [
        given.has("user").then_some("user"),
        given.has("teaching").then_some("teaching"),
    ]
    .into_iter()
    .flatten()
    .collect();
    let view = if views.is_empty() {
        "talk".to_owned()
    } else {
        views.join(",")
    };
    let path = format!(
        "/api/host/projects/{}/chat?view={view}{}",
        encode(&found.id),
        if since > 0.0 {
            format!("&since={}", J::number_text(since.floor()))
        } else {
            String::new()
        }
    );
    let mut answer = client.api("GET", &path, None).await?;
    let n = count.as_ref().and_then(|count| count.parse::<usize>().ok());
    if answer.has("messages") {
        let kept = last_of(answer.get("messages").arr(), last, n);
        answer.set("messages", J::Arr(kept));
    }
    print(given, &answer, || {
        let project = answer.get("project");
        let from = if answer.get("from").str() == Some("cloud") {
            "the cloud's copy (not on this machine)"
        } else {
            "this machine"
        };
        let saved = answer
            .get("saved_ms")
            .num()
            .map(|saved| format!(", saved {} ago", ago(Some(saved))))
            .unwrap_or_default();
        let mut lines = vec![format!(
            "{} · {} · its agent's chat from {from}{saved}",
            project.get("name").text(),
            project.get("short").text()
        )];
        if answer.has("messages") {
            let messages = answer.get("messages").arr();
            let person = messages
                .iter()
                .filter(|one| one.get("who").str() == Some("person"))
                .count();
            if last {
                lines.push(String::new());
                lines.push(if messages.is_empty() {
                    "No message from its agent".to_owned()
                } else {
                    talk_text(messages, ANY)
                });
            } else {
                lines.push(if messages.is_empty() {
                    "No messages".to_owned()
                } else {
                    format!(
                        "{person} from the person{}{}",
                        if view == "talk" {
                            format!(", {} others", messages.len() - person)
                        } else {
                            String::new()
                        },
                        if count.is_some() {
                            format!(" (the last {})", messages.len())
                        } else {
                            String::new()
                        }
                    )
                });
                lines.push(String::new());
                lines.push(talk_text(messages, width()));
            }
        }
        if answer.has("calls") {
            if answer.has("messages") {
                lines.push(String::new());
            }
            let calls = answer.get("calls").arr();
            lines.push(format!("Teaching calls ({}):", calls.len()));
            lines.push(calls_text(calls, width()));
        }
        lines.join("\n")
    });
    Ok(())
}

// ---------------------------------------------------------------- edit lessons

fn names_of(one: &J) -> Vec<String> {
    ["key", "title", "handle", "label"]
        .iter()
        .map(|key| one.get(key).text().to_lowercase())
        .map(|name| name.strip_prefix('@').map(str::to_owned).unwrap_or(name))
        .filter(|name| !name.is_empty())
        .collect()
}

/// The channels `query` names: by key, title, handle or label exactly; else whose name starts with it or has it (3+).
pub fn match_channel(query: &str, list: &[J]) -> Vec<J> {
    let lower = query.trim().to_lowercase();
    let want = lower.strip_prefix('@').unwrap_or(&lower);
    let exact: Vec<J> = list
        .iter()
        .filter(|one| names_of(one).iter().any(|name| name == want))
        .cloned()
        .collect();
    if !exact.is_empty() || want.chars().count() < 3 {
        return exact;
    }
    let starts: Vec<J> = list
        .iter()
        .filter(|one| names_of(one).iter().any(|name| name.starts_with(want)))
        .cloned()
        .collect();
    if !starts.is_empty() {
        return starts;
    }
    list.iter()
        .filter(|one| names_of(one).iter().any(|name| name.contains(want)))
        .cloned()
        .collect()
}

async fn channels(client: &Client) -> Res<Vec<J>> {
    Ok(client
        .api("GET", "/api/channels", None)
        .await?
        .get("channels")
        .arr()
        .to_vec())
}

/// The one channel `query` names, or a refusal listing the ones it could be.
fn one_channel(query: &str, list: &[J]) -> Res<Option<J>> {
    let found = match_channel(query, list);
    if found.len() <= 1 {
        return Ok(found.into_iter().next());
    }
    let rows: Vec<J> = found
        .iter()
        .map(|one| obj! { "key" => one.get("key").clone(), "name" => one.get("title").clone() })
        .collect();
    Err(Fail::new(format!(
        "\"{query}\" could be {} channels:\n{}",
        found.len(),
        table(&rows, &["key", "name"])
    )))
}

/// A project as `edit lessons` names it.
struct Named {
    id: String,
    short: String,
    name: String,
}

/// A channel named, else a project's channel (its pending draft asked with it).
async fn channel_or_project(client: &Client, query: &str) -> Res<(String, Option<Named>)> {
    let list = channels(client).await?;
    let lower = query.trim().to_lowercase();
    let want = lower.strip_prefix('@').unwrap_or(&lower).to_owned();
    let exact: Vec<J> = match_channel(query, &list)
        .into_iter()
        .filter(|one| names_of(one).contains(&want))
        .collect();
    if let [one] = exact.as_slice() {
        return Ok((one.get("key").cell(), None));
    }
    if let Ok(project) = client.resolve_project(query).await {
        let listed = client.api("GET", "/api/host/projects", None).await?;
        let channel = listed
            .get("projects")
            .arr()
            .iter()
            .find(|one| one.get("id").str() == Some(project.id.as_str()))
            .and_then(|one| one.get("channel").str())
            .map(str::to_owned);
        let Some(channel) = channel else {
            return Err(Fail::new(format!("{} ({}) isn't a channel's project: nothing is taught to it but Edit's own workings", project.name, project.short)));
        };
        return Ok((
            channel,
            Some(Named {
                id: project.id,
                short: project.short,
                name: project.name,
            }),
        ));
    }
    match one_channel(query, &list)? {
        Some(found) => Ok((found.get("key").cell(), None)),
        None => Err(Fail::new(format!(
            "no channel or project matches \"{query}\" (edit projects lists projects)"
        ))),
    }
}

fn version(one: &J) -> String {
    let (version, latest) = (one.get("version").cell(), one.get("latest").cell());
    format!(
        "v{version}{}",
        if latest != version {
            format!(" of {latest}")
        } else {
            String::new()
        }
    )
}

fn state(one: &J) -> String {
    let obsolete: Vec<String> = one
        .get("obsolete_tools")
        .arr()
        .iter()
        .map(J::cell)
        .collect();
    if one.get("archived").is_true() {
        "put away".to_owned()
    } else if one.get("dormant").is_true() {
        "dormant (obsolete removal)".to_owned()
    } else if !obsolete.is_empty() {
        format!("obsolete tools: {}", obsolete.join(", "))
    } else if one.get("shadowed").is_true() {
        "overridden".to_owned()
    } else {
        String::new()
    }
}

fn changed(one: &J) -> String {
    format!(
        "{}{}",
        ago_of(one.get("changed_ms")),
        one.get("changed_by")
            .str()
            .map(|by| format!(" {by}"))
            .unwrap_or_default()
    )
}

/// What a channel is taught, as tables: lessons, effects and sounds, then the draft.
pub fn taught_text(taught: &J, project: Option<(&str, &str)>, room: usize) -> String {
    let channel = taught.get("channel");
    let group = taught.get("group");
    let others: Vec<String> = group
        .get("channels")
        .arr()
        .iter()
        .filter(|one| one.get("key").str() != channel.get("key").str())
        .map(|one| one.get("title").cell())
        .collect();
    let handle = channel
        .get("handle")
        .str()
        .filter(|handle| !handle.is_empty())
        .map(|handle| format!(" (@{handle})"))
        .unwrap_or_default();
    let grouped = if group.is_null() {
        "In no group: everything here is its own".to_owned()
    } else {
        format!("In a group with {} ({}): \"group\" is taught to all of them, \"channel\" to this one alone, and wins by name", if others.is_empty() { "no other channel".to_owned() } else { others.join(", ") }, group.get("key").text())
    };
    let mut lines = vec![
        clip(
            &format!(
                "{}{handle} · {}",
                channel.get("title").text(),
                channel.get("key").text()
            ),
            room,
        ),
        clip(&grouped, room),
    ];
    let active = |items: &[J]| {
        let away = items
            .iter()
            .filter(|one| one.get("archived").is_true())
            .count();
        format!(
            "{}{}",
            items.len() - away,
            if away > 0 {
                format!(", {away} put away")
            } else {
                String::new()
            }
        )
    };
    let lessons = taught.get("lessons").arr();
    let rows: Vec<J> = lessons
        .iter()
        .map(|one| {
            let says = match one.get("note").str() {
                Some(note) => format!("(a part, read when: {note})"),
                None => flat(one.get("text").text()),
            };
            obj! { "name" => one.get("name").clone(), "lane" => one.get("lane").clone(), "from" => one.get("scope").clone(), "v" => version(one), "changed" => changed(one), "state" => state(one), "says" => says }
        })
        .collect();
    lines.push(String::new());
    lines.push(format!("Lessons ({})", active(lessons)));
    lines.push(if rows.is_empty() {
        "None".to_owned()
    } else {
        table_fit(
            &rows,
            &["name", "lane", "from", "v", "changed", "state", "says"],
            Fit {
                fit: &["says", "changed", "name"],
                room,
                drop: &[],
                middle: &[],
            },
        )
    });
    let effects = taught.get("effects").arr();
    let pieces: Vec<J> = effects
        .iter()
        .map(|one| obj! { "name" => one.get("name").clone(), "kind" => one.get("kind").clone(), "lane" => one.get("lane").clone(), "from" => one.get("scope").clone(), "v" => version(one), "changed" => changed(one), "state" => state(one), "use when" => one.get("note").str().unwrap_or("") })
        .collect();
    lines.push(String::new());
    lines.push(format!("Effects and sounds ({})", active(effects)));
    lines.push(if pieces.is_empty() {
        "None".to_owned()
    } else {
        table_fit(
            &pieces,
            &[
                "name", "kind", "lane", "from", "v", "changed", "state", "use when",
            ],
            Fit {
                fit: &["use when", "changed", "name"],
                room,
                drop: &[],
                middle: &[],
            },
        )
    });
    let draft = taught.get("draft");
    if let (false, Some((short, name))) = (draft.is_null(), project) {
        let items = draft.get("items").arr();
        lines.push(String::new());
        lines.push(clip(
            &format!(
                "{name}'s teaching draft ({short}){}",
                if items.is_empty() {
                    ": empty".to_owned()
                } else {
                    format!(", saved {} ago", ago_of(draft.get("saved_ms")))
                }
            ),
            room,
        ));
        if !items.is_empty() {
            let rows: Vec<J> = items
                .iter()
                .map(|one| {
                    let lesson = one.get("type").str() == Some("lesson");
                    let question = one.get("question");
                    let asked = if !question.is_null() {
                        format!("{}: {}", when(question.get("at").num().unwrap_or(0.0)), question.get("text").text())
                    } else if one.get("asked").is_true() {
                        "asked".to_owned()
                    } else {
                        "not asked".to_owned()
                    };
                    let answer = if question.is_null() { String::new() } else { question.get("answer").str().unwrap_or("none yet").to_owned() };
                    obj! {
                        "name" => one.get("name").clone(),
                        "what" => if lesson { format!("lesson [{}]", one.get("lane").str().unwrap_or("edit")) } else { one.get("kind").str().unwrap_or("effect").to_owned() },
                        "asked" => asked, "answer" => answer,
                        "says" => if lesson { one.get("text").cell() } else { one.get("note").cell() },
                    }
                })
                .collect();
            lines.push(table_fit(
                &rows,
                &["name", "what", "asked", "answer", "says"],
                Fit {
                    fit: &["says", "asked", "answer", "name"],
                    room,
                    drop: &[],
                    middle: &[],
                },
            ));
        }
    }
    lines.join("\n")
}

fn kept_in(one: &J) -> String {
    let made = one.get("changed_in");
    if made.is_null() {
        String::new()
    } else {
        format!(
            " in {} ({})",
            made.get("name").text(),
            made.get("id").text()
        )
    }
}

fn changed_line(one: &J) -> String {
    let at = one.get("changed_ms").num().unwrap_or(0.0);
    format!(
        "Last changed {} ago ({}){}{}",
        ago(Some(at)),
        when(at),
        one.get("changed_by")
            .str()
            .map(|by| format!(" by {by}"))
            .unwrap_or_default(),
        kept_in(one)
    )
}

fn head_line(one: &J) -> String {
    let state = state(one);
    format!(
        "{} · {} lane · the {}'s {} · {}{}",
        one.get("name").text(),
        one.get("lane").text(),
        one.get("scope").text(),
        one.get("kind").text(),
        version(one),
        if state.is_empty() {
            String::new()
        } else {
            format!(" · {state}")
        }
    )
}

/// One lesson whole: where it's kept, its version and last change, the words it was kept with, its text.
pub fn lesson_text(lesson: &J) -> String {
    let mut lines = vec![head_line(lesson), changed_line(lesson)];
    if lesson.get("dormant").is_true() {
        lines.push(
            "Dormant: not loaded into agent turns (references the removed old removal system)."
                .to_owned(),
        );
    }
    let obsolete: Vec<String> = lesson
        .get("obsolete_tools")
        .arr()
        .iter()
        .map(J::cell)
        .collect();
    if !obsolete.is_empty() {
        lines.push(format!(
            "Warning: references removed tools ({}) — update or put away.",
            obsolete.join(", ")
        ));
    }
    if let Some(note) = lesson.get("note").str() {
        lines.push(format!("Read when: {note}"));
    }
    if let Some(reason) = lesson.get("reason").str() {
        lines.push(format!("Kept with: {reason}"));
    }
    lines.push(String::new());
    lines.push(
        lesson
            .get("text")
            .str()
            .unwrap_or("(its words couldn't be read)")
            .to_owned(),
    );
    lines.join("\n")
}

fn piece_text(piece: &J) -> String {
    let mut lines = vec![head_line(piece), changed_line(piece)];
    for (key, label) in [
        ("category", "Category"),
        ("note", "Use when"),
        ("brief", "To change it"),
    ] {
        if let Some(value) = piece.get(key).str() {
            lines.push(format!("{label}: {value}"));
        }
    }
    lines.join("\n")
}

async fn lessons(client: &Client, given: &Flags) -> Res<()> {
    let Some(query) = given.rest.first() else {
        return Err(Fail::new(
            "usage: edit lessons <channel|project> [<name>], or edit lessons check <project>",
        ));
    };
    let (channel, project) = channel_or_project(client, query).await?;
    let path = format!(
        "/api/host/lessons/{}{}",
        encode(&channel),
        project
            .as_ref()
            .map(|project| format!("?project={}", encode(&project.id)))
            .unwrap_or_default()
    );
    let taught = client.api("GET", &path, None).await?;
    let Some(name) = given.rest.get(1) else {
        print(given, &taught, || {
            taught_text(
                &taught,
                project
                    .as_ref()
                    .map(|one| (one.short.as_str(), one.name.as_str())),
                width(),
            )
        });
        return Ok(());
    };
    let want = name.to_lowercase();
    let pick = |test: &dyn Fn(&str) -> bool| -> (Vec<J>, Vec<J>) {
        let of = |key: &str| {
            taught
                .get(key)
                .arr()
                .iter()
                .filter(|one| test(&one.get("name").text().to_lowercase()))
                .cloned()
                .collect::<Vec<_>>()
        };
        (of("lessons"), of("effects"))
    };
    let mut found = pick(&|one| one == want);
    if found.0.is_empty() && found.1.is_empty() {
        found = pick(&|one| one.starts_with(&want));
    }
    if found.0.is_empty() && found.1.is_empty() {
        return Err(Fail::new(format!(
            "{} has no lesson, effect or sound \"{name}\" (edit lessons {query} lists them)",
            taught.get("channel").get("title").text()
        )));
    }
    let value = obj! { "lessons" => J::Arr(found.0.clone()), "effects" => J::Arr(found.1.clone()) };
    print(given, &value, || {
        found
            .0
            .iter()
            .map(lesson_text)
            .chain(found.1.iter().map(piece_text))
            .collect::<Vec<_>>()
            .join("\n\n---\n\n")
    });
    Ok(())
}

/// The check's findings, grouped: missing, over-scoped, overriding, clashing, awaiting, then taught.
pub fn check_text(answer: &J, room: usize) -> String {
    let project = answer.get("project");
    let channel = answer.get("channel").get("title").text();
    let head = if project.is_null() {
        format!("{channel}'s edit style: its lessons' references to the library")
    } else {
        format!(
            "{} ({}) against {channel}'s edit style: its chat (read from {}), review notes and changes made outside the chat",
            project.get("name").text(),
            project.get("short").text(),
            if answer.get("from").str() == Some("cloud") { "the cloud" } else { "this machine" }
        )
    };
    let mut lines = vec![clip(&head, room)];
    let findings = answer.get("findings").arr();
    if findings.is_empty() {
        lines.push(String::new());
        lines.push(
            if project.is_null() {
                "Every effect and sound named is in the library."
            } else {
                "Nothing said there holds beyond that video."
            }
            .to_owned(),
        );
    }
    let heads = [
        ("missing", "Missing"),
        ("broader", "Broader than the person's words"),
        ("overriding", "Overriding an older lesson"),
        ("clashes", "Clashing with what's taught"),
        ("awaiting", "Awaiting a decision"),
        ("taught", "Taught"),
    ];
    for (status, label) in heads {
        let found: Vec<&J> = findings
            .iter()
            .filter(|one| one.get("status").str() == Some(status))
            .collect();
        if found.is_empty() {
            continue;
        }
        let quoted = matches!(status, "clashes" | "broader" | "overriding");
        lines.push(String::new());
        lines.push(format!("{label} ({})", found.len()));
        let rows: Vec<J> = found
            .iter()
            .map(|one| {
                let mut row = obj! { "said" => one.get("said").clone(), "instruction" => format!("\"{}\"", one.get("instruction").text()), "lesson" => one.get("lesson").clone() };
                if quoted {
                    let line = one.get("line").text();
                    row.set("its line", J::from(if line.is_empty() { String::new() } else { format!("\"{line}\"") }));
                }
                row.set("why", one.get("why").clone());
                row
            })
            .collect();
        let columns: &[&str] = if quoted {
            &["said", "instruction", "lesson", "its line", "why"]
        } else {
            &["said", "instruction", "lesson", "why"]
        };
        lines.push(table_fit(
            &rows,
            columns,
            Fit {
                fit: &["why", "its line", "instruction"],
                room,
                drop: &[],
                middle: &[],
            },
        ));
    }
    lines.join("\n")
}

async fn check(client: &Client, given: &Flags) -> Res<()> {
    let query = given.rest.get(1);
    let named = given.get("channel");
    if query.is_some() && named.is_some() {
        return Err(Fail::new(format!(
            "a project or --channel, not both\n{LESSONS_USAGE}"
        )));
    }
    let channel_check = |key: String| async move {
        let answer = client
            .api(
                "POST",
                &format!("/api/host/lessons/{}/check", encode(&key)),
                Some(&obj! {}),
            )
            .await?;
        print(given, &answer, || check_text(&answer, width()));
        Ok::<(), Fail>(())
    };
    if let Some(named) = named {
        let list = channels(client).await?;
        let Some(channel) = one_channel(&named, &list)? else {
            return Err(Fail::new(format!("no channel matches \"{named}\"")));
        };
        return channel_check(channel.get("key").cell()).await;
    }
    let Some(query) = query else {
        return Err(Fail::new(LESSONS_USAGE));
    };
    let (channel, project) = channel_or_project(client, query).await?;
    let Some(project) = project else {
        return channel_check(channel).await;
    };
    let since = since_of(given)?;
    if crate::table::terminal_columns(libc::STDERR_FILENO).is_some() {
        err(&format!("edit: asking Claude to check {}'s chat and review notes against its channel's teaching (a minute or two)…", project.name));
    }
    let body = if since > 0.0 {
        obj! { "since" => since.floor() }
    } else {
        obj! {}
    };
    let answer = client
        .api(
            "POST",
            &format!("/api/host/projects/{}/lessons/check", encode(&project.id)),
            Some(&body),
        )
        .await?;
    print(given, &answer, || check_text(&answer, width()));
    Ok(())
}

/// `edit lessons add "<lesson>" --channel X` (#188).
async fn add_lesson(client: &Client, given: &Flags) -> Res<()> {
    let text = given
        .rest
        .get(1..)
        .unwrap_or(&[])
        .join(" ")
        .trim()
        .to_owned();
    let Some(named) = given.get("channel").filter(|_| !text.is_empty()) else {
        return Err(Fail::new(LESSONS_USAGE));
    };
    let list = channels(client).await?;
    let Some(channel) = one_channel(&named, &list)? else {
        return Err(Fail::new(format!("no channel matches \"{named}\"")));
    };
    let mut body = obj! { "text" => text };
    for key in ["name", "note", "reason", "for"] {
        if let Some(value) = given.get(key) {
            body.set(key, J::from(value));
        }
    }
    let answer = client
        .api(
            "POST",
            &format!("/api/host/lessons/{}", encode(channel.get("key").text())),
            Some(&body),
        )
        .await?;
    print(given, &answer, || answer.get("said").cell());
    Ok(())
}

/// The longest an export may take: every channel's effects, and Edit's code, are downloaded for it.
const EXPORT_WAIT: std::time::Duration = std::time::Duration::from_secs(1800);

/// `edit lessons export [<channel> …] [-o <file.zip>]`: what the channels are taught (every one's when none is named),
/// their effects and Edit's code as one zip for an agent outside Edit, in Downloads or where `-o` says.
/// What was asked for on several videos and goes against a lesson, so somebody has to say which holds.
async fn waiting(client: &Client, given: &Flags) -> Res<()> {
    let answer = client.api("GET", "/api/host/lessons/waiting", None).await?;
    print(given, &answer, || waiting_text(&answer));
    Ok(())
}

fn waiting_text(answer: &J) -> String {
    let lines: Vec<String> = answer
        .get("waiting")
        .arr()
        .iter()
        .map(|one| {
            format!(
                "{}: {} [{}], asked for again on \"{}\" ({})\n  {}\n  They said: \"{}\"\n  Against:\n  {}",
                one.get("channel").text(),
                one.get("name").text(),
                one.get("lane").text(),
                one.get("video").text(),
                one.get("project").text(),
                one.get("text").text(),
                one.get("said").text(),
                one.get("against").text().replace('\n', "\n  ")
            )
        })
        .collect();
    if lines.is_empty() {
        return "Nothing waits: no ask that came back goes against a lesson.".to_owned();
    }
    lines.join("\n\n")
}

async fn export(client: &Client, given: &Flags) -> Res<()> {
    let to = given.get("o").or_else(|| given.get("out"));
    if to.is_some() && client.remote() {
        return Err(Fail::new(
            "-o is for the Edit on this computer: another one's export stays in its own Downloads",
        ));
    }
    let named = given.rest.get(1..).unwrap_or(&[]);
    let mut body = obj! {};
    if !named.is_empty() {
        let list = channels(client).await?;
        let mut keys = Vec::new();
        for name in named {
            let Some(channel) = one_channel(name, &list)? else {
                return Err(Fail::new(format!("no channel matches \"{name}\"")));
            };
            keys.push(J::from(channel.get("key").text()));
        }
        body.set("channels", J::Arr(keys));
    }
    if !given.json {
        err("edit: putting the lessons, effects and code together (a minute or two)…");
    }
    let mut answer = client
        .api_wait("POST", "/api/lessons/export", Some(&body), EXPORT_WAIT)
        .await?;
    if let Some(to) = to {
        let from = PathBuf::from(answer.get("path").text());
        let to = std::path::absolute(&to).map_err(|error| Fail::new(format!("{to}: {error}")))?;
        // Another disk's can't be renamed across.
        if std::fs::rename(&from, &to).is_err() {
            std::fs::copy(&from, &to)
                .map_err(|error| Fail::new(format!("{}: {error}", to.display())))?;
            let _ = std::fs::remove_file(&from);
        }
        answer.set("path", J::from(to.to_string_lossy().into_owned()));
    }
    print(given, &answer, || {
        let count = |key: &str| answer.get(key).cell();
        let missing: Vec<&str> = answer.get("missing").arr().iter().map(J::text).collect();
        let without = if missing.is_empty() {
            String::new()
        } else {
            format!(
                "\nLeft out, their files gone from the cloud: {}",
                missing.join(", ")
            )
        };
        format!(
            "{}\n{} MB: {} lessons, {} effects and sounds, {} asks never kept, and Edit's code ({}). Unzip it and open Claude Code or Codex in the folder.{without}",
            answer.get("path").text(),
            to_fixed(answer.get("bytes").num().unwrap_or(0.0) / 1e6, 0),
            count("lessons"),
            count("effects"),
            count("asked"),
            answer.get("code").text(),
        )
    });
    Ok(())
}

// ---------------------------------------------------------------- edit remember

/// The remember call `edit remember …` makes (its project and args), or why it can't.
pub fn remember_args(given: &Flags) -> Res<(String, J)> {
    let usage = || Fail::new(REMEMBER_USAGE);
    let [project, skill, words @ ..] = given.rest.as_slice() else {
        return Err(usage());
    };
    let Some(reason) = given
        .get("reason")
        .filter(|reason| !reason.trim().is_empty())
    else {
        return Err(usage());
    };
    let (old, next) = (given.get("old"), given.get("new"));
    if old.is_some() != next.is_some() {
        return Err(Fail::new(format!(
            "--old and --new go together\n{REMEMBER_USAGE}"
        )));
    }
    if old.is_some() && !words.is_empty() {
        return Err(Fail::new(format!(
            "a lesson's text or --old/--new, not both\n{REMEMBER_USAGE}"
        )));
    }
    let text = words.join(" ");
    if old.is_none() && text.trim().is_empty() {
        return Err(usage());
    }
    let mut args = obj! { "skill" => skill.as_str(), "reason" => reason };
    match (old, next) {
        (Some(old), Some(next)) => {
            args.set("change", J::Arr(vec![obj! { "old" => old, "new" => next }]))
        }
        _ => args.set("text", J::from(text)),
    }
    for key in ["note", "for", "settled"] {
        if let Some(value) = given.get(key) {
            args.set(key, J::from(value));
        }
    }
    if given.has("dry-run") {
        args.set("dry_run", J::Bool(true));
    }
    Ok((project.clone(), args))
}

async fn remember(client: &Client, given: &Flags) -> Res<()> {
    let (project, args) = remember_args(given)?;
    let found = client.resolve_project(&project).await?;
    let skill = args.get("skill").clone();
    let parts = call_tool(
        client,
        "remember",
        obj! { "project_id" => found.id.as_str() }.spread(&args),
        Some(&found.id),
    )
    .await?;
    let said = parts
        .iter()
        .map(|part| part.get("text").cell())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned();
    print(
        given,
        &obj! { "project" => found.id.as_str(), "skill" => skill, "said" => said.as_str() },
        || said.clone(),
    );
    Ok(())
}

// ---------------------------------------------------------------- edit channel(s)

/// A channel page's add-ons, by lane (`{ edit: [...], script: [...] }`) or a plain list (#51).
pub fn addons_text(addons: &J) -> String {
    match addons {
        J::Arr(list) if !list.is_empty() => list.iter().map(J::cell).collect::<Vec<_>>().join(", "),
        J::Obj(lanes) => {
            let parts: Vec<String> = lanes
                .iter()
                .filter(|(_, list)| !list.arr().is_empty())
                .map(|(lane, list)| {
                    format!(
                        "{lane}: {}",
                        list.arr()
                            .iter()
                            .map(J::cell)
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })
                .collect();
            if parts.is_empty() {
                "none".to_owned()
            } else {
                parts.join(" · ")
            }
        }
        _ => "none".to_owned(),
    }
}

/// A lane's teaching counted: "4 lessons, 2 effects", "nothing".
fn counted(items: &J) -> String {
    let of = |kind: &str| {
        items
            .arr()
            .iter()
            .filter(|one| one.get("kind").str() == Some(kind))
            .count()
    };
    let parts: Vec<String> = [
        (of("skill"), "lesson"),
        (of("template"), "effect"),
        (of("sound"), "sound"),
    ]
    .iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, word)| format!("{count} {word}{}", if *count == 1 { "" } else { "s" }))
    .collect();
    if parts.is_empty() {
        "nothing".to_owned()
    } else {
        parts.join(", ")
    }
}

/// `1234567` as `1,234,567`.
fn grouped(number: f64) -> String {
    let digits = J::number_text(number.trunc().abs());
    let mut out = String::new();
    for (at, one) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(one);
    }
    format!("{}{out}", if number < 0.0 { "-" } else { "" })
}

fn look_words(look: &J) -> String {
    let (opacity, size, speed, motion) = if look.is_null() {
        HOUSE_LOOK
    } else {
        (
            look.get("opacity").num().unwrap_or(0.0),
            look.get("size").num().unwrap_or(0.0),
            look.get("speed").num().unwrap_or(0.0),
            look.get("motion").is_true(),
        )
    };
    format!(
        "opacity {}%, size {}%, speed {}, {}",
        (opacity * 100.0).round(),
        (size * 100.0).round(),
        J::number_text(speed),
        if motion { "moving" } else { "still" }
    )
}

/// A channel's settings as its page has them, a setting a line.
pub fn channel_text(page: &J, names: &[(String, String)], room: usize) -> String {
    let channel = page.get("channel");
    let narration = channel.get("narration");
    let narration_words = match narration.get("kind").str() {
        _ if narration.is_null() => "not set up yet".to_owned(),
        Some("voice") => format!("{} (a voice)", narration.get("name").text()),
        _ => "the editor's own recording".to_owned(),
    };
    let style = channel.get("style").str().map_or_else(
        || {
            if narration.get("kind").str() == Some("recorded") {
                "interrogation".to_owned()
            } else {
                "bodycam".to_owned()
            }
        },
        str::to_owned,
    );
    let look = channel.get("watermarkLook");
    let watermark = if !channel.get("watermarkUpload").is_null() {
        format!(
            "uploaded on its page ({})",
            channel.get("watermarkUpload").get("ext").text()
        )
    } else if let Some(file) = channel
        .get("watermark")
        .str()
        .filter(|file| !file.is_empty())
    {
        format!("from the Watermarks folder in Drive ({file})")
    } else {
        "none".to_owned()
    };
    let look_said = if watermark == "none" {
        String::new()
    } else if look.is_null() {
        " · the house look".to_owned()
    } else {
        format!(
            " · opacity {}, size {}, speed {}, {}",
            look.get("opacity").cell(),
            look.get("size").cell(),
            look.get("speed").cell(),
            if look.get("motion").is_true() {
                "moving"
            } else {
                "still"
            }
        )
    };
    let youtube = match channel.get("youtubeId").str() {
        None if channel.get("masked").is_true() => "seen by its label alone".to_owned(),
        None => "not on YouTube yet".to_owned(),
        Some(id) => format!(
            "https://www.youtube.com/channel/{id}{}{}",
            channel
                .get("subscribers")
                .num()
                .map(|count| format!(" · {} subscribers", grouped(count)))
                .unwrap_or_default(),
            channel
                .get("videos")
                .num()
                .map(|count| format!(" · {} videos", J::number_text(count)))
                .unwrap_or_default()
        ),
    };
    let group = page.get("group");
    let group_words = if group.is_null() {
        "none".to_owned()
    } else {
        let others: Vec<String> = group
            .get("channels")
            .arr()
            .iter()
            .filter_map(J::str)
            .filter(|key| Some(*key) != channel.get("key").str())
            .map(|key| {
                names
                    .iter()
                    .find(|(one, _)| one == key)
                    .map_or_else(|| key.to_owned(), |(_, title)| title.clone())
            })
            .collect();
        format!(
            "{} ({})",
            if others.is_empty() {
                "no other channel".to_owned()
            } else {
                others.join(", ")
            },
            group.get("key").text()
        )
    };
    let trello = channel.get("trello");
    let board = if trello.is_null() {
        "none".to_owned()
    } else {
        let lanes: Vec<String> = trello
            .get("lanes")
            .arr()
            .iter()
            .map(|one| one.get("name").cell())
            .collect();
        format!(
            "{} {}{}",
            trello.get("name").text(),
            trello.get("url").text(),
            if lanes.is_empty() {
                String::new()
            } else {
                format!(" (to {})", lanes.join(", "))
            }
        )
    };
    let competitors = channel
        .get("competitors")
        .str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("none")
        .to_owned();
    let forms: Vec<String> = if channel.get("forms").is_null() {
        vec!["long".to_owned()]
    } else {
        channel.get("forms").arr().iter().map(J::cell).collect()
    };
    let makes: Vec<String> = forms
        .iter()
        .map(|one| {
            if one == "short" {
                "Shorts".to_owned()
            } else {
                "long form".to_owned()
            }
        })
        .chain(
            channel
                .get("scripts")
                .arr()
                .iter()
                .map(|one| format!("{} scripts", one.text())),
        )
        .collect();
    let handle = channel
        .get("handle")
        .str()
        .filter(|handle| !handle.is_empty())
        .map(|handle| format!(" (@{handle})"))
        .unwrap_or_default();
    let mut rows: Vec<(String, String)> = vec![
        (
            "name".to_owned(),
            format!(
                "{}{handle}{}",
                channel.get("title").text(),
                if channel.get("archived").is_true() {
                    " · put away"
                } else {
                    ""
                }
            ),
        ),
        ("key".to_owned(), channel.get("key").cell()),
        ("youtube".to_owned(), youtube),
        ("narration".to_owned(), narration_words),
        (
            "style".to_owned(),
            format!(
                "{style}{}",
                if channel.get("style").is_null() {
                    " (its narration's)"
                } else {
                    ""
                }
            ),
        ),
        (
            "compilations".to_owned(),
            if channel.get("compilation").is_true() {
                "yes"
            } else {
                "no"
            }
            .to_owned(),
        ),
        ("group".to_owned(), group_words),
        ("watermark".to_owned(), format!("{watermark}{look_said}")),
        ("ideas board".to_owned(), board),
        ("competitors".to_owned(), competitors),
        ("makes".to_owned(), makes.join(", ")),
        ("add-ons".to_owned(), addons_text(page.get("addons"))),
    ];
    for (lane, note) in channel.get("lanes").entries() {
        let group_taught = group.get("taught");
        let of_group = if group_taught.is_null() {
            String::new()
        } else {
            format!(", the group's {}", counted(group_taught.get(lane)))
        };
        let note = note.text().trim();
        rows.push((
            format!("{lane} lane"),
            format!(
                "{}{of_group}{}",
                counted(page.get("taught").get(lane)),
                if note.is_empty() {
                    String::new()
                } else {
                    format!(" · {note}")
                }
            ),
        ));
    }
    rows.push((
        "added by".to_owned(),
        channel
            .get("addedBy")
            .get("name")
            .str()
            .unwrap_or("?")
            .to_owned(),
    ));
    let shown: Vec<J> = rows
        .into_iter()
        .map(|(setting, value)| obj! { "setting" => setting, "value" => value })
        .collect();
    table_fit(
        &shown,
        &["setting", "value"],
        Fit {
            fit: &["value"],
            room,
            drop: &[],
            middle: &[],
        },
    )
    .split('\n')
    .skip(1)
    .collect::<Vec<_>>()
    .join("\n")
}

/// Every channel, active first: the list `edit channel <name>` chooses from.
pub fn channels_table(list: &[J], room: usize) -> String {
    if list.is_empty() {
        return "No channels yet".to_owned();
    }
    let mut rows: Vec<J> = list
        .iter()
        .map(|one| {
            obj! {
                "key" => one.get("key").clone(), "name" => one.get("title").clone(),
                "handle" => one.get("handle").str().map(|handle| format!("@{handle}")).unwrap_or_default(),
                "group" => one.get("group").str().unwrap_or(""), "state" => if one.get("archived").is_true() { "put away" } else { "active" },
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        (a.get("state").str() != Some("active"))
            .cmp(&(b.get("state").str() != Some("active")))
            .then_with(|| {
                a.get("name")
                    .text()
                    .to_lowercase()
                    .cmp(&b.get("name").text().to_lowercase())
            })
    });
    table_fit(
        &rows,
        &["key", "name", "handle", "group", "state"],
        Fit {
            fit: &["name", "handle", "group"],
            room,
            drop: &[],
            middle: &[],
        },
    )
}

async fn channel(client: &Client, given: &Flags) -> Res<()> {
    let Some(query) = given.rest.first() else {
        return Err(Fail::new(CHANNEL_USAGE));
    };
    let list = channels(client).await?;
    let Some(found) = one_channel(query, &list)? else {
        return Err(Fail::new(format!("no channel matches \"{query}\"")));
    };
    let (key, title) = (found.get("key").cell(), found.get("title").cell());
    if given.has("open") {
        open_page(client, &format!("/channels/{}", encode(&key))).await?;
        print(
            given,
            &obj! { "opened" => key.as_str(), "channel" => title.as_str() },
            || format!("Opened {title} ({key})"),
        );
        return Ok(());
    }
    let page = client
        .api("GET", &format!("/api/channels/{}", encode(&key)), None)
        .await?;
    let names: Vec<(String, String)> = list
        .iter()
        .map(|one| (one.get("key").cell(), one.get("title").cell()))
        .collect();
    print(given, &page, || channel_text(&page, &names, width()));
    Ok(())
}

/// `--opacity`, `--size`, `--speed`, `--still`, `--moving`: the look's overrides, checked.
pub fn look_flags(given: &Flags) -> Res<Vec<(&'static str, J)>> {
    let (still, moving) = (given.has("still"), given.has("moving"));
    if still && moving {
        return Err(Fail::new("--still and --moving can't both be set"));
    }
    let mut looks = Vec::new();
    for (name, low, high) in LOOK_RANGE {
        let Some(raw) = given.get(name) else { continue };
        let value = crate::words::js_number(&raw);
        if !value.is_finite() || value < low || value > high {
            return Err(Fail::new(format!(
                "--{name} must be between {} and {}",
                J::number_text(low),
                J::number_text(high)
            )));
        }
        looks.push((name, J::Num(value)));
    }
    if still || moving {
        looks.push(("motion", J::Bool(moving)));
    }
    Ok(looks)
}

/// A watermark picture's type from its first bytes, else its name.
fn picture_type(path: &Path, bytes: &[u8]) -> &'static str {
    match bytes {
        [0x89, 0x50, 0x4e, 0x47, ..] => "image/png",
        [0xff, 0xd8, 0xff, ..] => "image/jpeg",
        [0x52, 0x49, 0x46, 0x46, _, _, _, _, 0x57, 0x45, ..] => "image/webp",
        _ => {
            let lower = path.to_string_lossy().to_lowercase();
            if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
                "image/jpeg"
            } else if lower.ends_with(".webp") {
                "image/webp"
            } else {
                "image/png"
            }
        }
    }
}

fn read_picture(file: &str) -> Res<(Vec<u8>, &'static str)> {
    let path = std::env::current_dir().unwrap_or_default().join(file);
    if !path.is_file() {
        return Err(Fail::new(format!("no image file at {file}")));
    }
    let bytes = std::fs::read(&path).map_err(|error| Fail::new(format!("{file}: {error}")))?;
    let kind = picture_type(&path, &bytes);
    Ok((bytes, kind))
}

/// A watermark preview, fetched and kept as a file: its JSON.
async fn watermark_preview(
    client: &Client,
    key: &str,
    given: &Flags,
    looks: &[(&str, J)],
    file: Option<&str>,
) -> Res<J> {
    let mut query: Vec<(String, String)> = Vec::new();
    if let Some(project) = given.get("project") {
        query.push((
            "project".to_owned(),
            client.resolve_project(&project).await?.id,
        ));
    }
    if let Some(at) = given.get("at") {
        match parse_time(&at)? {
            At::Frame(frame) => query.push(("frame".to_owned(), J::number_text(frame))),
            At::Time(time) => query.push(("time".to_owned(), J::number_text(time))),
        }
    }
    if let Some(size) = given.get("max-size") {
        let number = crate::words::js_number(&size);
        if !number.is_finite() || number < 64.0 {
            return Err(Fail::new("--max-size must be a number of pixels (>= 64)"));
        }
        query.push((
            "max_size".to_owned(),
            J::number_text(crate::words::js_round(number)),
        ));
    }
    for (name, value) in looks {
        query.push(((*name).to_owned(), value.cell()));
    }
    let asked = crate::wait::form(&query);
    let path = format!(
        "/api/channels/{}/watermark/preview{}",
        encode(key),
        if asked.is_empty() {
            String::new()
        } else {
            format!("?{asked}")
        }
    );
    let (bytes, headers) = match file {
        Some(file) => {
            let (picture, kind) = read_picture(file)?;
            client
                .api_upload("POST", &path, Some((&picture, kind)))
                .await?
        }
        None => client.api_upload("GET", &path, None).await?,
    };
    let hash: String = Sha256::digest(&bytes)
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let named = format!("watermark-{key}-{hash}.png");
    let dest: PathBuf = match given.get("o").or_else(|| given.get("out")) {
        Some(to) => {
            let folder = to.ends_with('/') || Path::new(&to).is_dir();
            let dest = std::env::current_dir().unwrap_or_default().join(if folder {
                Path::new(&to).join(&named)
            } else {
                PathBuf::from(&to)
            });
            if let Some(dir) = dest.parent() {
                std::fs::create_dir_all(dir)
                    .map_err(|error| Fail::new(format!("{}: {error}", dir.display())))?;
            }
            dest
        }
        None => {
            let dir = client
                .home_path()
                .join("cache")
                .join("tool-pictures")
                .join("cli");
            std::fs::create_dir_all(&dir)
                .map_err(|error| Fail::new(format!("{}: {error}", dir.display())))?;
            dir.join(named)
        }
    };
    std::fs::write(&dest, &bytes)
        .map_err(|error| Fail::new(format!("{}: {error}", dest.display())))?;
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let house = obj! { "opacity" => HOUSE_LOOK.0, "size" => HOUSE_LOOK.1, "speed" => HOUSE_LOOK.2, "motion" => HOUSE_LOOK.3 };
    let look = header("x-edit-watermark-look")
        .and_then(|text| J::parse(&text).ok())
        .unwrap_or(house);
    Ok(obj! {
        "file" => dest.to_string_lossy().into_owned(),
        "bytes" => bytes.len(),
        "frame" => header("x-edit-watermark-frame").map_or(0.0, |text| crate::words::js_number(&text)),
        "time" => header("x-edit-watermark-time").map_or(0.0, |text| crate::words::js_number(&text)),
        "project" => header("x-edit-watermark-project"),
        "projectName" => header("x-edit-watermark-project-name").map(|name| crate::short_id::percent_decode(&name)),
        "inStory" => header("x-edit-watermark-in-story").map_or(J::Null, |text| J::Bool(text == "true")),
        "look" => look,
    })
}

fn preview_caption(title: &str, preview: &J) -> String {
    let (time, frame) = (
        to_fixed(preview.get("time").num().unwrap_or(0.0), 2),
        preview.get("frame").cell(),
    );
    let on = match preview.get("projectName").str() {
        Some(name) => format!("{name} at {time}s (frame {frame})"),
        None => format!("1080p backdrop at {time}s (frame {frame})"),
    };
    let story = if preview.get("inStory").bool() == Some(false) {
        " · note: this frame is outside Story spans (exports only show watermarks on Story)"
    } else {
        ""
    };
    format!(
        "{title} watermark preview on {on} · {}{story}",
        look_words(preview.get("look"))
    )
}

async fn channel_watermark(client: &Client, given: &Flags) -> Res<()> {
    let Some(query) = given.rest.first() else {
        return Err(Fail::new(CHANNEL_USAGE));
    };
    let list = channels(client).await?;
    let Some(found) = one_channel(query, &list)? else {
        return Err(Fail::new(format!("no channel matches \"{query}\"")));
    };
    let (key, title) = (found.get("key").cell(), found.get("title").cell());
    let looks = look_flags(given)?;
    let reset = given.has("reset-look");
    if reset && !looks.is_empty() {
        return Err(Fail::new(
            "--reset-look can't be combined with --opacity/--size/--speed/--still/--moving",
        ));
    }
    let sub = given.rest.get(2).map(String::as_str);
    let page_path = format!("/api/channels/{}", encode(&key));
    if sub == Some("clear") {
        let updated = client
            .api("PUT", &page_path, Some(&obj! { "watermark" => J::Null }))
            .await?;
        print(
            given,
            &obj! { "channel" => updated.get("channel").clone() },
            || format!("Cleared {title}'s watermark"),
        );
        return Ok(());
    }
    if sub == Some("preview") {
        let preview =
            watermark_preview(client, &key, given, &looks, given.get("file").as_deref()).await?;
        let open = given.has("open");
        if open {
            open_page(client, &format!("/channels/{}", encode(&key))).await?;
        }
        let value = obj! { "channel" => key.as_str() }
            .spread(&preview)
            .spread(&obj! { "opened" => open });
        print(given, &value, || {
            format!(
                "{}\n{}{}",
                preview.get("file").text(),
                preview_caption(&title, &preview),
                if open {
                    format!("\nOpened {title} in Edit")
                } else {
                    String::new()
                }
            )
        });
        return Ok(());
    }
    let has_look = reset || !looks.is_empty();
    if sub.is_none() && !has_look && !given.has("open") && !given.has("preview") {
        return Err(Fail::new(CHANNEL_USAGE));
    }
    let mut updated: Option<J> = None;
    if let Some(file) = sub {
        let (picture, kind) = read_picture(file)?;
        let (bytes, _) = client
            .api_upload(
                "POST",
                &format!("{page_path}/watermark"),
                Some((&picture, kind)),
            )
            .await?;
        let answer = J::parse(&String::from_utf8_lossy(&bytes))
            .map_err(|error| Fail::new(format!("the upload's answer isn't JSON: {error}")))?;
        updated = Some(answer.get("channel").clone());
    }
    if has_look {
        let next = if reset {
            J::Null
        } else {
            let base = match updated
                .as_ref()
                .map(|channel| channel.get("watermarkLook").clone())
                .filter(|look| !look.is_null())
            {
                Some(look) => look,
                None => {
                    let page = client.api("GET", &page_path, None).await?;
                    let look = page.get("channel").get("watermarkLook").clone();
                    if look.is_null() {
                        obj! { "opacity" => HOUSE_LOOK.0, "size" => HOUSE_LOOK.1, "speed" => HOUSE_LOOK.2, "motion" => HOUSE_LOOK.3 }
                    } else {
                        look
                    }
                }
            };
            base.spread(&J::Obj(
                looks
                    .iter()
                    .map(|(name, value)| ((*name).to_owned(), value.clone()))
                    .collect(),
            ))
        };
        updated = Some(
            client
                .api("PUT", &page_path, Some(&obj! { "watermarkLook" => next }))
                .await?
                .get("channel")
                .clone(),
        );
    }
    let want_preview =
        given.has("preview") || given.get("o").is_some() || given.get("out").is_some();
    let preview = if want_preview {
        Some(watermark_preview(client, &key, given, &[], None).await?)
    } else {
        None
    };
    let open = given.has("open");
    if open {
        open_page(client, &format!("/channels/{}", encode(&key))).await?;
    }
    let mut value = obj! { "channel" => updated.clone().unwrap_or_else(|| J::from(key.as_str())) };
    if let Some(preview) = &preview {
        value.set("preview", preview.clone());
    }
    if open {
        value.set("opened", J::Bool(true));
    }
    print(given, &value, || {
        let mut lines = Vec::new();
        let look = updated
            .as_ref()
            .map_or(J::Null, |channel| channel.get("watermarkLook").clone());
        if sub.is_some() {
            lines.push(format!(
                "Uploaded watermark for {title} ({key}) · {}",
                look_words(&look)
            ));
        } else if has_look {
            lines.push(format!(
                "Updated {title}'s watermark look · {}",
                look_words(&look)
            ));
        }
        if let Some(preview) = &preview {
            lines.push(preview.get("file").cell());
            lines.push(preview_caption(&title, preview));
        }
        if open {
            lines.push(format!("Opened {title} in Edit"));
        }
        lines.join("\n")
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::chars;

    fn args(text: &[&str]) -> Vec<String> {
        text.iter().map(|one| (*one).to_owned()).collect()
    }

    #[test]
    fn matches_channels_and_reads_remember() {
        let list = vec![
            obj! { "key" => "ch-1", "title" => "Female Felons", "handle" => "femalefelons" },
            obj! { "key" => "ch-2", "title" => "Felony Files", "handle" => J::Null },
        ];
        assert_eq!(match_channel("@femalefelons", &list).len(), 1);
        assert_eq!(match_channel("fel", &list).len(), 1);
        assert_eq!(match_channel("elon", &list).len(), 2);
        assert_eq!(match_channel("files", &list)[0].get("key").text(), "ch-2");
        let given = Flags::parse(&args(&[
            "p1",
            "pacing",
            "keep",
            "cuts",
            "tight",
            "--reason",
            "they said so",
            "--dry-run",
        ]));
        let (project, call) = remember_args(&given).unwrap();
        assert_eq!(project, "p1");
        assert_eq!(
            call.compact(),
            r#"{"skill":"pacing","reason":"they said so","text":"keep cuts tight","dry_run":true}"#
        );
        assert!(remember_args(&Flags::parse(&args(&[
            "p1", "pacing", "--old", "a", "--reason", "r"
        ])))
        .is_err());
        assert_eq!(grouped(1_234_567.0), "1,234,567");
        let channels = channels_table(&list, 80);
        assert!(channels.lines().all(|line| chars(line) <= 80));
        let looks = look_flags(&Flags::parse(&args(&["--opacity", "0.5", "--still"]))).unwrap();
        assert_eq!(looks.len(), 2);
        assert!(look_flags(&Flags::parse(&args(&["--opacity", "2"]))).is_err());
    }
}
