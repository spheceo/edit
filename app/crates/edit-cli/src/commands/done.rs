//! `edit done` (cli_done.ts, #130): Home's own Done state from the command line. Marking a project done sets
//! `edit:<project>` in Later (the same row Home's Done button sets); `--undo` moves it back. When the project came
//! from a Writer script, the script's row is marked too, so `edit scripts` says it. If the project carries the
//! Trello card it started from, the server moves the card to its board's Done or Published list when there is one
//! (#187); with neither, it stays where it is.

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
    let project = client.resolve_project(reference).await?;
    let undo = given.has("undo");
    let marked = client
        .api(
            "POST",
            "/api/later",
            Some(&mark(&format!("edit:{}", project.id), undo)),
        )
        .await?;
    let scripts = client
        .api("GET", "/api/host/writer-scripts", None)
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
