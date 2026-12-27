//! `edit scripts` and `edit script` (cli_script.ts, #54): script commands mirroring `edit projects` /
//! `edit project`.
//!
//!   edit scripts                                         short · title · channel · status · review link · id
//!   edit script <id|review link> [--outline]             stage, revision, pending proposals, review version
//!   edit script revise <id|link> "<request>" [--wait]    start a revision (--wait: to its end, then its proposals)
//!   edit script proposals <id|link> [accept|reject] [<pid>…]
//!   edit script share <id|link> [--wait]                 publish a new version to the review link
//!   edit script new <url…> [--channel <name>] [--title <title>] [--note <note>] [--wait]
//!   edit script build <id|link> [--note <note>] [--no-review] [--wait]
//!   edit script versions <id|link>                       its saved versions, newest first
//!   edit script restore <id|link> <version>              that version saved as the script again (#189)
//!   edit script stop|retry <id|link>                     its import (or Claude's work on it) stopped, or tried again
//!   edit script delete <id|link> --yes                   the script and its footage deleted, for the team too

use crate::client::Client;
use crate::commands::card::card_id;
use crate::commands::new::{
    channel_from_card, channel_named, default_channel, needs_first_build, read_trello_card,
    start_script, Start,
};
use crate::flags::Flags;
use crate::json::J;
use crate::short_id::{encode, short_id};
use crate::table::{clip, table_fit, width, Fit};
use crate::wait::{timeout_of, wait_and_say, Notify, Say};
use crate::words::{ago_of, channel_words, to_fixed};
use crate::{obj, out, Fail, Res};

pub const SCRIPTS_USAGE: &str = "usage: edit scripts [--all] [--json]";
pub const SCRIPT_USAGE: &str = "usage:
  edit script <id|review link> [--outline] [--json]
  edit script pull <id|title|review link> [--json]
  edit script new <youtube|drive|card url…> [--channel <name>] [--title <title>] [--note <note>] [--wait] [--timeout 8h] [--notify] [--json]
  edit script build <id|review link> [--note <note>] [--no-review] [--wait] [--timeout 8h] [--notify] [--json]
  edit script revise <id|review link> \"<request>\" [--wait] [--timeout 1h] [--notify] [--json]
  edit script proposals <id|review link> [accept|reject] [<pid>…] [--json]
  edit script share <id|review link> [--wait] [--timeout 1h] [--notify] [--json]
  edit script versions <id|review link> [--json]
  edit script restore <id|review link> <version> [--json]
  edit script stop <id|review link> [--json]
  edit script retry <id|review link> [--json]
  edit script delete <id|review link> --yes [--json]
  edit script detach <project> [--json]";

const DETACH_USAGE: &str = "usage: edit script detach <project> [--json]";

/// What `edit script detach` says it did (#195): the edit kept, its script let go.
pub fn detach_words(name: &str, short: &str, answer: &J) -> String {
    let detached = answer.get("detached");
    let blocks = detached.get("blocks").num().unwrap_or(0.0) as u64;
    let source = detached.get("source").str().unwrap_or("a pasted script");
    let scripts = answer.get("scripts").arr();
    let named = if scripts.is_empty() {
        String::new()
    } else {
        format!(
            "; script {} no longer names it as its edit",
            scripts
                .iter()
                .map(|one| short_id(one.text()))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    format!(
        "{name} ({short}): detached from its script ({source}, {blocks} block{}){named}. Its clips and media stay.",
        if blocks == 1 { "" } else { "s" }
    )
}

/// A length as `m:ss`, or `h:mm:ss` from an hour.
fn clock(ms: f64) -> String {
    let seconds = (ms / 1000.0).floor().max(0.0) as u64;
    let minutes = seconds / 60;
    let rem = seconds % 60;
    if minutes >= 60 {
        format!("{}:{:02}:{rem:02}", minutes / 60, minutes % 60)
    } else {
        format!("{minutes}:{rem:02}")
    }
}

/// Its runs of whitespace as one space.
fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Leading and trailing whitespace kept as one space each, as `replace(/\s+/g, " ")` keeps them.
fn spaced(text: &str) -> String {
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

/// `edit scripts`: a line each, its channel by name; the title, review link and full id cut first.
pub fn scripts_table(scripts: &[J], room: usize, channels: &[(String, String)]) -> String {
    if scripts.is_empty() {
        return "No scripts yet".to_owned();
    }
    let show_where = scripts
        .iter()
        .any(|one| one.get("here").bool() == Some(false));
    let rows: Vec<J> = scripts
        .iter()
        .map(|one| {
            let channel = match one.get("channel").str() {
                None => String::new(),
                Some(key) => channels.iter().find(|(id, _)| id == key).map_or_else(|| key.to_owned(), |(_, title)| title.clone()),
            };
            let proposals = one.get("proposalsCount").num().unwrap_or(0.0);
            let status = if one.get("done").is_true() {
                "done".to_owned()
            } else if one.get("building").is_true() {
                "writing".to_owned()
            } else if one.get("sharing").is_true() {
                "sharing".to_owned()
            } else if proposals > 0.0 {
                format!("{} ({} prop.)", one.get("status").text(), J::number_text(proposals))
            } else {
                one.get("status").cell()
            };
            let mut row = obj! { "short" => one.get("short").clone(), "id" => one.get("id").clone(), "title" => one.get("title").clone(), "channel" => channel, "status" => status };
            if show_where {
                let place = if one.get("here").bool() == Some(false) {
                    match one.get("holder").str().filter(|holder| !holder.is_empty()) {
                        Some(holder) => format!("cloud ({holder})"),
                        None => "cloud".to_owned(),
                    }
                } else {
                    "here".to_owned()
                };
                row.set("where", J::from(place));
            }
            row.set("review", J::from(one.get("reviewUrl").str().unwrap_or("")));
            row.set("changed", J::from(ago_of(one.get("updatedAt"))));
            row
        })
        .collect();
    let (columns, fit): (&[&str], &[&str]) = if show_where {
        (
            &[
                "short", "title", "channel", "status", "where", "review", "changed", "id",
            ],
            &["title", "review", "id", "channel", "where"],
        )
    } else {
        (
            &[
                "short", "title", "channel", "status", "review", "changed", "id",
            ],
            &["title", "review", "id", "channel"],
        )
    };
    table_fit(
        &rows,
        columns,
        Fit {
            fit,
            room,
            drop: &["id", "changed", "review"],
            middle: &[],
        },
    )
}

fn author(id: &str) -> String {
    match id {
        "you" => "the producer",
        "claude" => "Claude",
        "edit" => "the edit",
        "before" => "as it was",
        "kept" => "kept",
        other => other,
    }
    .to_owned()
}

/// `edit script versions`: newest first, a line each, with the command that brings one back.
pub fn versions_text(versions: &[J], short: &str, room: usize) -> String {
    if versions.is_empty() {
        return "No saved versions yet".to_owned();
    }
    let mut sorted: Vec<&J> = versions.iter().collect();
    sorted.sort_by(|a, b| {
        b.get("at")
            .num()
            .unwrap_or(0.0)
            .total_cmp(&a.get("at").num().unwrap_or(0.0))
    });
    let rows: Vec<J> = sorted.iter().map(|one| obj! { "version" => one.get("id").clone(), "changed" => ago_of(one.get("at")), "by" => author(one.get("author").text()), "what" => one.get("summary").clone() }).collect();
    format!(
        "{}\nBring one back: edit script restore {short} <version>",
        table_fit(
            &rows,
            &["version", "changed", "by", "what"],
            Fit {
                fit: &["what"],
                room,
                drop: &[],
                middle: &[]
            }
        )
    )
}

/// Pending proposals with before → after and the accept command.
pub fn proposals_text(script: &J, short: &str) -> String {
    let list = script.get("proposals").arr();
    if list.is_empty() {
        return "No pending proposals".to_owned();
    }
    let clips = script.get("clips").arr();
    let mut lines = vec![format!("Pending proposals ({}):", list.len())];
    for one in list {
        let before = match one.get("before").str() {
            Some(before) => before.to_owned(),
            None => clips
                .iter()
                .find(|clip| clip.get("id").str() == one.get("cutIn").str())
                .map(|clip| clip.get("narration").text().trim().to_owned())
                .unwrap_or_default(),
        };
        let before = flat(&before);
        lines.push(format!(
            "  {}\n    before: {}\n    after:  {}",
            one.get("id").text(),
            if before.is_empty() {
                "(empty)"
            } else {
                before.as_str()
            },
            flat(one.get("after").text())
        ));
    }
    lines.push(format!("Accept all: edit script proposals {short} accept  (or: reject, or pass specific proposal ids)"));
    lines.join("\n")
}

/// `edit script <id>`'s summary.
pub fn script_detail_text(
    script: &J,
    build: &J,
    found: &J,
    channels: &[(String, String)],
) -> String {
    let short = short_id(script.get("id").text());
    let stage = script
        .get("stage")
        .str()
        .filter(|stage| !stage.is_empty())
        .map(|stage| format!(" ({stage})"))
        .unwrap_or_default();
    let footage = script
        .get("durationMs")
        .num()
        .map(|ms| format!(" · footage {}", clock(ms)))
        .unwrap_or_default();
    let mut lines = vec![
        format!(
            "{} · {short} · {}",
            script.get("title").text(),
            script.get("id").text()
        ),
        format!(
            "Channel {} · status {}{stage} · rev {}{footage}",
            channel_words(script.get("channel"), channels),
            script.get("status").text(),
            script.get("revision").cell()
        ),
    ];
    let review = script.get("review");
    if review.is_null() {
        lines.push("Review: not shared yet (edit script share)".to_owned());
    } else {
        lines.push(format!(
            "Review: {} (v{})",
            review.get("url").text(),
            review.get("version").cell()
        ));
    }
    let project = found.get("editProject");
    if !project.is_null() {
        lines.push(format!(
            "Edit project: {} ({} · {})",
            project.get("name").text(),
            project.get("short").text(),
            project.get("id").text()
        ));
    }
    let sharing = script.get("sharing");
    if !sharing.is_null() && sharing.bool() != Some(false) {
        lines.push(format!(
            "Sharing: {}",
            sharing.get("stage").str().unwrap_or("under way")
        ));
    }
    let importing = found.get("importing");
    if !importing.is_null() {
        let detail = importing.get("detail").text();
        lines.push(format!(
            "Importing: {} {}%{}",
            importing.get("stage").text(),
            importing.get("percent").cell(),
            if detail.is_empty() {
                String::new()
            } else {
                format!(" · {detail}")
            }
        ));
    }
    if let Some(up) = script.get("previewUp").str() {
        lines.push(format!("Preview: not in the cloud yet, {up}"));
    }
    if build.get("running").is_true() {
        lines.push(format!(
            "Working: {}",
            build
                .get("stage")
                .str()
                .filter(|stage| !stage.is_empty())
                .unwrap_or("running")
        ));
    } else if let Some(error) = build.get("error").str().filter(|error| !error.is_empty()) {
        lines.push(format!("Last run failed: {error}"));
    } else if let Some(report) = build
        .get("report")
        .str()
        .filter(|report| !report.is_empty())
    {
        lines.push(format!(
            "Last report: {}",
            spaced(report).chars().take(240).collect::<String>()
        ));
    }
    if !script.get("proposals").arr().is_empty() {
        lines.push(String::new());
        lines.push(proposals_text(script, &short));
    }
    lines.join("\n")
}

/// `edit script <id> --outline`.
pub fn outline_text(outline: &J, room: usize) -> String {
    let title = format!(
        "{} ({})",
        outline.get("title").text(),
        outline.get("short").text()
    );
    let items = outline.get("items").arr();
    let mut lines = vec![format!(
        "{title} — {} · {} items",
        clock(outline.get("durationMs").num().unwrap_or(0.0)),
        items.len()
    )];
    for item in items {
        let index = item.get("index").cell();
        if item.get("kind").str() == Some("cut-in") {
            let narration = item.get("narration").text();
            let text = if narration.is_empty() {
                "(empty)".to_owned()
            } else {
                format!("\"{}\"", spaced(narration))
            };
            lines.push(format!(
                "  i{index}  cut-in [{}]  {}",
                item.get("role").text(),
                clip(&text, room.saturating_sub(32).max(40))
            ));
            let proposal = item.get("proposal");
            if !proposal.is_null() {
                lines.push(format!(
                    "       pending proposal ({}): \"{}\"",
                    proposal.get("id").text(),
                    clip(
                        &spaced(proposal.get("after").text()),
                        room.saturating_sub(36).max(40)
                    )
                ));
            }
        } else {
            let length = format!(
                "{}s",
                to_fixed(item.get("durationMs").num().unwrap_or(0.0) / 1000.0, 1)
            );
            let part = item
                .get("part")
                .str()
                .filter(|part| !part.is_empty())
                .map(|part| format!(" · {}", clip(part, 24)))
                .unwrap_or_default();
            let said = item.get("words").text();
            let words = if said.is_empty() {
                "(no words)".to_owned()
            } else {
                format!("\"{}\"", spaced(said))
            };
            lines.push(format!(
                "  i{index}  clip [{}–{}, {length}{part}] ({}w)  {}",
                clock(item.get("startMs").num().unwrap_or(0.0)),
                clock(item.get("endMs").num().unwrap_or(0.0)),
                item.get("wordCount").cell(),
                clip(&words, room.saturating_sub(48).max(32))
            ));
        }
        for note in item.get("notes").arr() {
            lines.push(format!("       note: {}", note.text()));
        }
    }
    lines.join("\n")
}

/// The channel a new script goes on: `--channel`, else the card's own, else the one a new project would pick.
async fn channel_for_new(
    client: &Client,
    given: Option<&str>,
    card_channel: Option<&str>,
) -> Res<J> {
    let (channels, projects) = tokio::join!(
        client.api("GET", "/api/channels", None),
        client.api("GET", "/api/host/projects", None)
    );
    let channels = channels?.get("channels").arr().to_vec();
    let projects = projects?;
    if let Some(name) = given {
        return channel_named(name, &channels);
    }
    if let Some(key) = card_channel {
        if let Some(found) = channels
            .iter()
            .find(|one| one.get("key").str() == Some(key))
        {
            return Ok(found.clone());
        }
    }
    default_channel(&channels, projects.get("projects").arr())
        .map(|(channel, _)| channel)
        .ok_or_else(|| Fail::new("Choose a channel with --channel."))
}

/// Follows a script's work to its end, as `--wait` does: its exit code as the command's.
async fn follow(client: &Client, given: &Flags, found_id: &str, title: &str) -> Res<()> {
    let timeout = timeout_of(given.get("timeout").as_deref())?;
    let query = vec![
        ("what".to_owned(), "script".to_owned()),
        ("script".to_owned(), found_id.to_owned()),
    ];
    let code = wait_and_say(
        client,
        &query,
        Say {
            name: Some(title),
            timeout,
            notify: if given.has("notify") {
                Notify::Yes
            } else {
                Notify::No
            },
            then: None,
            json: given.json,
        },
    )
    .await;
    if code == 0 {
        Ok(())
    } else {
        Err(Fail::silent(code))
    }
}

fn script_path(id: &str) -> String {
    format!("/api/script/scripts/{}", encode(id))
}

/// `edit scripts …` or `edit script …`.
pub async fn run(client: &Client, command: &str, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if command == "scripts" {
        if given.want_help() {
            out(SCRIPTS_USAGE);
            return Ok(());
        }
        given.check(&["all"], SCRIPTS_USAGE)?;
        if !given.rest.is_empty() {
            return Err(Fail::new(SCRIPTS_USAGE));
        }
        let url = if given.has("all") {
            "/api/host/scripts?all=1"
        } else {
            "/api/host/scripts"
        };
        let (listed, done) = tokio::join!(client.api("GET", url, None), client.done_keys());
        let listed = listed?;
        let rows: Vec<J> = listed
            .get("scripts")
            .arr()
            .iter()
            .map(|one| {
                let project = one.get("editProject");
                let done = done.contains(&format!("script:{}", one.get("id").text()))
                    || (!project.is_null()
                        && done.contains(&format!("edit:{}", project.get("id").text())));
                one.clone().spread(&obj! { "done" => done })
            })
            .collect();
        if given.json {
            out(&J::Arr(rows).pretty());
        } else {
            out(&scripts_table(
                &rows,
                width(),
                &client.channel_names().await,
            ));
        }
        return Ok(());
    }
    if given.want_help() {
        out(SCRIPT_USAGE);
        return Ok(());
    }
    let Some((first, more)) = given.rest.split_first() else {
        return Err(Fail::new(SCRIPT_USAGE));
    };
    match first.as_str() {
        "pull" => {
            given.check(&[], SCRIPT_USAGE)?;
            let reference = more.join(" ").trim().to_owned();
            if reference.is_empty() {
                return Err(Fail::new(
                    "usage: edit script pull <id|title|review link> [--json]",
                ));
            }
            let reference = super::devices::linked_id(&reference, "scripts").unwrap_or(reference);
            let pulled = client
                .api(
                    "POST",
                    "/api/host/scripts/pull",
                    Some(&obj! { "ref" => reference }),
                )
                .await?;
            out(&if given.json {
                pulled.pretty()
            } else {
                format!(
                    "{} ({}): pulled to this machine ({}).",
                    pulled.get("title").text(),
                    pulled.get("short").text(),
                    pulled.get("id").text()
                )
            });
            Ok(())
        }
        "new" => {
            given.check(
                &["channel", "title", "note", "wait", "timeout", "notify"],
                SCRIPT_USAGE,
            )?;
            let inputs: Vec<String> = more
                .iter()
                .filter(|one| !one.trim().is_empty())
                .cloned()
                .collect();
            if inputs.is_empty() {
                return Err(Fail::new("usage: edit script new <youtube|drive|card url…> [--channel <name>] [--title <title>] [--note <note>] [--wait]"));
            }
            // Read once: its channel picks the channel here, and the start reuses the same read.
            let peek = match inputs.iter().find(|one| card_id(one).is_some()) {
                Some(link) => Some(read_trello_card(client, link).await?),
                None => None,
            };
            let card_channel = channel_from_card(peek.as_ref());
            let card_url = peek.as_ref().map(|card| card.get("url").clone());
            let channel = channel_for_new(
                client,
                given.get("channel").as_deref(),
                card_channel.as_deref(),
            )
            .await?;
            let title = given.get("title");
            let note = given.get("note");
            let options = Start {
                channel: channel.get("key").cell(),
                one_case: channel.get("compilation").bool() == Some(false),
                title: title.as_deref(),
                note: note.as_deref(),
                no_build: false,
                card: peek,
            };
            let (script, card) = start_script(client, &inputs, options).await?;
            let id = script.get("id").text().to_owned();
            let short = short_id(&id);
            if !given.has("wait") {
                let trello = card
                    .map(|card| card.get("url").clone())
                    .or(card_url)
                    .unwrap_or(J::Null);
                let value = obj! { "script" => id.as_str(), "short" => short.as_str(), "title" => script.get("title").clone(), "channel" => channel.get("key").clone(), "trello" => trello };
                out(&if given.json {
                    value.pretty()
                } else {
                    format!(
                        "{} ({short}): script started on {}. Follow with: edit wait script {short}",
                        script.get("title").text(),
                        channel.get("title").text()
                    )
                });
                return Ok(());
            }
            follow(client, &given, &id, script.get("title").text()).await
        }
        "build" => {
            given.check(
                &["note", "no-review", "wait", "timeout", "notify"],
                SCRIPT_USAGE,
            )?;
            let [reference] = more else {
                return Err(Fail::new("usage: edit script build <id|review link> [--note <note>] [--no-review] [--wait]"));
            };
            let found = client.resolve_script(reference).await?;
            let (id, short, title) = (
                found.get("id").text(),
                found.get("short").text(),
                found.get("title").text(),
            );
            let started = client.api("POST", &format!("{}/build", script_path(id)), Some(&obj! { "note" => given.get("note").unwrap_or_default(), "review" => !given.has("no-review") })).await?;
            if !given.has("wait") {
                let value = obj! { "script" => id, "short" => short, "status" => started.clone() };
                out(&if given.json {
                    value.pretty()
                } else {
                    format!("{title} ({short}): build started ({}). Follow with: edit wait script {short}", started.get("stage").str().unwrap_or("running"))
                });
                return Ok(());
            }
            follow(client, &given, id, title).await
        }
        "revise" => {
            given.check(&["wait", "timeout", "notify"], SCRIPT_USAGE)?;
            let [reference, words @ ..] = more else {
                return Err(Fail::new("usage: edit script revise <id|review link> \"<request>\" [--wait] [--timeout 1h] [--notify]"));
            };
            if words.is_empty() {
                return Err(Fail::new("usage: edit script revise <id|review link> \"<request>\" [--wait] [--timeout 1h] [--notify]"));
            }
            let found = client.resolve_script(reference).await?;
            let (id, short, title) = (
                found.get("id").text(),
                found.get("short").text(),
                found.get("title").text(),
            );
            let before = client.api("GET", &script_path(id), None).await?;
            if needs_first_build(&before) {
                return Err(Fail::new(format!("{title} ({short}) hasn't finished its first build. Run: edit script build {short}")));
            }
            let started = client
                .api(
                    "POST",
                    &format!("{}/revise", script_path(id)),
                    Some(&obj! { "request" => words.join(" ") }),
                )
                .await?;
            if !given.has("wait") {
                let value = obj! { "script" => id, "short" => short, "status" => started.clone() };
                out(&if given.json {
                    value.pretty()
                } else {
                    format!("{title} ({short}): revision started ({}). Follow with: edit wait script {short}", started.get("stage").str().unwrap_or("running"))
                });
                return Ok(());
            }
            follow(client, &given, id, title).await?;
            if !given.json {
                if let Ok(after) = client.api("GET", &script_path(id), None).await {
                    if !after.get("proposals").arr().is_empty() {
                        out(&format!("\n{}", proposals_text(&after, short)));
                    }
                }
            }
            Ok(())
        }
        "proposals" => {
            given.check(&[], SCRIPT_USAGE)?;
            let [reference, rest @ ..] = more else {
                return Err(Fail::new(
                    "usage: edit script proposals <id|review link> [accept|reject] [<pid>…]",
                ));
            };
            let found = client.resolve_script(reference).await?;
            let (id, short, title) = (
                found.get("id").text(),
                found.get("short").text(),
                found.get("title").text(),
            );
            let detail = client.api("GET", &script_path(id), None).await?;
            let pending = detail.get("proposals").arr();
            let Some((action, pids)) = rest.split_first() else {
                let value = obj! { "script" => id, "revision" => detail.get("revision").clone(), "proposals" => J::Arr(pending.to_vec()) };
                out(&if given.json {
                    value.pretty()
                } else {
                    proposals_text(&detail, short)
                });
                return Ok(());
            };
            if action != "accept" && action != "reject" {
                return Err(Fail::new(format!(
                    "action must be accept or reject, not \"{action}\""
                )));
            }
            if pending.is_empty() {
                let value = obj! { "script" => id, "revision" => detail.get("revision").clone(), "resolved" => 0 };
                out(&if given.json {
                    value.pretty()
                } else {
                    format!("{title} ({short}): no pending proposals")
                });
                return Ok(());
            }
            let chosen: Vec<String> = if pids.is_empty() {
                pending.iter().map(|one| one.get("id").cell()).collect()
            } else {
                pids.to_vec()
            };
            let body = obj! { "revision" => detail.get("revision").clone(), "proposals" => J::Arr(chosen.iter().map(J::from).collect()), "accept" => action == "accept" };
            let updated = client
                .api(
                    "POST",
                    &format!("{}/proposals", script_path(id)),
                    Some(&body),
                )
                .await?;
            let left = updated.get("proposals").arr().len();
            let value = obj! { "script" => id, "action" => action.as_str(), "count" => chosen.len(), "revision" => updated.get("revision").clone(), "remaining" => left };
            out(&if given.json {
                value.pretty()
            } else {
                format!(
                    "{title} ({short}): {} {} proposal{} (rev {}; {left} left)",
                    if action == "accept" {
                        "accepted"
                    } else {
                        "rejected"
                    },
                    chosen.len(),
                    if chosen.len() == 1 { "" } else { "s" },
                    updated.get("revision").cell()
                )
            });
            Ok(())
        }
        "detach" => {
            given.check(&[], SCRIPT_USAGE)?;
            let [reference] = more else {
                return Err(Fail::new(DETACH_USAGE));
            };
            let found = client.resolve_project(reference).await?;
            let answer = client
                .api(
                    "POST",
                    &format!("/api/projects/{}/script/detach", encode(&found.id)),
                    None,
                )
                .await?;
            out(&if given.json {
                obj! { "project" => found.id.as_str() }
                    .spread(&answer)
                    .pretty()
            } else {
                detach_words(&found.name, &found.short, &answer)
            });
            Ok(())
        }
        "versions" => {
            given.check(&[], SCRIPT_USAGE)?;
            let [reference] = more else {
                return Err(Fail::new("usage: edit script versions <id|review link>"));
            };
            let found = client.resolve_script(reference).await?;
            let (id, short, title) = (
                found.get("id").text(),
                found.get("short").text(),
                found.get("title").text(),
            );
            let versions = client
                .api("GET", &format!("{}/versions", script_path(id)), None)
                .await?;
            out(&if given.json {
                obj! { "script" => id, "versions" => versions }.pretty()
            } else {
                format!(
                    "{title} ({short})\n{}",
                    versions_text(versions.arr(), short, width())
                )
            });
            Ok(())
        }
        "restore" => {
            given.check(&[], SCRIPT_USAGE)?;
            let [reference, version] = more else {
                return Err(Fail::new(
                    "usage: edit script restore <id|review link> <version>",
                ));
            };
            let found = client.resolve_script(reference).await?;
            let (id, short, title) = (
                found.get("id").text(),
                found.get("short").text(),
                found.get("title").text(),
            );
            let (path, listed) = (script_path(id), format!("{}/versions", script_path(id)));
            let (detail, versions) = tokio::join!(
                client.api("GET", &path, None),
                client.api("GET", &listed, None)
            );
            let (detail, versions) = (detail?, versions?);
            let Some(chosen) = versions
                .arr()
                .iter()
                .find(|one| one.get("id").str() == Some(version.as_str()))
            else {
                return Err(Fail::new(format!("{title} ({short}) has no version {version}. See them with: edit script versions {short}")));
            };
            let restored = client
                .api(
                    "POST",
                    &format!("{}/versions/{}/restore", script_path(id), encode(version)),
                    Some(&obj! { "revision" => detail.get("revision").clone() }),
                )
                .await?;
            let clips = restored.get("clips").arr().len();
            let value = obj! { "script" => id, "restored" => version.as_str(), "revision" => restored.get("revision").clone(), "clips" => clips };
            out(&if given.json {
                value.pretty()
            } else {
                format!(
                    "{title} ({short}): restored the version saved {} ago ({clips} clips, rev {})",
                    ago_of(chosen.get("at")),
                    restored.get("revision").cell()
                )
            });
            Ok(())
        }
        what @ ("stop" | "retry" | "delete") => {
            given.check(if what == "delete" { &["yes"] } else { &[] }, SCRIPT_USAGE)?;
            let [reference] = more else {
                return Err(Fail::new(format!(
                    "usage: edit script {what} <id|review link>{}",
                    if what == "delete" { " --yes" } else { "" }
                )));
            };
            let found = client.resolve_script(reference).await?;
            let (id, short, title) = (
                found.get("id").text(),
                found.get("short").text(),
                found.get("title").text(),
            );
            let path = script_path(id);
            let (answer, words) = match what {
                "stop" => {
                    let answer = client.api("POST", &format!("{path}/stop"), None).await?;
                    let stopped = answer.get("import").is_true() || answer.get("claude").is_true();
                    (
                        answer,
                        if stopped {
                            format!("stopped. Go on with: edit script retry {short}")
                        } else {
                            "nothing was running on it".to_owned()
                        },
                    )
                }
                "retry" => (
                    client
                        .api(
                            "POST",
                            &format!("{path}/resume"),
                            Some(&obj! { "kind" => "retry" }),
                        )
                        .await?,
                    format!("importing again. See it with: edit script {short}"),
                ),
                _ => {
                    if !given.has("yes") {
                        return Err(Fail::new(format!("{title} ({short}) and its footage go for the whole team, for good. If that's what you want: edit script delete {short} --yes")));
                    }
                    (
                        client.api("DELETE", &path, None).await?,
                        "deleted, with its footage".to_owned(),
                    )
                }
            };
            out(&if given.json {
                let mut value = obj! { "script" => id };
                if what == "stop" {
                    value = value.spread(&answer);
                } else {
                    value.set(what, J::Bool(true));
                }
                value.pretty()
            } else {
                format!("{title} ({short}): {words}")
            });
            Ok(())
        }
        "share" => {
            given.check(&["wait", "timeout", "notify"], SCRIPT_USAGE)?;
            let [reference] = more else {
                return Err(Fail::new(
                    "usage: edit script share <id|review link> [--wait] [--timeout 1h] [--notify]",
                ));
            };
            let found = client.resolve_script(reference).await?;
            let (id, short, title) = (
                found.get("id").text(),
                found.get("short").text(),
                found.get("title").text(),
            );
            let started = client
                .api(
                    "POST",
                    &format!("{}/share", script_path(id)),
                    Some(&obj! {}),
                )
                .await?;
            let sharing = started.get("sharing");
            let sharing_now =
                !sharing.is_null() && sharing.bool() != Some(false) && sharing.str() != Some("");
            let review = started.get("review");
            if !given.has("wait") {
                let words = if sharing_now {
                    format!(
                        "{title} ({short}): sharing ({}). Follow with: edit wait script {short}",
                        sharing.cell()
                    )
                } else if !review.is_null() {
                    format!(
                        "{title} ({short}): shared {} (v{})",
                        review.get("url").text(),
                        review.get("version").cell()
                    )
                } else {
                    format!("{title} ({short}): share started")
                };
                let value = obj! { "script" => id, "short" => short, "review" => review.clone(), "sharing" => sharing.clone() };
                out(&if given.json { value.pretty() } else { words });
                return Ok(());
            }
            if !sharing_now && !review.is_null() {
                let value = obj! { "script" => id, "url" => review.get("url").clone(), "version" => review.get("version").clone() };
                out(&if given.json {
                    value.pretty()
                } else {
                    format!(
                        "{} v{}",
                        review.get("url").text(),
                        review.get("version").cell()
                    )
                });
                return Ok(());
            }
            follow(client, &given, id, title).await
        }
        _ => {
            given.check(&["outline"], SCRIPT_USAGE)?;
            if !more.is_empty() {
                return Err(Fail::new(SCRIPT_USAGE));
            }
            let found = client.resolve_script(first).await?;
            let id = found.get("id").text();
            if given.has("outline") {
                let outline = client
                    .api(
                        "GET",
                        &format!("/api/host/scripts/{}/outline", encode(id)),
                        None,
                    )
                    .await?;
                out(&if given.json {
                    outline.pretty()
                } else {
                    outline_text(&outline, width())
                });
                return Ok(());
            }
            let (path, building) = (script_path(id), format!("{}/build", script_path(id)));
            let (detail, build) = tokio::join!(
                client.api("GET", &path, None),
                client.api("GET", &building, None)
            );
            let detail = detail?;
            let build = build.unwrap_or(J::Null);
            if given.json {
                out(&detail.spread(&obj! { "build" => build, "editProject" => found.get("editProject").clone() }).pretty());
            } else {
                out(&script_detail_text(
                    &detail,
                    &build,
                    &found,
                    &client.channel_names().await,
                ));
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::chars;

    #[test]
    fn detach_says_what_was_let_go() {
        let answer = J::parse(r#"{"detached":{"source":"script:6f1c2a9e-1d2b-4c3d-8e9f-0a1b2c3d4e50","blocks":12},"scripts":["6f1c2a9e-1d2b-4c3d-8e9f-0a1b2c3d4e50"],"rev":7}"#).unwrap();
        let said = detach_words("Six Cases", "kx7jh", &answer);
        assert!(
            said.starts_with("Six Cases (kx7jh): detached from its script (script:6f1c2a9e"),
            "{said}"
        );
        assert!(said.contains("12 blocks"), "{said}");
        assert!(
            said.contains(&format!(
                "script {} no longer names it",
                short_id("6f1c2a9e-1d2b-4c3d-8e9f-0a1b2c3d4e50")
            )),
            "{said}"
        );
        assert!(said.ends_with("Its clips and media stay."), "{said}");
        let pasted =
            J::parse(r#"{"detached":{"source":null,"blocks":1},"scripts":[],"rev":2}"#).unwrap();
        assert_eq!(
            detach_words("One", "aaaaa", &pasted),
            "One (aaaaa): detached from its script (a pasted script, 1 block). Its clips and media stay."
        );
        assert!(SCRIPT_USAGE.contains("edit script detach <project>"));
        assert!(crate::help::HELP.contains("edit script detach <project>"));
    }

    #[test]
    fn scripts_fit_80_columns() {
        let scripts: Vec<J> = (0..3)
            .map(|at| {
                obj! {
                    "id" => format!("6f1c2a9e-1d2b-4c3d-8e9f-0a1b2c3d4e5{at}"), "short" => format!("abcd{at}"),
                    "title" => "A very long title about a bodycam video that keeps going and going", "channel" => "ch-1",
                    "status" => "ready", "building" => false, "sharing" => false, "proposalsCount" => 2,
                    "reviewUrl" => "https://review.example.com/s/0123456789abcdef", "updatedAt" => J::Null,
                }
            })
            .collect();
        let text = scripts_table(
            &scripts,
            80,
            &[("ch-1".to_owned(), "Female Felons".to_owned())],
        );
        for line in text.lines() {
            assert!(chars(line) <= 80, "{line}");
        }
        assert!(text.contains("ready (2 prop.)"));
        assert_eq!(clock(3_725_000.0), "1:02:05");
        assert_eq!(clock(65_000.0), "1:05");
    }
}
