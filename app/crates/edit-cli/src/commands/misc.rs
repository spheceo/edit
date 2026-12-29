//! The small commands: `edit serve` (the server program itself), `edit mcp` (how an outside agent reaches Edit),
//! `edit answer` (what an import asks, cli_project.ts) and `edit import` (footage into a project, cli_import.ts).

use std::path::Path;
use std::time::{Duration, Instant};

use crate::client::{Client, Project};
use crate::flags::Flags;
use crate::host::{no_server, server_program};
use crate::json::J;
use crate::short_id::encode;
use crate::table::Progress;
use crate::{err, obj, out, Fail, Res};

/// `edit serve …`: the server program (edit-server beside this edit, else the installed one) in this process's
/// place, with the same arguments; this command never serves anything itself.
pub fn serve(_client: &Client, args: &[String]) -> Res<()> {
    use std::os::unix::process::CommandExt;
    let program = server_program().ok_or_else(|| Fail::new(no_server()))?;
    let (first, more) = program
        .split_first()
        .ok_or_else(|| Fail::new(no_server()))?;
    let error = std::process::Command::new(first)
        .args(more)
        .args(args)
        .exec();
    Err(Fail::new(format!("couldn't start {first}: {error}")))
}

/// How an outside agent (Claude Code, Codex) registers Edit's MCP server, pinned to `project` when given.
pub fn mcp_text(port: u16, project: Option<&Project>) -> String {
    let url = match project {
        Some(project) => format!(
            "http://127.0.0.1:{port}/mcp?project={}",
            encode(&project.id)
        ),
        None => format!("http://127.0.0.1:{port}/mcp"),
    };
    let note = match project {
        Some(project) if !project.name.is_empty() => {
            format!(" (pinned to \"{}\" ({}))", project.name, project.id)
        }
        Some(project) => format!(" (pinned to {})", project.id),
        None => String::new(),
    };
    format!(
        "Start the editor with `edit serve`, then register it once{note}:\n\n  claude mcp add --transport http edit {url}\n  codex mcp add edit --url {url}\n\nStart an external agent session with `get_project_brief` (or `edit brief <id>` / the `edit_project` prompt)\nto inherit the channel's lessons, add-ons, memories, skills and effects folder, then call `finish_edit`\n(or `edit finish <id>`) when done. Edits appear live in the open project."
    )
}

/// `edit mcp [--project <id>]`.
pub async fn mcp(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    let project = match given.get("project") {
        Some(scope) => Some(client.resolve_project(&scope).await?),
        None => None,
    };
    out(&mcp_text(client.port, project.as_ref()));
    Ok(())
}

const ANSWER_USAGE: &str =
    "usage: edit answer <project> <question> <value>  (edit project <p> lists its questions)";

/// `edit answer <project> <question> <value>`: what a project's import asks, answered.
pub async fn answer(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    check_flags!(given, ANSWER_USAGE, &[]);
    let [project, question, value @ ..] = given.rest.as_slice() else {
        return Err(Fail::new(ANSWER_USAGE));
    };
    edit_formats::reject_if(value.is_empty(), ANSWER_USAGE)?;
    let found = client.resolve_project(project).await?;
    let done = client
        .post(
            &format!("/api/host/projects/{}/answer", encode(&found.id)),
            &obj! { "question" => question.as_str(), "value" => value.join(" ") },
        )
        .await?;
    say!(
        given.json,
        done,
        format!("{} ({}): {}", found.name, found.short, done.text_at("done"))
    );
    Ok(())
}

const IMPORT_USAGE: &str =
    "usage: edit import <project> <file|folder|Drive link>… [--place] [--defer-previews] [--machine <name|id>] [--json]";

/// A Drive download of a whole folder can take long: the call waits this long for it.
const IMPORT: Duration = Duration::from_secs(3 * 3600);

/// `edit import <id> <file|folder|link>… [--place]`: footage into a project, as the window's file browser brings it
/// (files and folders on this machine, or a Google Drive link downloaded here first). What it added is printed, a
/// line each, and what it couldn't on stderr (exit 1); how long it's been goes to stderr while it works.
/// A script importing local files with no viewer can leave video previews to the first open.
pub async fn import(client: &Client, args: &[String]) -> Res<()> {
    import_given(client, args)
        .await
        .map_err(Fail::command_error)
}

async fn import_given(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    check_flags!(given, IMPORT_USAGE, &["place", "defer-previews"]);
    let [query, things @ ..] = given.rest.as_slice() else {
        return Err(Fail::new(IMPORT_USAGE));
    };
    edit_formats::reject_if(things.is_empty(), IMPORT_USAGE)?;
    let is_link = |one: &str| {
        let lower = one.to_lowercase();
        lower.starts_with("http://") || lower.starts_with("https://")
    };
    let links: Vec<&String> = things.iter().filter(|one| is_link(one)).collect();
    let here = std::env::current_dir().unwrap_or_default();
    let paths: Vec<String> = things
        .iter()
        .filter(|one| !is_link(one))
        .map(|one| here.join(one).to_string_lossy().into_owned())
        .collect();
    let missing: Vec<&str> = paths
        .iter()
        .filter(|one| !Path::new(one).exists())
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        return Err(Fail::new(format!("not here: {}", missing.join(", "))));
    }
    let found = client.resolve_project(query).await?;
    let at = format!("/api/projects/{}", encode(&found.id));
    let place = given.has("place");
    let defer = given.has("defer-previews");
    if defer && (client.remote() || !links.is_empty()) {
        return Err(Fail::new(
            "--defer-previews requires local files or folders on this computer",
        ));
    }
    let mut calls: Vec<(String, J)> = Vec::new();
    if !paths.is_empty() && !client.remote() {
        let mut body =
            obj! { "paths" => J::Arr(paths.iter().map(J::from).collect()), "place" => place };
        if defer {
            body.set("defer_previews", J::from(true));
        }
        calls.push((format!("{at}/import"), body));
    }
    for url in links {
        calls.push((
            format!("{at}/import-drive"),
            obj! { "url" => url.as_str(), "place" => place },
        ));
    }
    let mut bar = Progress::new();
    let began = Instant::now();
    let mut done: Vec<J> = Vec::new();
    if client.remote() {
        for path in super::transfer::files(&paths)? {
            let call = super::transfer::upload(client, &at, &path, place);
            tokio::pin!(call);
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            loop {
                tokio::select! {
                    answer = &mut call => {
                        bar.end();
                        done.push(answer?);
                        break;
                    }
                    _ = tick.tick() => bar.say(None, &format!("sending {} · {} s", path.file_name().unwrap_or_default().to_string_lossy(), began.elapsed().as_secs())),
                }
            }
        }
    }
    let mut failed: Option<Fail> = None;
    for (path, body) in &calls {
        let call = client.api_wait("POST", path, Some(body), IMPORT);
        tokio::pin!(call);
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.tick().await;
        let answered = loop {
            tokio::select! {
                answered = &mut call => break answered,
                _ = tick.tick() => bar.say(None, &format!("importing into {} · {} s", found.name, began.elapsed().as_secs())),
            }
        };
        match answered {
            Ok(one) => done.push(one),
            Err(error) => {
                failed = Some(error);
                break;
            }
        }
    }
    bar.end();
    if let Some(error) = failed {
        return Err(error);
    }
    let media = done
        .last()
        .map(|one| one.get("project").items("media").to_vec())
        .unwrap_or_default();
    let name_of = |id: &str| {
        media
            .iter()
            .find(|one| one.string("id") == Some(id))
            .map_or_else(|| id.to_owned(), |one| one.cell_at("name"))
    };
    let added: Vec<J> = done
        .iter()
        .flat_map(|one| {
            one.items("added")
                .iter()
                .map(|id| obj! { "id" => id.text(), "name" => name_of(id.text()) })
        })
        .collect();
    let files: Vec<J> = done
        .iter()
        .filter_map(|one| one.string("file").map(J::from))
        .collect();
    let errors: Vec<String> = done
        .iter()
        .flat_map(|one| one.items("errors").iter().map(J::cell))
        .collect();
    if given.json {
        let mut result = obj! { "project" => found.id.as_str(), "added" => J::Arr(added.clone()), "errors" => J::Arr(errors.iter().map(J::from).collect()) };
        if !files.is_empty() {
            result.set("files", J::Arr(files));
        }
        out(&result.pretty());
    } else {
        for one in &added {
            out(one.text_at("name"));
        }
        for error in &errors {
            err(&format!("edit: {error}"));
        }
        for file in &files {
            out(file.text());
        }
        if added.is_empty() && files.is_empty() && errors.is_empty() {
            err("edit: nothing new: it has these already");
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(Fail::silent(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_how_to_reach_edit_over_mcp() {
        let project = Project {
            id: "p1-2".to_owned(),
            short: "abcde".to_owned(),
            name: "Cut".to_owned(),
        };
        let text = mcp_text(7700, Some(&project));
        assert!(text.contains(
            "claude mcp add --transport http edit http://127.0.0.1:7700/mcp?project=p1-2"
        ));
        assert!(text.contains("(pinned to \"Cut\" (p1-2))"));
        assert!(mcp_text(7710, None).contains("http://127.0.0.1:7710/mcp\n"));
    }
}
