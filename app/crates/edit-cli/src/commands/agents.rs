//! The in-app agent from the shell: `edit agents` (cli_agents.ts, #40), `edit models` (cli_models.ts, #47), and
//! `edit steer|queue|pause|resume` (cli_agent_control.ts, #134, #143).
//!
//!   edit agents            each turn running here (project, how long, its model, effort and spend against its
//!                          budget), the most this machine runs at once, and the first messages waiting
//!   edit models [--refresh]  Claude Code's models (alias, id, name, efforts), Edit's default, the latest turns
//!   edit steer <id> "…"    the words queued, then steered into the running turn
//!   edit queue <id> [--drop <n|all>]   the chat's queued messages, or some taken out
//!   edit pause <id> / edit resume <id>
//!
//! The render farm was retired, so `farm` is always empty (kept in `--json` for the scripts that read it).

use std::io::Read;

use crate::client::Client;
use crate::flags::Flags;
use crate::json::J;
use crate::short_id::{encode, short_id};
use crate::table::{table_fit, width, Fit};
use crate::words::{ago_of, turn_words};
use crate::{obj, out, Fail, Res};

const AGENTS_USAGE: &str = "usage: edit agents [--json]";
const MODELS_USAGE: &str = "usage: edit models [--refresh] [--json]";
const STEER_USAGE: &str = "usage: edit steer <project> \"<message>\" [--json]";
const QUEUE_USAGE: &str = "usage: edit queue <project> [--drop <n|all>] [--json]";

/// The most recent turns `edit models` lists.
const USED_MOST: usize = 15;

/// A turn's model, effort and spend against its budget ("opus · high · $0.84 of $5"); "" with none.
fn turn_of(one: &J) -> String {
    let turn = one.get("turn");
    if turn.is_null() {
        String::new()
    } else {
        turn_words(turn)
    }
}

/// `edit agents`.
pub async fn agents(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if given.want_help() {
        out(AGENTS_USAGE);
        return Ok(());
    }
    given.check(&[], AGENTS_USAGE)?;
    if !given.rest.is_empty() {
        return Err(Fail::new(AGENTS_USAGE));
    }
    let here = client.api("GET", "/api/host/agents", None).await?;
    if given.json {
        out(&obj! { "here" => here, "farm" => J::Arr(Vec::new()) }.pretty());
        return Ok(());
    }
    out(&agents_text(&here, width()));
    Ok(())
}

/// `edit agents`' words for what the server says runs and waits here.
pub fn agents_text(here: &J, room: usize) -> String {
    let running = here.get("running").arr();
    let waiting = here.get("waiting").arr();
    let mut lines = vec![format!(
        "Agent turns here: {} running, at most {} at once on this machine",
        running.len(),
        here.get("cap").cell()
    )];
    if !running.is_empty() {
        let rows: Vec<J> = running
            .iter()
            .map(|one| {
                let working = match one.get("line").str() {
                    Some(line) => line.to_owned(),
                    None => ago_of(one.get("since")),
                };
                let budget = one.get("budget").num().map(|budget| format!("${}", J::number_text(budget))).unwrap_or_default();
                obj! { "id" => one.get("short").clone(), "project" => one.get("name").clone(), "working" => working, "budget" => budget, "turn" => turn_of(one) }
            })
            .collect();
        lines.push(table_fit(
            &rows,
            &["id", "project", "working", "turn", "budget"],
            Fit {
                fit: &["working", "project", "turn"],
                room,
                drop: &["budget", "turn"],
                middle: &[],
            },
        ));
    }
    if !waiting.is_empty() {
        lines.push(String::new());
        lines.push("Waiting to start here:".to_owned());
        let rows: Vec<J> = waiting.iter().map(|one| obj! { "id" => one.get("short").clone(), "project" => one.get("name").clone(), "since" => ago_of(one.get("since")), "for" => one.get("why").clone() }).collect();
        lines.push(table_fit(
            &rows,
            &["id", "project", "since", "for"],
            Fit {
                fit: &["for", "project"],
                room,
                drop: &[],
                middle: &[],
            },
        ));
    }
    lines.join("\n")
}

/// `edit models [--refresh]`.
pub async fn models(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if given.want_help() {
        out(MODELS_USAGE);
        return Ok(());
    }
    given.check(&["refresh"], MODELS_USAGE)?;
    if !given.rest.is_empty() {
        return Err(Fail::new(MODELS_USAGE));
    }
    let models = client
        .api(
            "GET",
            if given.has("refresh") {
                "/api/agent/models?refresh=true"
            } else {
                "/api/agent/models"
            },
            None,
        )
        .await?;
    if given.json {
        out(&models.pretty());
        return Ok(());
    }
    out(&models_text(&models, width()));
    Ok(())
}

/// `edit models`' words.
pub fn models_text(models: &J, room: usize) -> String {
    let default = models.get("default");
    let model = default.get("model").str();
    let rows: Vec<J> = models
        .get("rows")
        .arr()
        .iter()
        .map(|row| {
            let resolved = row.get("resolved").str();
            let is_default = model.is_some() && (resolved == model || row.get("alias").str() == model);
            let efforts: Vec<String> = row.get("efforts").arr().iter().map(J::cell).collect();
            obj! {
                "model" => format!("{}{}", row.get("alias").text(), if is_default { " (default)" } else { "" }),
                "id" => match resolved { Some(id) if Some(id) != row.get("alias").str() => id.to_owned(), _ => String::new() },
                "name" => row.get("name").clone(),
                "efforts" => if efforts.is_empty() { "none".to_owned() } else { efforts.join(" ") },
            }
        })
        .collect();
    let fetched = ago_of(models.get("fetched_ms"));
    let mut lines = vec![
        table_fit(&rows, &["model", "id", "name", "efforts"], Fit { fit: &["efforts", "id", "model"], room, drop: &["name"], middle: &[] }),
        String::new(),
        format!("Default for an edit's turn: {} ({}), effort {}; a project's own pick in the app's menu holds for it", default.get("name").text(), default.get("model").text(), default.get("effort").text()),
        format!("Listed by Claude Code {} ago (edit models --refresh asks again); edit do --model <model> --effort <level> picks one for a turn", if fetched.is_empty() { "just now" } else { fetched.as_str() }),
    ];
    let used = models.get("used").arr();
    if !used.is_empty() {
        // A project's id or its sub-agent's ("<id>~review"): the project's short id, the sub-agent's name beside it.
        let label = |one: &J| {
            let (chat, project) = (one.get("chat").text(), one.get("project").text());
            if chat == project {
                short_id(project)
            } else {
                let rest = chat.get(project.len()..).unwrap_or("");
                let name =
                    rest.trim_start_matches(|one: char| !(one.is_alphanumeric() || one == '_'));
                format!("{} {name}", short_id(project))
            }
        };
        let rows: Vec<J> = used
            .iter()
            .take(USED_MOST)
            .map(|one| {
                let when = if one.get("ended").is_null() {
                    "running".to_owned()
                } else {
                    format!("{} ago", ago_of(one.get("ended")))
                };
                obj! { "project" => label(one), "turn" => turn_words(one), "when" => when }
            })
            .collect();
        lines.push(String::new());
        lines.push("Latest turns:".to_owned());
        lines.push(table_fit(
            &rows,
            &["project", "turn", "when"],
            Fit {
                fit: &["turn"],
                room,
                drop: &[],
                middle: &[],
            },
        ));
    }
    lines.join("\n")
}

/// A random version-4 UUID (`crypto.randomUUID()`), from the system's random source.
pub fn random_uuid() -> String {
    let mut bytes = [0u8; 16];
    let read = std::fs::File::open("/dev/urandom").and_then(|mut file| file.read_exact(&mut bytes));
    if read.is_err() {
        // Unique enough for a send id: the time and this process.
        let seed = (crate::words::now_ms() as u128) << 32 | u128::from(std::process::id());
        bytes = seed.to_le_bytes();
    }
    if let Some(byte) = bytes.get_mut(6) {
        *byte = (*byte & 0x0f) | 0x40;
    }
    if let Some(byte) = bytes.get_mut(8) {
        *byte = (*byte & 0x3f) | 0x80;
    }
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        hex.get(..8).unwrap_or(""),
        hex.get(8..12).unwrap_or(""),
        hex.get(12..16).unwrap_or(""),
        hex.get(16..20).unwrap_or(""),
        hex.get(20..).unwrap_or("")
    )
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip_end(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_owned();
    }
    let kept: String = text.chars().take(most.saturating_sub(1)).collect();
    format!("{}…", kept.trim_end())
}

/// The queue as one line a message, numbered as --drop takes them.
pub fn queue_lines(queue: &[J]) -> String {
    if queue.is_empty() {
        return "No messages queued".to_owned();
    }
    queue
        .iter()
        .enumerate()
        .map(|(at, item)| {
            format!(
                "{}. {}  ({})",
                at + 1,
                clip_end(&one_line(item.get("text").text()), 100),
                item.get("id").text()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `edit steer|queue|pause|resume …`.
pub async fn control(client: &Client, command: &str, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    match command {
        "steer" => steer(client, &given).await,
        "queue" => queue(client, &given).await,
        _ => pause_or_resume(client, command, &given).await,
    }
}

async fn pause_or_resume(client: &Client, command: &str, given: &Flags) -> Res<()> {
    let usage = format!("usage: edit {command} <project>");
    if given.want_help() {
        out(&usage);
        return Ok(());
    }
    let Some(query) = given.rest.first() else {
        return Err(Fail::new(usage));
    };
    let found = client.resolve_project(query).await?;
    let done = client
        .api(
            "POST",
            &format!("/api/projects/{}/agent/{command}", encode(&found.id)),
            Some(&obj! {}),
        )
        .await?;
    out(&if given.json {
        done.pretty()
    } else if command == "pause" {
        format!(
            "Paused {}: queued work waits; resume carries on in the same conversation",
            found.id
        )
    } else {
        format!("Resumed {}", found.id)
    });
    Ok(())
}

async fn steer(client: &Client, given: &Flags) -> Res<()> {
    if given.want_help() {
        out(STEER_USAGE);
        return Ok(());
    }
    given.check(&[], STEER_USAGE)?;
    let Some((query, words)) = given.rest.split_first() else {
        return Err(Fail::new(STEER_USAGE));
    };
    let text = words.join(" ").trim().to_owned();
    if text.is_empty() {
        return Err(Fail::new(STEER_USAGE));
    }
    let found = client.resolve_project(query).await?;
    let at = format!("/api/projects/{}/agent", encode(&found.id));
    let sent = client
        .api(
            "POST",
            &at,
            Some(&obj! { "text" => text, "send_id" => format!("steer-{}", random_uuid()) }),
        )
        .await?;
    let queued = sent.get("queued");
    if queued.is_null() {
        let value = obj! { "project" => found.id.as_str(), "steered" => false, "sent" => true };
        out(&if given.json {
            value.pretty()
        } else {
            format!(
                "{} ({}): no turn was running, so it was sent as a new turn",
                found.name, found.short
            )
        });
        return Ok(());
    }
    client
        .api(
            "POST",
            &format!("{at}/queue/{}/steer", encode(queued.get("id").text())),
            Some(&obj! {}),
        )
        .await?;
    let value = obj! { "project" => found.id.as_str(), "steered" => true, "queued" => queued.get("id").clone() };
    out(&if given.json {
        value.pretty()
    } else {
        format!("{} ({}): steering; the running turn stops after its current tool call and your message goes next", found.name, found.short)
    });
    Ok(())
}

async fn queue(client: &Client, given: &Flags) -> Res<()> {
    if given.want_help() {
        out(QUEUE_USAGE);
        return Ok(());
    }
    given.check(&["drop"], QUEUE_USAGE)?;
    let [query] = given.rest.as_slice() else {
        return Err(Fail::new(QUEUE_USAGE));
    };
    let found = client.resolve_project(query).await?;
    let at = format!("/api/projects/{}/agent", encode(&found.id));
    let before = client.api("GET", &at, None).await?;
    let queued = before.get("queue").arr();
    let Some(drop) = given.get("drop") else {
        let value = obj! { "project" => found.id.as_str(), "running" => before.get("running").is_true(), "queue" => J::Arr(queued.to_vec()) };
        out(&if given.json {
            value.pretty()
        } else {
            queue_lines(queued)
        });
        return Ok(());
    };
    let dropping: Vec<&J> = if drop == "all" {
        queued.iter().collect()
    } else {
        let at = drop
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|at| (1..=queued.len()).contains(at));
        match at.and_then(|at| queued.get(at - 1)) {
            Some(one) => vec![one],
            None => {
                return Err(Fail::new(format!(
                    "--drop is a queue number 1–{} or all",
                    queued.len().max(1)
                )))
            }
        }
    };
    let mut dropped = 0usize;
    for item in dropping {
        let done = client
            .api(
                "POST",
                &format!("{at}/queue/{}/cancel", encode(item.get("id").text())),
                Some(&obj! {}),
            )
            .await?;
        if done.get("cancelled").is_true() {
            dropped += 1;
        }
    }
    let after = client.api("GET", &at, None).await?;
    let left = after.get("queue").arr();
    let value = obj! { "project" => found.id.as_str(), "dropped" => dropped, "queue" => J::Arr(left.to_vec()) };
    out(&if given.json {
        value.pretty()
    } else {
        format!(
            "Dropped {dropped} queued {}; {} left",
            if dropped == 1 { "message" } else { "messages" },
            left.len()
        )
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::chars;

    #[test]
    fn agents_fit_80_columns_and_queues_read() {
        let here = obj! {
            "cap" => 2,
            "running" => J::Arr(vec![obj! { "project" => "p1-1", "short" => "abcde", "name" => "A long project name about a long bodycam video", "since" => J::Null, "line" => "editing the second act · 12 min so far, then the captions", "budget" => 5, "turn" => obj! { "model" => "opus", "effort" => "high", "budget_usd" => 5, "spent_usd" => 0.84 } }]),
            "waiting" => J::Arr(Vec::new()),
        };
        let text = agents_text(&here, 80);
        for line in text.lines() {
            assert!(chars(line) <= 80, "{line}");
        }
        assert!(text.starts_with("Agent turns here: 1 running, at most 2 at once on this machine"));
        let queue = vec![obj! { "id" => "q1", "text" => "make  the\nintro shorter" }];
        assert_eq!(queue_lines(&queue), "1. make the intro shorter  (q1)");
        let uuid = random_uuid();
        assert_eq!(uuid.len(), 36);
        assert_eq!(uuid.get(14..15), Some("4"));
    }
}
