//! `edit done` (cli_done.ts, #130): Home's own Done state from the command line. Marking a project done sets
//! `edit:<project>` in Later (the same row Home's Done button sets); `--undo` moves it back. When the project came
//! from a script, the script's row is marked too, so `edit scripts` says it. If the project carries the
//! Trello card it started from, the server moves the card to its board's Done or Published list when there is one
//! (#187); with neither, it stays where it is. A script with no edit is done by itself (#203): `script:<id>`, the row
//! Home's own Done button sets on it.

use crate::client::Client;
use crate::flags::Flags;
use crate::json::J;
use crate::{obj, out, Fail, Res};

pub const DONE_USAGE: &str = "usage: edit done <project|script|review link> [--undo] [--json]";

fn mark(key: &str, undo: bool) -> J {
    if undo {
        obj! { "key" => key, "back" => true }
    } else {
        obj! { "key" => key, "done" => true }
    }
}

/// A script no edit was made from, marked done (or reopened) by itself.
async fn script_done(client: &Client, script: &J, undo: bool, json: bool) -> Res<()> {
    let id = script.get("id").text();
    client
        .api(
            "POST",
            "/api/later",
            Some(&mark(&format!("script:{id}"), undo)),
        )
        .await?;
    let title = script.get("title").text();
    if json {
        out(&obj! { "script" => id, "name" => title, "done" => !undo }.pretty());
    } else {
        out(&format!(
            "{title} ({}, script): {}",
            script.get("short").text(),
            if undo { "reopened" } else { "done" }
        ));
    }
    Ok(())
}

/// `edit done <ref> [--undo]`.
pub async fn run(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if given.want_help() {
        out(DONE_USAGE);
        return Ok(());
    }
    given.check(&["undo"], DONE_USAGE)?;
    let [reference] = given.rest.as_slice() else {
        return Err(Fail::new(DONE_USAGE));
    };
    let undo = given.has("undo");
    let project = match client.resolve_project(reference).await {
        Ok(project) => project,
        Err(why) => {
            return match client.resolve_script(reference).await {
                Ok(script) if script.get("editProject").is_null() => {
                    script_done(client, &script, undo, given.json).await
                }
                _ => Err(why),
            }
        }
    };
    let marked = client
        .api(
            "POST",
            "/api/later",
            Some(&mark(&format!("edit:{}", project.id), undo)),
        )
        .await?;
    let scripts = client
        .api("GET", "/api/host/scripts", None)
        .await
        .unwrap_or(J::Null);
    let script = scripts
        .get("scripts")
        .arr()
        .iter()
        .find(|one| one.get("editProject").get("id").str() == Some(project.id.as_str()))
        .map(|one| one.get("id").cell());
    if let Some(script) = &script {
        let _ = client
            .api(
                "POST",
                "/api/later",
                Some(&mark(&format!("script:{script}"), undo)),
            )
            .await;
    }
    let moved = marked
        .get("trello")
        .get("listName")
        .str()
        .map(str::to_owned);
    let problem = marked.get("trello").get("problem").str().map(str::to_owned);
    if given.json {
        out(&obj! { "project" => project.id.as_str(), "name" => project.name.as_str(), "done" => !undo, "script" => script, "trelloMovedTo" => moved, "trelloMoveProblem" => problem }.pretty());
    } else {
        let moved = moved
            .map(|list| format!("; Trello card moved to {list}"))
            .unwrap_or_default();
        let problem = problem
            .map(|why| format!("; Trello card not moved: {why}"))
            .unwrap_or_default();
        out(&format!(
            "{} ({}): {}{moved}{problem}",
            project.name,
            project.short,
            if undo { "reopened" } else { "done" }
        ));
    }
    Ok(())
}
