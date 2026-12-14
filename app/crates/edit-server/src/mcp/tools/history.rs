//! The agent's view of a project's changes (changes.ts's tools): `edit_history`, the newest changes with who made each
//! as the reader sees it, and `undo_changes`, chosen changes (or everything after a revision) taken back as one new
//! change, through S1's change log (`crate::changes`). Versions kept aside (`kept`) aren't kept by this server yet.

use serde_json::Value;

use crate::changes::{self, Change, Undo};
use crate::mcp::registry::{int_of, text, Answer, Caller, ToolCall};

/// Who made a change, as `reader` reads it (changes.ts `whoMade`).
pub fn who_made(one: &Change, reader: &Caller) -> String {
    match one.by.as_str() {
        "person" => "the person".to_owned(),
        "agent" => match one.client.as_deref() {
            None => "you".to_owned(),
            Some(client) if client == reader.key => "you".to_owned(),
            Some("edit") => "Edit's agent".to_owned(),
            Some(client) => format!("another agent ({client}, over MCP)"),
        },
        other => format!("Edit ({other})"),
    }
}

/// HH:MM:SS of a time, in this computer's zone.
fn clock(at: u64) -> String {
    crate::events::clock(at)
}

/// The newest `count` changes, newest first (changes.ts `history`).
pub fn history(list: &[Change], count: usize, reader: &Caller) -> String {
    if list.is_empty() {
        return "No changes kept yet for this project.".to_owned();
    }
    let lines: Vec<String> = list
        .iter()
        .rev()
        .take(count)
        .map(|one| {
            let who = if one.by == "agent" {
                format!(
                    "{} ({})",
                    who_made(one, reader),
                    one.tool.as_deref().unwrap_or("a tool")
                )
            } else {
                who_made(one, reader)
            };
            format!("- rev {}, {}, {who}: {}", one.rev, clock(one.at), one.what)
        })
        .collect();
    format!(
        "The newest changes (undo_changes takes their revs):\n{}",
        lines.join("\n")
    )
}

pub async fn edit_history(call: ToolCall) -> Answer {
    let count = call
        .args
        .get("count")
        .and_then(int_of)
        .map_or(15, |count| count.clamp(1, 100));
    let list = call.app.store.changes.of(&call.project);
    Ok(text(history(
        &list,
        usize::try_from(count).unwrap_or(15),
        &call.caller,
    )))
}

pub async fn undo_changes(call: ToolCall) -> Answer {
    let revs: Option<Vec<u64>> = call.args.get("revs").and_then(Value::as_array).map(|revs| {
        revs.iter()
            .filter_map(int_of)
            .filter_map(|rev| u64::try_from(rev).ok())
            .collect()
    });
    let back_to = call
        .args
        .get("back_to")
        .and_then(int_of)
        .and_then(|rev| u64::try_from(rev).ok());
    if let Some(kept) = call.string("kept") {
        if revs.is_some() || back_to.is_some() {
            return Err("give kept alone, not with revs or back_to".into());
        }
        return Err(format!("no version kept aside named {kept}").into());
    }
    if call.app.store.get(&call.project).is_none() {
        return Err("no such project".into());
    }
    let which = match back_to {
        Some(rev) => Undo::BackTo(rev),
        None => Undo::Revs(revs.unwrap_or_default()),
    };
    let tool = call.clone();
    let said = super::common::blocking(move || {
        changes::as_call(&tool.tool, &tool.caller.key, || {
            changes::undo(&tool.app.store, &tool.project, which, crate::mcp::ORIGIN)
        })
    })
    .await
    .map_err(|error| {
        error
            .replace(" (agent)", " (you)")
            .replace(", or go back to ", ", or go back_to ")
    })?;
    Ok(text(said.replace(
        "It's one new change: it can be undone too.",
        "It's one new change: undo_changes takes it back too.",
    )))
}
