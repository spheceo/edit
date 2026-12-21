//! `edit tool`, `edit brief`, `edit finish`, `edit frame` and `edit sheet` (cli_tool.ts, #27): the agent's MCP
//! tools from a shell, through this machine's running Edit (its `/mcp`), for a person or an outside agent:
//!
//!   brief <id> [--skills]    the project's channel style, add-ons, memories, skills, open notes, effects_dir path,
//!                            and operating instructions (get_project_brief)
//!   finish <id>              Edit's end-of-turn polish passes, then the final audit (finish_edit)
//!   tool --list              every tool and what it does (this build's own list: no server needed)
//!   tool <name> --help       its arguments, and an example call
//!   tool <name> ['<json>'|@file|-]   a call; `--project <id>` pins it to a project. A picture it answers is a file:
//!                            the one the server keeps for the agent, or `-o`'s (a file, or a folder for each)
//!   frame <id> <time>        one frame as it exports (render_frame): 12.5 (seconds), 1:02.5, or 300f (a frame)
//!   sheet <id> <start> <end> frames from start to end in one picture (contact_sheet), `-n` of them (default 12)
//!
//! Errors exit 2; a tool's refusal (its words on stderr) exits 1.

use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;

use sha2::{Digest, Sha256};

use crate::client::Client;
use crate::flags::Flags;
use crate::json::J;
use crate::short_id::encode;
use crate::table::{table_fit, Fit};
use crate::{err, obj, out, Fail, Res};

/// The tools this build declares (the server's own list, the same file it serves from `/mcp`).
const DECLARED: &str = include_str!("../../../edit-server/src/mcp/tools.json");

fn tools() -> &'static [J] {
    static TOOLS: OnceLock<J> = OnceLock::new();
    TOOLS
        .get_or_init(|| J::parse(DECLARED).unwrap_or(J::Arr(Vec::new())))
        .arr()
}

const TOOL_USAGE: &str = "usage: edit tool <name> ['<json>'] [--project <id>] [-o <file>], edit tool <name> --help, or edit tool --list";
const BRIEF_USAGE: &str = "usage: edit brief <project> [--skills] [--json]";
const FINISH_USAGE: &str = "usage: edit finish <project> [--json]";
const FRAME_USAGE: &str = "usage: edit frame <project> <time> [--watermark] [-o <file>] (time: 12.5 seconds, 1:02.5, or 300f for a frame)";
const SHEET_USAGE: &str =
    "usage: edit sheet <project> <start> <end> [-n 12] [-o <file>] (seconds, or 1:02.5)";

/// What reads, from a shell, what a teaching tool keeps or changes (#42).
fn read_with(name: &str) -> Option<&'static str> {
    Some(match name {
        "remember" => "edit lessons <channel> lists what's remembered; edit lessons <channel> <name> prints one; edit remember <project> … keeps one (--dry-run checks it first)",
        "read_skill" => "edit lessons <channel> lists the skills by name; edit lessons <channel> <name> prints one",
        "library" | "save_to_library" => "edit lessons <channel> lists its effects and sounds, put-away ones too",
        "archive_in_library" => "edit lessons <channel> lists what's put away",
        "draft_teaching" => "edit lessons <project> shows its pending draft and what was asked of it",
        "teach_drafted" => "edit lessons <project> shows its pending draft; edit lessons check <project> what's still untaught",
        _ => return None,
    })
}

/// The list's last lines: reading what's taught without a tool.
pub const LIST_FOOTER: &str = "\nTo read, not change: edit chat <project> --teaching (what its agent kept), edit lessons <channel|project> (what's taught), edit lessons check <project>, edit channel <name>. To teach: edit remember <project> <name> \"<lesson>\" --reason \"<their words>\"";

/// `edit tool|brief|finish|frame|sheet …`.
pub async fn run(client: &Client, command: &str, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    match command {
        "brief" => brief(client, &given).await,
        "finish" => finish(client, &given).await,
        "frame" => frame(client, &given).await,
        "sheet" => sheet(client, &given).await,
        _ => tool(client, &given).await,
    }
}

/// A tool's description, to its first sentence's end (the list's column).
fn first_line(text: &str, most: usize) -> String {
    let line = text.split('\n').next().unwrap_or("");
    let chars: Vec<char> = text.chars().collect();
    let mut sentence: Option<String> = None;
    for (at, one) in line.chars().enumerate() {
        if matches!(one, '.' | '!' | '?')
            && chars.get(at + 1).is_none_or(|next| next.is_whitespace())
        {
            sentence = Some(line.chars().take(at + 1).collect());
            break;
        }
    }
    let sentence = sentence.unwrap_or_else(|| text.to_owned());
    if sentence.chars().count() > most {
        format!("{}…", sentence.chars().take(most - 1).collect::<String>())
    } else {
        sentence
    }
}

/// A value of `schema`'s type to show in an example.
fn sample(name: &str, schema: &J) -> J {
    if let Some(first) = schema.get("enum").arr().first() {
        return first.clone();
    }
    match schema.get("type").str() {
        Some("number") => J::Num(match name {
            "end" => 10.0,
            "start" | "time" => 2.5,
            _ => 1.5,
        }),
        Some("integer") => J::Num(if name == "count" { 12.0 } else { 1.0 }),
        Some("boolean") => J::Bool(true),
        Some("array") => {
            let items = schema.get("items");
            J::Arr(if items.is_null() {
                Vec::new()
            } else {
                vec![sample(name, items)]
            })
        }
        Some("object") => J::Obj(
            schema
                .get("properties")
                .entries()
                .iter()
                .map(|(key, value)| (key.clone(), sample(key, value)))
                .collect(),
        ),
        _ => J::from(format!("<{name}>")),
    }
}

/// An example call of `one`: its required arguments, else its first two (a project by `--project`).
pub fn example_of(one: &J) -> String {
    let schema = one.get("inputSchema");
    let properties: Vec<&(String, J)> = schema
        .get("properties")
        .entries()
        .iter()
        .filter(|(name, _)| name != "project_id")
        .collect();
    let required: Vec<&str> = schema
        .get("required")
        .arr()
        .iter()
        .filter_map(J::str)
        .collect();
    let shown: Vec<&&(String, J)> = if required.is_empty() {
        properties.iter().take(2).collect()
    } else {
        properties
            .iter()
            .filter(|(name, _)| required.contains(&name.as_str()))
            .collect()
    };
    let args = J::Obj(
        shown
            .iter()
            .map(|(name, schema)| (name.clone(), sample(name, schema)))
            .collect(),
    );
    let json = if shown.is_empty() {
        String::new()
    } else {
        format!(" '{}'", args.compact())
    };
    format!(
        "edit tool {}{json}{}",
        one.get("name").text(),
        if schema.get("properties").has("project_id") {
            " --project <id>"
        } else {
            ""
        }
    )
}

/// `edit tool <name> --help`: what it does, its arguments, an example.
pub fn help_of(one: &J) -> String {
    let schema = one.get("inputSchema");
    let required: Vec<&str> = schema
        .get("required")
        .arr()
        .iter()
        .filter_map(J::str)
        .collect();
    let type_of = |schema: &J| -> String {
        let options = schema.get("enum").arr();
        if !options.is_empty() {
            return options.iter().map(J::compact).collect::<Vec<_>>().join("|");
        }
        match schema.get("type").str() {
            Some("array") => format!(
                "{}[]",
                schema.get("items").get("type").str().unwrap_or("any")
            ),
            Some(kind) => kind.to_owned(),
            None => "any".to_owned(),
        }
    };
    let rows: Vec<J> = schema
        .get("properties")
        .entries()
        .iter()
        .map(|(name, schema)| {
            let what = if name == "project_id" { "The project (or --project <id>).".to_owned() } else { schema.get("description").str().unwrap_or("").to_owned() };
            obj! { "argument" => format!("{name}{}", if required.contains(&name.as_str()) { "" } else { "?" }), "type" => type_of(schema), "what" => what }
        })
        .collect();
    let table = if rows.is_empty() {
        "No arguments.".to_owned()
    } else {
        table_fit(
            &rows,
            &["argument", "type", "what"],
            Fit::cut(&["what", "type"]),
        )
    };
    let mut lines = vec![
        format!(
            "{}: {}",
            one.get("name").text(),
            one.get("description").text()
        ),
        String::new(),
        table,
        String::new(),
        format!("Example: {}", example_of(one)),
    ];
    if let Some(read) = read_with(one.get("name").text()) {
        lines.push(format!("To read it: {read}"));
    }
    lines.join("\n")
}

async fn tool(client: &Client, given: &Flags) -> Res<()> {
    let name = given.rest.first().map(String::as_str);
    if given.has("list") || matches!(name, Some("help" | "list")) {
        given.check(&["list"], TOOL_USAGE)?;
        if given.json {
            out(&J::Arr(tools().iter().map(|one| obj! { "name" => one.get("name").clone(), "description" => one.get("description").clone() }).collect()).pretty());
        } else {
            let rows: Vec<J> = tools().iter().map(|one| obj! { "name" => one.get("name").clone(), "what" => first_line(one.get("description").text(), 100) }).collect();
            out(&format!(
                "{}\n{LIST_FOOTER}",
                table_fit(&rows, &["name", "what"], Fit::cut(&["what"]))
            ));
        }
        return Ok(());
    }
    let Some(name) = name else {
        if given.want_help() {
            out(TOOL_USAGE);
            return Ok(());
        }
        return Err(Fail::new(TOOL_USAGE));
    };
    let one = tools()
        .iter()
        .find(|candidate| candidate.get("name").str() == Some(name));
    if given.want_help() {
        let Some(one) = one else {
            return Err(Fail::new(format!(
                "no tool {name} (edit tool --list lists them)"
            )));
        };
        out(&if given.json {
            one.pretty()
        } else {
            help_of(one)
        });
        return Ok(());
    }
    given.check(&["project", "o", "out"], TOOL_USAGE)?;
    let args = match given.rest.get(1) {
        None => obj! {},
        Some(json) => {
            let text = if json == "-" {
                let mut text = String::new();
                std::io::stdin()
                    .read_to_string(&mut text)
                    .map_err(|error| {
                        Fail::new(format!("couldn't read the arguments from stdin: {error}"))
                    })?;
                text
            } else if let Some(file) = json.strip_prefix('@') {
                std::fs::read_to_string(file)
                    .map_err(|error| Fail::new(format!("{file}: {error}")))?
            } else {
                json.clone()
            };
            J::parse(&text).map_err(|error| {
                Fail::new(format!(
                    "the tool's arguments aren't JSON: {error}{}",
                    one.map(|one| format!("\n\n{}", help_of(one)))
                        .unwrap_or_default()
                ))
            })?
        }
    };
    let project = match given.get("project") {
        Some(scope) => Some(client.resolve_project(&scope).await?.id),
        None => None,
    };
    call(client, given, name, args, project.as_deref()).await
}

/// The JSON-RPC body of a call of tool `name`.
fn rpc(name: &str, args: J) -> J {
    obj! { "jsonrpc" => "2.0", "id" => 1, "method" => "tools/call", "params" => obj! { "name" => name, "arguments" => args } }
}

fn mcp_path(project: Option<&str>) -> String {
    project.map_or_else(
        || "/mcp".to_owned(),
        |project| format!("/mcp?project={}", encode(project)),
    )
}

/// Tool `name`'s result (`{content, isError}`): from this machine's `/mcp`, or from the project's own tool route on
/// the computer `--machine` chose, where `/mcp` isn't reachable (edit-server's `mcp::REMOTE_TOOLS` lists the tools).
async fn ask(client: &Client, name: &str, args: J, project: Option<&str>) -> Res<J> {
    if client.remote() {
        let id = project
            .or_else(|| args.get("project_id").str())
            .ok_or_else(|| Fail::new(format!("{name} needs a project")))?;
        let path = format!("/api/projects/{}/tools/{name}", encode(id));
        return client.api("POST", &path, Some(&args)).await;
    }
    let answer = client
        .api("POST", &mcp_path(project), Some(&rpc(name, args)))
        .await?;
    let error = answer.get("error");
    if !error.is_null() {
        return Err(Fail::new(
            error.get("message").str().unwrap_or("the tool call failed"),
        ));
    }
    Ok(answer.get("result").clone())
}

/// Calls `name` and answers its parsed JSON text payload and the texts after it; a refusal exits 1.
async fn call_json(client: &Client, name: &str, args: J) -> Res<(J, Vec<String>)> {
    let result = ask(client, name, args, None).await?;
    let texts: Vec<String> = result
        .get("content")
        .arr()
        .iter()
        .filter(|part| part.get("type").str() == Some("text"))
        .map(|part| part.get("text").cell())
        .collect();
    if result.get("isError").is_true() {
        err(&texts
            .last()
            .cloned()
            .unwrap_or_else(|| format!("{name} failed")));
        return Err(Fail::silent(1));
    }
    let Some(first) = texts.first() else {
        return Err(Fail::new(format!("{name} returned no content")));
    };
    let data = J::parse(first)
        .map_err(|error| Fail::new(format!("{name} answered what isn't JSON: {error}")))?;
    Ok((data, texts.get(1..).unwrap_or(&[]).to_vec()))
}

/// One of the agent's MCP tools on `project`, through the running Edit: its answer's parts, or its refusal
/// as an error (cli_stills.ts `callTool`).
pub async fn call_tool(client: &Client, name: &str, args: J, project: Option<&str>) -> Res<Vec<J>> {
    let result = ask(client, name, args, project).await?;
    let parts = result.get("content").arr().to_vec();
    if result.get("isError").is_true() {
        let words = parts
            .iter()
            .map(|part| part.get("text").cell())
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned();
        return Err(Fail::new(if words.is_empty() {
            format!("{name} failed")
        } else {
            words
        }));
    }
    Ok(parts)
}

/// `edit brief <project>`'s words, for a person or an agent.
pub fn format_brief(brief: &J) -> String {
    let project = brief.get("project");
    let settings = project.get("settings");
    let channel = brief.get("channel");
    let mut lines = vec![
        format!("# Edit Project Brief: {}", project.get("name").text()),
        format!(
            "Project: {} ({}) · rev {} · {}x{}",
            project.get("id").text(),
            project.get("short_id").text(),
            project.get("rev").cell(),
            settings.get("width").cell(),
            settings.get("height").cell()
        ),
        if channel.is_null() {
            "Channel: none (unassigned project)".to_owned()
        } else {
            let group = channel
                .get("group")
                .str()
                .filter(|group| !group.is_empty())
                .map(|group| format!(", group {group}"))
                .unwrap_or_default();
            format!(
                "Channel: {} ({}{group})",
                channel.get("name").text(),
                channel.get("key").text()
            )
        },
        format!("Effects directory: {}", brief.get("effects_dir").text()),
    ];
    let running = brief.get("agent_running");
    if !running.is_null() {
        lines.push(format!(
            "Warning: Edit's own agent is running on this project ({}, since {}).",
            running.get("why").text(),
            running.get("since").text()
        ));
    }
    let lessons = brief.get("memories").arr();
    if !lessons.is_empty() {
        lines.extend([String::new(), "## Channel lessons".into()]);
        for item in lessons {
            lines.push(format!(
                "- {} ({}) — {}",
                item.get("name").text(),
                item.get("scope").text(),
                item.get("text").text()
            ));
        }
    }
    let sounds = brief.get("required_intro_sounds").arr();
    if !sounds.is_empty() {
        lines.extend([String::new(), "## Required intro sounds".into()]);
        for item in sounds {
            let details = if let Some(error) = item.get("error").str() {
                error.to_string()
            } else {
                format!(
                    "{} · {} s · {} dB",
                    item.get("media_id").str().unwrap_or("use_from_library"),
                    item.get("source_in").cell(),
                    item.get("volume_db").cell()
                )
            };
            lines.push(format!(
                "- {} ({}) — {details}",
                item.get("name").text(),
                item.get("lesson").text()
            ));
        }
    }
    let notes = brief.get("open_notes").arr();
    if !notes.is_empty() {
        lines.push(String::new());
        lines.push("## Open In-App Notes".to_owned());
        for note in notes {
            let span = if note.get("end_frame").is_null() {
                format!("{}f", note.get("frame").cell())
            } else {
                format!(
                    "{}–{}f",
                    note.get("frame").cell(),
                    note.get("end_frame").cell()
                )
            };
            let by = note
                .get("by")
                .str()
                .filter(|by| !by.is_empty())
                .map(|by| format!(", {by}"))
                .unwrap_or_default();
            lines.push(format!(
                "- [{}] ({}, {span}{by}): {}",
                note.get("id").text(),
                note.get("status").text(),
                note.get("text").text()
            ));
        }
    }
    lines.push(String::new());
    lines.push(brief.get("instructions").cell());
    let skills: Vec<&J> = brief
        .get("skills")
        .arr()
        .iter()
        .filter(|skill| skill.get("text").str().is_some_and(|text| !text.is_empty()))
        .collect();
    if !skills.is_empty() {
        lines.push(String::new());
        lines.push("## Channel Skills (full text)".to_owned());
        for skill in skills {
            lines.push(String::new());
            lines.push(format!(
                "### {} ({})",
                skill.get("name").text(),
                skill.get("scope").text()
            ));
            lines.push(skill.get("text").cell());
        }
    }
    lines.push(String::new());
    lines.push("## Workflow".to_owned());
    lines.extend(brief.get("workflow").arr().iter().map(J::cell));
    lines.join("\n")
}

async fn brief(client: &Client, given: &Flags) -> Res<()> {
    if given.want_help() {
        out(BRIEF_USAGE);
        return Ok(());
    }
    given.check(&["skills"], BRIEF_USAGE)?;
    let Some(query) = given.rest.first() else {
        return Err(Fail::new(BRIEF_USAGE));
    };
    let id = client.resolve_project(query).await?.id;
    let mut args = obj! { "project_id" => id.as_str() };
    if given.has("skills") {
        args.set("include_skills", J::Bool(true));
    }
    let (data, _) = call_json(client, "get_project_brief", args).await?;
    out(&if given.json {
        data.pretty()
    } else {
        format_brief(&data)
    });
    Ok(())
}

/// `edit finish <project>`'s words.
pub fn format_finish(project: &str, finish: &J) -> String {
    let audit = finish.get("audit");
    let issues = audit.get("issues").arr();
    let audit_line = if audit.get("audit_pending").is_true() {
        format!("pending ({} issue(s) so far)", issues.len())
    } else if issues.is_empty() {
        "clean".to_owned()
    } else {
        format!("{} issue(s) remaining", issues.len())
    };
    let fixed = finish.get("stereo_clips_fixed").num().unwrap_or(0.0);
    let house = finish.get("house_words");
    let mut lines = vec![
        format!("Finished {project} (rev {})", finish.get("rev").cell()),
        format!(
            "- Stereo speech routing: {}",
            if fixed == 0.0 {
                "no changes".to_owned()
            } else {
                format!("{} clip(s) fixed", J::number_text(fixed))
            }
        ),
        format!(
            "- House words: {}",
            if house.is_null() {
                "no changes".to_owned()
            } else {
                house.get("line").cell()
            }
        ),
        format!("- Audit: {audit_line}"),
    ];
    for issue in issues.iter().take(10) {
        let label: Vec<&str> = [issue.get("kind").str(), issue.get("at").str()]
            .into_iter()
            .flatten()
            .filter(|one| !one.is_empty())
            .collect();
        let label = label.join(" @ ");
        let detail = issue
            .get("detail")
            .str()
            .map_or_else(|| issue.compact(), str::to_owned);
        lines.push(format!(
            "  - {}{detail}",
            if label.is_empty() {
                String::new()
            } else {
                format!("{label}: ")
            }
        ));
    }
    if issues.len() > 10 {
        lines.push(format!(
            "  … and {} more (--json for full audit)",
            issues.len() - 10
        ));
    }
    lines.join("\n")
}

async fn finish(client: &Client, given: &Flags) -> Res<()> {
    if given.want_help() {
        out(FINISH_USAGE);
        return Ok(());
    }
    given.check(&[], FINISH_USAGE)?;
    let Some(query) = given.rest.first() else {
        return Err(Fail::new(FINISH_USAGE));
    };
    let id = client.resolve_project(query).await?.id;
    let (data, extra) =
        call_json(client, "finish_edit", obj! { "project_id" => id.as_str() }).await?;
    out(&if given.json {
        data.pretty()
    } else {
        [vec![format_finish(&id, &data)], extra].concat().join("\n")
    });
    Ok(())
}

/// `f300` or `300f`: a frame number.
fn frame_number(text: &str) -> Option<f64> {
    let lower = text.to_lowercase();
    let digits = lower
        .strip_prefix('f')
        .or_else(|| lower.strip_suffix('f'))?;
    (!digits.is_empty() && digits.bytes().all(|one| one.is_ascii_digit()))
        .then(|| digits.parse::<f64>().ok())
        .flatten()
}

async fn frame(client: &Client, given: &Flags) -> Res<()> {
    if given.want_help() {
        out(FRAME_USAGE);
        return Ok(());
    }
    given.check(&["o", "out", "watermark"], FRAME_USAGE)?;
    let [query, at, ..] = given.rest.as_slice() else {
        return Err(Fail::new(FRAME_USAGE));
    };
    let id = client.resolve_project(query).await?.id;
    let mut args = obj! { "project_id" => id.as_str() };
    match frame_number(at) {
        Some(number) => args.set("frame", J::Num(number)),
        None => args.set("time", J::Num(seconds(at)?)),
    }
    if given.has("watermark") {
        args.set("watermark", J::Bool(true));
    }
    call(client, given, "render_frame", args, None).await
}

async fn sheet(client: &Client, given: &Flags) -> Res<()> {
    if given.want_help() {
        out(SHEET_USAGE);
        return Ok(());
    }
    given.check(&["n", "count", "o", "out"], SHEET_USAGE)?;
    let [query, from, to, ..] = given.rest.as_slice() else {
        return Err(Fail::new(SHEET_USAGE));
    };
    let id = client.resolve_project(query).await?.id;
    let count = given.get("n").or_else(|| given.get("count"));
    if count
        .as_ref()
        .is_some_and(|count| count.is_empty() || !count.bytes().all(|one| one.is_ascii_digit()))
    {
        return Err(Fail::new("-n is how many frames: a number"));
    }
    let mut args =
        obj! { "project_id" => id.as_str(), "start" => seconds(from)?, "end" => seconds(to)? };
    if let Some(count) = count {
        args.set("count", J::Num(count.parse::<f64>().unwrap_or(12.0)));
    }
    call(client, given, "contact_sheet", args, None).await
}

/// "12.5", "1:02.5" or "1:02:03" as seconds.
pub fn seconds(text: &str) -> Res<f64> {
    let parts: Vec<&str> = text.strip_suffix('s').unwrap_or(text).split(':').collect();
    if parts.len() > 3 || !parts.iter().all(|part| crate::words::is_decimal(part)) {
        return Err(Fail::new(format!(
            "\"{text}\" isn't a time: 12.5 (seconds), 1:02.5 or 1:02:03"
        )));
    }
    Ok(parts.iter().fold(0.0, |total, part| {
        total * 60.0 + part.parse::<f64>().unwrap_or(0.0)
    }))
}

/// Calls tool `name` and prints its answer: its words, and each picture as a file's path. A refusal exits 1.
async fn call(
    client: &Client,
    given: &Flags,
    name: &str,
    args: J,
    project: Option<&str>,
) -> Res<()> {
    let result = ask(client, name, args, project).await?;
    let content = result.get("content").arr();
    let to = given.get("o").or_else(|| given.get("out"));
    let parts = picture_files(content, to.as_deref(), &client.home_path())?;
    let refused = result.get("isError").is_true();
    // A refusal's words as `error` too, so a script reads it without looking for it (#109).
    let refusal = refused.then(|| {
        content
            .iter()
            .rev()
            .find(|part| part.get("type").str() == Some("text"))
            .map_or_else(|| format!("{name} failed"), |part| part.get("text").cell())
    });
    if given.json {
        let mut value = result.clone();
        value.set("content", J::Arr(parts));
        if let Some(refusal) = refusal {
            value.set("error", J::from(refusal));
        }
        out(&value.pretty());
    } else {
        // The server appends agent_running as its own JSON text part for outside clients: a warning about the
        // project, not the tool's answer, so it goes to stderr.
        let mut kept: Vec<String> = Vec::new();
        for part in &parts {
            let row = match part.get("type").str() {
                Some("text") => part.get("text").cell(),
                Some("image") => part.get("file").cell(),
                other => format!("[{}]", other.unwrap_or("")),
            };
            if let Ok(value) = J::parse(&row) {
                let running = value.get("agent_running");
                if !running.is_null() && value.entries().len() == 1 {
                    err(&format!(
                        "edit: Edit's own agent is running on this project ({}, since {})",
                        running.get("why").str().unwrap_or("a turn"),
                        running
                            .get("since")
                            .str()
                            .map_or_else(|| "?".to_owned(), str::to_owned)
                    ));
                    continue;
                }
            }
            kept.push(row);
        }
        out(&kept.join("\n"));
    }
    if refused {
        Err(Fail::silent(1))
    } else {
        Ok(())
    }
}

/// `text` as standard or URL-safe base64.
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let value = |byte: u8| -> Option<u32> {
        Some(u32::from(match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        }))
    };
    let clean: Vec<u8> = text
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace() && *byte != b'=')
        .collect();
    let mut bytes = Vec::with_capacity(clean.len() * 3 / 4);
    for chunk in clean.chunks(4) {
        let mut word = 0u32;
        for (at, byte) in chunk.iter().enumerate() {
            word |= value(*byte)? << (18 - 6 * at);
        }
        let [_, first, second, third] = word.to_be_bytes();
        match chunk.len() {
            4 => bytes.extend([first, second, third]),
            3 => bytes.extend([first, second]),
            2 => bytes.push(first),
            _ => return None,
        }
    }
    Some(bytes)
}

/// The answer with each picture as a file in place of its bytes: `to` (a second picture beside it as `name-2.jpg`;
/// a folder: each in it by its own name), else the file the server kept for it (the "(file: …)" line after it),
/// else one written to the cache here.
pub fn picture_files(content: &[J], to: Option<&str>, home: &Path) -> Res<Vec<J>> {
    let mut parts = Vec::new();
    let mut pictures = 0;
    let mut at = 0;
    while let Some(part) = content.get(at) {
        at += 1;
        let data = part.get("data").str();
        let (Some("image"), Some(data)) = (part.get("type").str(), data) else {
            parts.push(part.clone());
            continue;
        };
        let bytes = base64_decode(data)
            .ok_or_else(|| Fail::new("a picture the tool answered isn't base64"))?;
        let next = content
            .get(at)
            .filter(|next| next.get("type").str() == Some("text"))
            .map(|next| next.get("text").text())
            .unwrap_or("");
        let kept = next
            .strip_prefix("(file: ")
            .and_then(|rest| rest.strip_suffix(')'))
            .filter(|path| !path.is_empty())
            .map(str::to_owned);
        if kept.is_some() {
            at += 1;
        }
        pictures += 1;
        let mime = part.get("mimeType").str();
        let extension = match mime {
            Some("image/png") => "png",
            Some("image/webp") => "webp",
            _ => "jpg",
        };
        let hash: String = Sha256::digest(&bytes)
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let named = format!("{hash}.{extension}");
        let file = if let Some(to) = to {
            let folder = to.ends_with('/') || Path::new(to).is_dir();
            let chosen = if folder {
                Path::new(to).join(&named)
            } else if pictures == 1 {
                Path::new(to).to_path_buf()
            } else {
                let path = Path::new(to);
                let stem = path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let dot = path
                    .extension()
                    .map(|extension| format!(".{}", extension.to_string_lossy()))
                    .unwrap_or_default();
                path.with_file_name(format!("{stem}-{pictures}{dot}"))
            };
            let file = std::env::current_dir().unwrap_or_default().join(chosen);
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir)
                    .map_err(|error| Fail::new(format!("{}: {error}", dir.display())))?;
            }
            std::fs::write(&file, &bytes)
                .map_err(|error| Fail::new(format!("{}: {error}", file.display())))?;
            file
        } else if let Some(kept) = kept.filter(|kept| Path::new(kept).exists()) {
            kept.into()
        } else {
            let dir = home.join("cache").join("tool-pictures").join("cli");
            std::fs::create_dir_all(&dir)
                .map_err(|error| Fail::new(format!("{}: {error}", dir.display())))?;
            let file = dir.join(&named);
            std::fs::write(&file, &bytes)
                .map_err(|error| Fail::new(format!("{}: {error}", file.display())))?;
            file
        };
        parts.push(obj! { "type" => "image", "mimeType" => mime.map_or_else(|| format!("image/{extension}"), str::to_owned), "file" => file.to_string_lossy().into_owned(), "bytes" => bytes.len() });
    }
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brief_includes_automatic_lessons_and_their_sound_defaults() {
        let brief=J::parse(r#"{"memories":[{"name":"intro","scope":"group","text":"Use a riser."}],"required_intro_sounds":[{"name":"riser","lesson":"intro","source_in":1.5,"volume_db":-12}]}"#).unwrap();
        let words = format_brief(&brief);
        assert!(words.contains("Use a riser."));
        assert!(words.contains("1.5 s · -12 dB"));
    }

    #[test]
    fn knows_its_tools_without_a_server() {
        assert!(tools().len() > 50);
        let one = tools()
            .iter()
            .find(|one| one.get("name").str() == Some("render_frame"))
            .unwrap();
        assert!(help_of(one).contains("Example: edit tool render_frame"));
        assert_eq!(
            first_line("Renders a frame. Then more.", 100),
            "Renders a frame."
        );
        assert_eq!(first_line("No end", 100), "No end");
        assert_eq!(seconds("1:02.5").unwrap(), 62.5);
        assert_eq!(seconds("12s").unwrap(), 12.0);
        assert!(seconds("x").is_err());
        assert_eq!(frame_number("300f"), Some(300.0));
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64_decode("aGk").unwrap(), b"hi");
    }

    #[test]
    fn pictures_become_files() {
        let dir = tempfile::tempdir().unwrap();
        let content = vec![
            obj! { "type" => "image", "mimeType" => "image/png", "data" => "aGVsbG8=" },
            obj! { "type" => "text", "text" => "(file: /nowhere/kept.png)" },
            obj! { "type" => "text", "text" => "done" },
        ];
        let parts = picture_files(&content, None, dir.path()).unwrap();
        assert_eq!(parts.len(), 2);
        let file = parts[0].get("file").text().to_owned();
        assert!(file.ends_with(".png") && file.contains("tool-pictures"));
        assert_eq!(std::fs::read(&file).unwrap(), b"hello");
    }
}
