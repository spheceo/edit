//! The agent's small tools around the edit (agent_reports.ts, ranges.ts `set_ranges`, addon_tools.ts `addons`):
//!
//! - `read_render_log`: the effects/render log lines the agent otherwise has to ask a person for (#188).
//! - `report_problem`: a tool that failed, filed the way a person files a problem report, once per tool and error per
//!   project a day. Sending reports to the team is S5's (problem_reports, remote_actions); until it's in, a report is
//!   kept on this machine in `<home>/reports-sent/<date>-agent-<ms>.txt`, as the Bun server keeps one it couldn't send,
//!   and the answer says so in the same words.
//! - `set_ranges`: the stretches marked to export, by time or every cut-in at once (crate::ranges exports them).
//! - `addons`: what this channel could have and has. Setting one (`set_addon`) saves a library skill read again for the
//!   turn, which comes with S6b's turn; it answers as pending until then.

use std::collections::HashMap;
use std::sync::OnceLock;

use edit_core::{Project, Range};
use parking_lot::Mutex;
use serde_json::Value;

use crate::addons::{self, CATALOGUE};
use crate::export_capacity::THIS_MACHINE;
use crate::log_read::{self, LogQuery};
use crate::mcp::registry::{text, Answer, ToolCall};
use crate::mcp::tools::common::{blocking, fixed, live, save};

/// `read_render_log`.
pub async fn read_render_log(call: ToolCall) -> Answer {
    let effect = call
        .string("effect")
        .map(str::trim)
        .filter(|one| !one.is_empty())
        .map(str::to_owned);
    let since_said = call.string("since").map(str::to_owned);
    let since = match &since_said {
        Some(said) => Some(
            log_read::duration(said)
                .ok_or_else(|| format!("since: a time like 30m, 2h or 1d, not \"{said}\""))?,
        ),
        None => None,
    };
    let limit = call
        .number("lines")
        .filter(|lines| lines.is_finite())
        .map_or(80, |lines| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            {
                lines.floor().clamp(1.0, 200.0) as usize
            }
        });
    let project = call.app.store.get(&call.project);
    let mut names = vec![call.project.clone()];
    if let Some(name) = project.as_ref().map(|live| live.project.name.clone()) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let grep = match &effect {
        Some(effect) => regex::escape(effect),
        None => names
            .iter()
            .map(|one| regex::escape(one))
            .collect::<Vec<_>>()
            .join("|"),
    };
    let home = call.app.store.home().to_path_buf();
    let from = crate::files::now_ms().saturating_sub(since.unwrap_or(2 * 3_600_000));
    let picked = blocking(move || {
        log_read::logs(
            &home,
            &LogQuery {
                from,
                area: Some("effects,render".to_owned()),
                grep: Some(grep),
                limit,
                ..LogQuery::default()
            },
        )
    })
    .await?;
    if picked.lines.is_empty() {
        return Ok(text(format!(
            "no render log lines{} in the last {} (areas effects/render)",
            effect
                .as_ref()
                .map_or(String::new(), |effect| format!(" for {effect}")),
            since_said.as_deref().unwrap_or("2h")
        )));
    }
    Ok(text(format!(
        "{} render log line{}{}; the last {}:\n{}",
        picked.matched,
        if picked.matched == 1 { "" } else { "s" },
        effect
            .as_ref()
            .map_or(String::new(), |effect| format!(" matching {effect}")),
        picked.lines.len(),
        picked.lines.join("\n")
    )))
}

/// What one report says.
#[derive(Debug, PartialEq)]
pub struct Problem {
    pub tool: String,
    pub error: String,
    pub asked: String,
    pub instead: String,
    pub note: String,
}

/// What one report says, or why not when it can't (agent_reports.ts `problemFrom`).
pub fn problem_from(args: &Value) -> Result<Problem, String> {
    let field = |name: &str, most: usize| -> String {
        args.get(name)
            .and_then(Value::as_str)
            .map(|said| said.trim().chars().take(most).collect())
            .unwrap_or_default()
    };
    let tool = field("tool", 80);
    let error = field("error", 4000);
    let named = tool
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase())
        && tool
            .chars()
            .all(|char| char.is_ascii_lowercase() || char.is_ascii_digit() || char == '_');
    if !named {
        return Err("tool: the name of the tool that failed (map_view, place_label…)".to_owned());
    }
    if error.is_empty() {
        return Err("error: what the tool said, word for word".to_owned());
    }
    Ok(Problem {
        tool,
        error,
        asked: field("asked", 4000),
        instead: field("instead", 1000),
        note: field("note", 2000),
    })
}

/// Reports already filed today, by day, project, tool and error.
fn filed() -> &'static Mutex<HashMap<String, String>> {
    static FILED: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    FILED.get_or_init(|| Mutex::new(HashMap::new()))
}

fn today() -> String {
    crate::jobs::iso(crate::files::now_ms())
        .chars()
        .take(10)
        .collect()
}

/// Dec 18: The port kept agent reports locally with only a version line. Send them with this machine’s diagnostics.
pub async fn report_problem(call: ToolCall) -> Answer {
    let given = problem_from(&call.args)?;
    let (app, id) = (call.app.clone(), call.project.clone());
    let project = blocking(move || Ok(app.store.get(&id))).await?;
    let error_head: String = given.error.chars().take(200).collect();
    let key = format!("{}|{}|{}|{error_head}", today(), call.project, given.tool);
    if let Some(before) = filed().lock().get(&key) {
        return Ok(text(format!(
            "already reported today ({before}): carry on, and say it's FAILED in your summary"
        )));
    }
    let name = project
        .as_ref()
        .map_or_else(|| call.project.clone(), |live| live.project.name.clone());
    let mut head = vec![
        format!(
            "Filed by the in-app agent on \"{name}\" ({}).",
            call.project
        ),
        format!("Tool: {}", given.tool),
        format!("Error: {}", given.error),
    ];
    if !given.asked.is_empty() {
        head.push(format!("Asked: {}", given.asked));
    }
    if !given.instead.is_empty() {
        head.push(format!("Did instead: {}", given.instead));
    }
    if !given.note.is_empty() {
        head.push(format!("Note: {}", given.note));
    }
    head.push(String::new());
    let body =
        crate::remote_actions::report(&call.app, "Diagnostics with the agent's report.").await;
    let report = crate::diag::scrub(&format!("{}\n{body}", head.join("\n")));
    let why = match crate::problem_reports::send_agent(&call.app, &report).await {
        Ok(where_sent) => {
            filed().lock().insert(key, where_sent.clone());
            return Ok(text(format!(
                "reported to the team ({where_sent}), with {THIS_MACHINE}'s diagnostics. Carry on with the rest, and say it's FAILED in your summary."
            )));
        }
        Err(why) => crate::diag::scrub(&why),
    };
    let dir = call.app.store.home().join("reports-sent");
    let local = dir.join(format!("{}-agent-{}.txt", today(), crate::files::now_ms()));
    let written = local.clone();
    blocking(move || {
        std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
        crate::files::write_atomic(&written, report.as_bytes()).map_err(|error| error.to_string())
    })
    .await?;
    let local = local.display().to_string();
    filed().lock().insert(key, local.clone());
    crate::diag::warn(
        "reports",
        &format!("the agent's report of {} kept here only: {why}", given.tool),
    );
    Ok(text(format!(
        "couldn't send it to the team ({why}); kept on {THIS_MACHINE} at {local}. Tell the user in your summary, with the error, so they can pass it on."
    )))
}

/// The cut-ins, each named as its clips are ("Cut-in 36"), else the B-roll sections a second or longer (ranges.ts
/// `cutIns`).
pub fn cut_ins(project: &Project) -> Vec<Range> {
    let mut named: Vec<Range> = Vec::new();
    for clip in &project.clips {
        let Some(name) = clip.name.as_deref().and_then(cut_in_name) else {
            continue;
        };
        match named.iter_mut().find(|one| one.name == name) {
            Some(before) => {
                before.start = before.start.min(clip.start);
                before.end = before.end.max(clip.end());
            }
            None => named.push(Range {
                name,
                start: clip.start,
                end: clip.end(),
            }),
        }
    }
    if !named.is_empty() {
        named.sort_by_key(|one| one.start);
        return named;
    }
    #[allow(clippy::cast_possible_truncation)]
    let second = project.fps().round() as i64;
    edit_core::sections(project)
        .parts
        .into_iter()
        .filter(|part| {
            part.kind == edit_core::SectionKind::Broll && part.end - part.start >= second
        })
        .enumerate()
        .map(|(index, part)| Range {
            start: part.start,
            end: part.end,
            name: format!("Cut-in {}", index + 1),
        })
        .collect()
}

/// "Cut-in 36" from "Cut-in 36 · Reaction".
fn cut_in_name(name: &str) -> Option<String> {
    let rest = name.strip_prefix("Cut-in ")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    (!digits.is_empty()).then(|| format!("Cut-in {digits}"))
}

/// `set_ranges`.
pub async fn set_ranges(call: ToolCall) -> Answer {
    let found = live(&call.app, &call.project).map_err(|_| "no such project".to_owned())?;
    let fps = found.project.fps();
    let length = found.project.duration();
    let wanted: Vec<Range> = if call.flag("cut_ins") == Some(true) {
        let all = cut_ins(&found.project);
        if all.is_empty() {
            return Err("this edit has no cut-ins to mark (its script's B-roll sections)".into());
        }
        all
    } else if let Some(given) = call.arg("ranges").and_then(Value::as_array) {
        given
            .iter()
            .enumerate()
            .map(|(index, one)| {
                let (Some(start), Some(end)) = (
                    one.get("start").and_then(Value::as_f64),
                    one.get("end").and_then(Value::as_f64),
                ) else {
                    return Err(format!(
                        "ranges[{index}]: start and end are seconds on the timeline"
                    ));
                };
                let name = one
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.trim().is_empty())
                    .map_or_else(|| format!("Part {}", index + 1), str::to_owned);
                #[allow(clippy::cast_possible_truncation)]
                Ok(Range {
                    start: (start * fps).round() as i64,
                    end: (end * fps).round() as i64,
                    name,
                })
            })
            .collect::<Result<_, String>>()?
    } else {
        return Err(
            "give ranges (a list of {start, end, name}, seconds; [] clears them) or cut_ins: true"
                .into(),
        );
    };
    let ranges = crate::ranges::tidy(&wanted, length);
    let kept = ranges.clone();
    save(&call, move |project| {
        project.ranges = kept;
        // They're one of the marked stretches: replaced with the rest.
        project.mark_in = None;
        project.mark_out = None;
        Ok(())
    })?;
    if ranges.is_empty() {
        return Ok(text("marked stretches cleared"));
    }
    #[allow(clippy::cast_precision_loss)]
    let listed = ranges
        .iter()
        .map(|one| {
            format!(
                "{} {}–{}s",
                one.name,
                fixed(one.start as f64 / fps, 2),
                fixed(one.end as f64 / fps, 2)
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    Ok(text(format!(
        "{} stretch{} marked to export (on the progress bar; the person exports each, or them joined, from Export): {listed}",
        ranges.len(),
        if ranges.len() == 1 { "" } else { "es" }
    )))
}

/// When each one runs, as the agent reads it.
pub(crate) fn when_of(name: &str) -> String {
    let Some(own) = addons::built_in(name) else {
        return String::new();
    };
    let when = match own.trigger {
        "made" if own.lane == "script" => "when a script is made in this channel",
        "made" => "when a project is made in this channel",
        "import" => "when footage is imported",
        "change" => "after each change you make, in that change's answer",
        "turn-end" => "when your turn ends",
        _ => "inside your tools",
    };
    if own.tools.is_empty() {
        when.to_owned()
    } else {
        format!("{when}; gives you {}", own.tools.join(", "))
    }
}

pub(crate) fn settings_text(settings: &serde_json::Map<String, Value>) -> String {
    settings
        .iter()
        .map(|(key, value)| {
            let said = match value {
                Value::Array(list) => {
                    let joined = list
                        .iter()
                        .map(|one| one.as_str().map_or_else(|| one.to_string(), str::to_owned))
                        .collect::<Vec<_>>()
                        .join(", ");
                    if joined.is_empty() {
                        "none".to_owned()
                    } else {
                        joined
                    }
                }
                Value::String(said) => said.clone(),
                other => other.to_string(),
            };
            format!("{key} {said}")
        })
        .collect::<Vec<_>>()
        .join("; ")
}

pub(crate) fn frame_words(name: &str) -> &'static str {
    match addons::built_in(name).map(|own| own.form) {
        Some("short") => "Shorts",
        Some("long") => "long videos",
        _ => "every frame",
    }
}

/// `addons`: every add-on this channel could have (its edits' first, then its scripts'), on or off, where that comes
/// from, and its settings.
pub async fn list_addons(call: ToolCall) -> Answer {
    let found = live(&call.app, &call.project)?;
    let Some(channel) = found
        .project
        .channel
        .clone()
        .filter(|channel| !channel.is_empty())
    else {
        return Err("This project isn't a channel's, so it has no add-ons: they're set on a channel. Say so to the person: an edit made for a channel (New edit, Channel) has them.".into());
    };
    let grouped = addons::index().read().groups.contains_key(&channel);
    let only = match call
        .string("name")
        .map(str::trim)
        .filter(|one| !one.is_empty())
    {
        None => None,
        Some(name) => {
            if addons::built_in(name).is_none() {
                let names: Vec<&str> = CATALOGUE.iter().map(|one| one.name).collect();
                return Err(format!(
                    "Edit has no add-on called {name}. The ones there are: {}.",
                    names.join(", ")
                )
                .into());
            }
            Some(name.to_owned())
        }
    };
    let forms = addons::forms_of(&channel);
    let mut all = addons::of_channel(&channel, "edit");
    all.extend(addons::of_channel(&channel, "script"));
    let lines: Vec<String> = all
        .iter()
        .filter(|one| only.as_deref().is_none_or(|name| one.name == name))
        .filter_map(|one| {
            let own = addons::built_in(one.name)?;
            let for_scripts = own.lane == "script";
            let never = !for_scripts && own.form != "any" && !forms.contains(&own.form);
            let takes: Vec<String> = own
                .settings
                .iter()
                .map(|setting| format!("{}: {}", setting.key, setting.words))
                .collect();
            let differs = !for_scripts && addons::has(&found.project, one.name) != one.on;
            let whence = match one.from {
                "default" => "Edit's default for this channel",
                "group" => "set for the group",
                _ if grouped => "set for this channel only",
                _ => "set for this channel",
            };
            let state = if never && one.on {
                format!(
                    "Never runs here: it's for {}, and this channel makes only {}",
                    frame_words(one.name),
                    if forms.first() == Some(&"short") {
                        "Shorts"
                    } else {
                        "long videos"
                    }
                )
            } else {
                format!("{} here ({whence})", if one.on { "On" } else { "Off" })
            };
            let mut line = format!(
                "- {} ({}{}): {} Runs {}. {state}",
                one.name,
                own.title,
                if for_scripts {
                    ", for this channel's scripts"
                } else {
                    ""
                },
                own.description,
                when_of(one.name)
            );
            if !one.settings.is_empty() {
                line.push_str(&format!(", with {}", settings_text(&one.settings)));
            }
            line.push('.');
            if !takes.is_empty() {
                line.push_str(&format!(" Takes {}.", takes.join("; ")));
            }
            if differs && !never {
                line.push_str(&if one.on {
                    format!(
                        " This project doesn't run it: it's for {}.",
                        frame_words(one.name)
                    )
                } else {
                    " This project runs it all the same: it was made with another kind of video's add-ons, and keeps them.".to_owned()
                });
            }
            Some(line)
        })
        .collect();
    let read = {
        let index = addons::index().read();
        !index.at.is_empty() || !index.groups.is_empty()
    };
    let unread = if !crate::agent_library::enabled(&call.app) || !read {
        "\nWhat's set on this channel couldn't be read yet, so this is Edit's defaults: ask again in a moment."
    } else {
        ""
    };
    Ok(text(format!(
        "This channel's add-ons, Edit's own code that runs by itself (set_addon switches one on or off, with its settings, when the person asks):\n{}{unread}",
        lines.join("\n")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_problem_needs_a_tool_name_and_the_error() {
        assert!(problem_from(&json!({"tool": "Map View", "error": "x"})).is_err());
        assert_eq!(
            problem_from(&json!({"tool": "place_label"})),
            Err("error: what the tool said, word for word".to_owned())
        );
        let given = problem_from(&json!({"tool": "place_label", "error": " needs a clip id "}))
            .expect("a problem");
        assert_eq!(given.error, "needs a clip id");
        assert_eq!(
            cut_in_name("Cut-in 36 · B-roll"),
            Some("Cut-in 36".to_owned())
        );
        assert_eq!(cut_in_name("Cut-in x"), None);
    }
}
