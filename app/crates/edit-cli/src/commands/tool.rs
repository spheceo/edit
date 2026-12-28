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

use edit_formats::JoinText as _;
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
    if let Some(first) = schema.items("enum").first() {
        return first.clone();
    }
    match schema.string("type") {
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
    let required: Vec<&str> = schema.items("required").iter().filter_map(J::str).collect();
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
        one.text_at("name"),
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
    let required: Vec<&str> = schema.items("required").iter().filter_map(J::str).collect();
    let type_of = |schema: &J| -> String {
        let options = schema.items("enum");
        if !options.is_empty() {
            return options.iter().map(J::compact).join_text("|");
        }
        match schema.string("type") {
            Some("array") => format!("{}[]", schema.get("items").string("type").unwrap_or("any")),
            Some(kind) => kind.to_owned(),
            None => "any".to_owned(),
        }
    };
    let rows: Vec<J> = schema
        .get("properties")
        .entries()
        .iter()
        .map(|(name, schema)| {
            let what = if name == "project_id" { "The project (or --project <id>).".to_owned() } else { schema.string("description").unwrap_or("").to_owned() };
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
        format!("{}: {}", one.text_at("name"), one.text_at("description")),
        String::new(),
        table,
        String::new(),
        format!("Example: {}", example_of(one)),
    ];
    if let Some(read) = read_with(one.text_at("name")) {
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
            let rows: Vec<J> = tools().iter().map(|one| obj! { "name" => one.get("name").clone(), "what" => first_line(one.text_at("description"), 100) }).collect();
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
        .find(|candidate| candidate.string("name") == Some(name));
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
                std::fs::read_to_string(file).map_err(|error| format!("{file}: {error}"))?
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
            .or_else(|| args.string("project_id"))
            .ok_or_else(|| format!("{name} needs a project"))?;
        let path = format!("/api/projects/{}/tools/{name}", encode(id));
        return client.post(&path, &args).await;
    }
    local(client, name, args, project, "the tool call failed").await
}

/// Local-only commands keep the same envelope and RPC errors as the general tool command.
pub(super) async fn local(
    client: &Client,
    name: &str,
    args: J,
    project: Option<&str>,
    fallback: &str,
) -> Res<J> {
    let answer = client.post(&mcp_path(project), &rpc(name, args)).await?;
    local_result(answer, fallback)
}

fn local_result(answer: J, fallback: &str) -> Res<J> {
    let error = answer.get("error");
    if !error.is_null() {
        return Err(Fail::new(error.string("message").unwrap_or(fallback)));
    }
    Ok(answer.into_field("result"))
}

pub(super) fn text_parts(result: &J) -> impl DoubleEndedIterator<Item = &J> {
    result
        .items("content")
        .iter()
        .filter(|part| part.string("type") == Some("text"))
}

/// Calls `name` and answers its parsed JSON text payload and the texts after it; a refusal exits 1.
async fn call_json(client: &Client, name: &str, args: J) -> Res<(J, Vec<String>)> {
    let result = ask(client, name, args, None).await?;
    let mut texts = text_parts(&result).map(|part| part.cell_at("text"));
    if result.flag("isError") {
        err(&texts
            .next_back()
            .unwrap_or_else(|| format!("{name} failed")));
        return Err(Fail::silent(1));
    }
    let first = texts
        .next()
        .ok_or_else(|| format!("{name} returned no content"))?;
    let data =
        J::parse(&first).map_err(|error| format!("{name} answered what isn't JSON: {error}"))?;
    Ok((data, texts.collect()))
}

/// One of the agent's MCP tools on `project`, through the running Edit: its answer's parts, or its refusal
/// as an error (cli_stills.ts `callTool`).
pub async fn call_tool(client: &Client, name: &str, args: J, project: Option<&str>) -> Res<Vec<J>> {
    let result = ask(client, name, args, project).await?;
    checked_parts(result, name)
}

fn checked_parts(result: J, name: &str) -> Res<Vec<J>> {
    let refused = result.flag("isError");
    let parts = match result.into_field("content") {
        J::Arr(parts) => parts,
        _ => Vec::new(),
    };
    if refused {
        let words = answer_text(&parts);
        return Err(Fail::new(if words.is_empty() {
            format!("{name} failed")
        } else {
            words
        }));
    }
    Ok(parts)
}

/// Acknowledgements from the agent include the text of every part, in order.
pub(super) fn answer_text(parts: &[J]) -> String {
    parts
        .iter()
        .map(|part| part.cell_at("text"))
        .join_text("\n")
        .trim()
        .to_owned()
}

/// `edit brief <project>`'s words, for a person or an agent.
pub fn format_brief(brief: &J) -> String {
    let project = brief.get("project");
    let settings = project.get("settings");
    let channel = brief.get("channel");
    let mut lines = vec![
        format!("# Edit Project Brief: {}", project.text_at("name")),
        format!(
            "Project: {} ({}) · rev {} · {}x{}",
            project.text_at("id"),
            project.text_at("short_id"),
            project.cell_at("rev"),
            settings.cell_at("width"),
            settings.cell_at("height")
        ),
        if channel.is_null() {
            "Channel: none (unassigned project)".to_owned()
        } else {
            let group = channel
                .string("group")
                .filter(|group| !group.is_empty())
                .map(|group| format!(", group {group}"))
                .unwrap_or_default();
            format!(
                "Channel: {} ({}{group})",
                channel.text_at("name"),
                channel.text_at("key")
            )
        },
        format!("Effects directory: {}", brief.text_at("effects_dir")),
    ];
    let running = brief.get("agent_running");
    if !running.is_null() {
        lines.push(format!(
            "Warning: Edit's own agent is running on this project ({}, since {}).",
            running.text_at("why"),
            running.text_at("since")
        ));
    }
    let lessons = brief.items("memories");
    if !lessons.is_empty() {
        lines.extend([String::new(), "## Channel lessons".into()]);
        for item in lessons {
            lines.push(format!(
                "- {} ({}) — {}",
                item.text_at("name"),
                item.text_at("scope"),
                item.text_at("text")
            ));
        }
    }
    let sounds = brief.items("required_intro_sounds");
    if !sounds.is_empty() {
        lines.extend([String::new(), "## Required intro sounds".into()]);
        for item in sounds {
            let details = if let Some(error) = item.string("error") {
                error.to_string()
            } else {
                format!(
                    "{} · {} s · {} dB",
                    item.string("media_id").unwrap_or("use_from_library"),
                    item.cell_at("source_in"),
                    item.cell_at("volume_db")
                )
            };
            lines.push(format!(
                "- {} ({}) — {details}",
                item.text_at("name"),
                item.text_at("lesson")
            ));
        }
    }
    let notes = brief.items("open_notes");
    if !notes.is_empty() {
        lines.push(String::new());
        lines.push("## Open In-App Notes".to_owned());
        for note in notes {
            let span = if note.get("end_frame").is_null() {
                format!("{}f", note.cell_at("frame"))
            } else {
                format!("{}–{}f", note.cell_at("frame"), note.cell_at("end_frame"))
            };
            let by = note
                .string("by")
                .filter(|by| !by.is_empty())
                .map(|by| format!(", {by}"))
                .unwrap_or_default();
            lines.push(format!(
                "- [{}] ({}, {span}{by}): {}",
                note.text_at("id"),
                note.text_at("status"),
                note.text_at("text")
            ));
        }
    }
    lines.push(String::new());
    lines.push(brief.cell_at("instructions"));
    let skills: Vec<&J> = brief
        .items("skills")
        .iter()
        .filter(|skill| skill.string("text").is_some_and(|text| !text.is_empty()))
        .collect();
    if !skills.is_empty() {
        lines.push(String::new());
        lines.push("## Channel Skills (full text)".to_owned());
        for skill in skills {
            lines.push(String::new());
            lines.push(format!(
                "### {} ({})",
                skill.text_at("name"),
                skill.text_at("scope")
            ));
            lines.push(skill.cell_at("text"));
        }
    }
    lines.push(String::new());
    lines.push("## Workflow".to_owned());
    lines.extend(brief.items("workflow").iter().map(J::cell));
    lines.join("\n")
}

async fn brief(client: &Client, given: &Flags) -> Res<()> {
    check_flags!(given, BRIEF_USAGE, &["skills"]);
    let query = given.rest.first().ok_or(BRIEF_USAGE)?;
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
    let issues = audit.items("issues");
    let audit_line = if audit.flag("audit_pending") {
        format!("pending ({} issue(s) so far)", issues.len())
    } else if issues.is_empty() {
        "clean".to_owned()
    } else {
        format!("{} issue(s) remaining", issues.len())
    };
    let fixed = finish.number("stereo_clips_fixed").unwrap_or(0.0);
    let house = finish.get("house_words");
    let mut lines = vec![
        format!("Finished {project} (rev {})", finish.cell_at("rev")),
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
                house.cell_at("line")
            }
        ),
        format!("- Audit: {audit_line}"),
    ];
    for issue in issues.iter().take(10) {
        let label: Vec<&str> = [issue.string("kind"), issue.string("at")]
            .into_iter()
            .flatten()
            .filter(|one| !one.is_empty())
            .collect();
        let label = label.join(" @ ");
        let detail = issue
            .string("detail")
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
    check_flags!(given, FINISH_USAGE, &[]);
    let query = given.rest.first().ok_or(FINISH_USAGE)?;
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
    check_flags!(given, FRAME_USAGE, &["o", "out", "watermark"]);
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
    check_flags!(given, SHEET_USAGE, &["n", "count", "o", "out"]);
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
    crate::words::seconds_of(text).map_err(Fail::new)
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
    let content = result.items("content");
    let to = given.get("o").or_else(|| given.get("out"));
    let parts = picture_files(content, to.as_deref(), &client.home_path())?;
    let refused = result.flag("isError");
    // A refusal's words as `error` too, so a script reads it without looking for it (#109).
    let refusal = refused.then(|| {
        text_parts(&result)
            .next_back()
            .map_or_else(|| format!("{name} failed"), |part| part.cell_at("text"))
    });
    if given.json {
        let mut value = result;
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
            let row = match part.string("type") {
                Some("text") => part.cell_at("text"),
                Some("image") => part.cell_at("file"),
                other => format!("[{}]", other.unwrap_or("")),
            };
            if let Ok(value) = J::parse(&row) {
                let running = value.get("agent_running");
                if !running.is_null() && value.entries().len() == 1 {
                    err(&format!(
                        "edit: Edit's own agent is running on this project ({}, since {})",
                        running.string("why").unwrap_or("a turn"),
                        running
                            .string("since")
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
    use base64::{
        alphabet,
        engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
        Engine,
    };
    const DECODER: GeneralPurpose = GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    // Edit sends standard base64. Older answers also allow mixed alphabets,
    // whitespace, or padding in the middle of an encoded frame.
    DECODER.decode(text).ok().or_else(|| {
        let normalized: Vec<_> = text
            .bytes()
            .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
            .map(|b| match b {
                b'-' => b'+',
                b'_' => b'/',
                _ => b,
            })
            .collect();
        DECODER.decode(normalized).ok()
    })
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
        let data = part.string("data");
        let (Some("image"), Some(data)) = (part.string("type"), data) else {
            parts.push(part.clone());
            continue;
        };
        let bytes = base64_decode(data).ok_or("a picture the tool answered isn't base64")?;
        let next = content
            .get(at)
            .filter(|next| next.string("type") == Some("text"))
            .map(|next| next.text_at("text"))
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
        let mime = part.string("mimeType");
        let extension = match mime {
            Some("image/png") => "png",
            Some("image/webp") => "webp",
            _ => "jpg",
        };
        let hash = edit_formats::hex_prefix(&Sha256::digest(&bytes), 8);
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
    fn tools_keep_the_image_buffer_and_the_same_refusal_words() {
        let image = "data".repeat(64 * 1024);
        let start = image.as_ptr();
        let reply = obj! {"result"=>obj!{"content"=>J::Arr(vec![
           obj!{"type"=>"image","data"=>image}, obj!{"type"=>"text","text"=>"  first "}, obj!{"type"=>"text","text"=>"second\n"}
        ])}};
        let result = local_result(reply, "fallback").unwrap();
        let parts = checked_parts(result, "render_frame").unwrap();
        assert_eq!(
            parts
                .first()
                .and_then(|p| p.string("data"))
                .map(str::as_ptr),
            Some(start)
        );
        assert_eq!(answer_text(&parts), "first \nsecond");
        let denied = obj! {"content"=>J::Arr(parts),"isError"=>true};
        assert_eq!(
            checked_parts(denied, "test").unwrap_err(),
            Fail::new("first \nsecond")
        );
        assert_eq!(
            local_result(obj! {"error"=>obj!{"code"=>42.0}}, "fallback").unwrap_err(),
            Fail::new("fallback")
        );
        assert_eq!(
            local_result(obj! {"error"=>obj!{"message"=>"no"}}, "fallback").unwrap_err(),
            Fail::new("no")
        );
    }

    #[test]
    fn picture_decoding_keeps_both_alphabets_padding_and_rejects_a_lone_digit() {
        for text in ["+/8=", "-_8", " +_\n8= "] {
            assert_eq!(base64_decode(text), Some(vec![251, 255]));
        }
        assert_eq!(base64_decode("YQ=="), Some(vec![b'a']));
        assert_eq!(base64_decode("AAAAa"), None);
        assert_eq!(base64_decode("Y?"), None);
    }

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
            .find(|one| one.string("name") == Some("render_frame"))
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
        let file = parts[0].text_at("file").to_owned();
        assert!(file.ends_with(".png") && file.contains("tool-pictures"));
        assert_eq!(std::fs::read(&file).unwrap(), b"hello");
    }
}
