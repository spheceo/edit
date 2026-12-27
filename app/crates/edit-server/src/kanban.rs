//! The team's boards in every one of Edit's chats (kanban.spheceo.com, the team's own front for Trello): an agent sees
//! where a card is and what's on it (`read_kanban`), and changes one or adds one when the person asks (`change_card`,
//! `add_card`). The bots a person talks to have the same three from the relay itself (its bots/tools.ts).
//!
//! The relay does the work (its kanban.ts: `POST /v1/kanban/<read|change|add>`, the tool's arguments as they are), as
//! the signed-in person, held to the boards Kanban gives them. What's added here is the card the chat's own work is
//! from, so nobody pastes it: an edit's by its script (`script::trello::card_of`), a script's and an idea's by their
//! sessions (`mcp::scoped::Session::card`), which also say when the tools aren't for them now.
//!
//! Declared in the edit agent's tools.json with the web's tools; `web_tools::LINKS` says when to use them.

use std::sync::Arc;

use reqwest::Method;
use serde_json::{json, Value};

use crate::mcp::registry::{Answer, Content, ToolCall};
use crate::script::trello;
use crate::App;

pub const READ: &str = "read_kanban";
pub const NAMES: [&str; 3] = [READ, "change_card", "add_card"];

/// Whether a link opens a card or a board, there or on Trello.
pub fn is_link(url: &str) -> bool {
    trello::card_id(url).is_some()
        || ["kanban.spheceo.com/b/", "trello.com/b/"]
            .iter()
            .any(|start| url.contains(start))
}

/// A card's or a board's link given to a tool that opens links, as `read_kanban` takes it.
pub fn opened(name: &str, args: &Value) -> Option<Value> {
    let url = args.get("url")?.as_str()?;
    (["read_page", "read_youtube"].contains(&name) && is_link(url)).then(|| json!({ "link": url }))
}

fn given(args: &Value, name: &str) -> bool {
    args.get(name)
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty())
}

/// Whether a call means the card the chat's work is from: none is named, nor anything else to read.
pub fn means_own(name: &str, args: &Value) -> bool {
    match name {
        READ => {
            args.get("boards") != Some(&json!(true))
                && !["link", "board", "find"]
                    .iter()
                    .any(|field| given(args, field))
        }
        "change_card" => !given(args, "card"),
        _ => false,
    }
}

/// The edit agent's: its project's card is the one its script came from.
pub async fn edit(call: ToolCall) -> Answer {
    let own = if means_own(&call.tool, &call.args) {
        trello::card_of(&call.app, &call.project)
            .await
            .map(|card| format!("https://trello.com/c/{card}"))
    } else {
        None
    };
    Ok(answer(&call.app, own.as_deref(), &call.tool, &call.args).await?)
}

/// One call, answered. `own`: the link of the card the chat's work is from.
pub async fn answer(
    app: &Arc<App>,
    own: Option<&str>,
    name: &str,
    args: &Value,
) -> Result<Vec<Content>, String> {
    let does = match name {
        READ => "read",
        "change_card" => "change",
        "add_card" => "add",
        _ => return Err(format!("There's no tool {name} here.")),
    };
    let mut body = args.as_object().cloned().unwrap_or_default();
    body.remove("project_id");
    body.remove("boards");
    if means_own(name, args) {
        match own {
            Some(card) => {
                body.insert(
                    if name == READ { "link" } else { "card" }.to_owned(),
                    json!(card),
                );
            }
            None if name == READ => {}
            None => {
                return Err("This work isn't from a card, as far as Edit knows. Give the card's link: read_kanban finds it (find, with words from its name).".to_owned());
            }
        }
    }
    let said = trello::trello(
        app,
        Method::POST,
        &format!("/v1/kanban/{does}"),
        Some(&Value::Object(body)),
    )
    .await
    .map_err(|(status, value)| {
        let why = trello::refusal(status, &value);
        crate::diag::warn("kanban", &format!("{name} was refused ({status})"));
        why
    })?;
    Ok(vec![Content::Text(said.to_string())])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_that_names_nothing_means_the_works_own_card() {
        assert!(means_own(READ, &json!({ "project_id": "p1" })));
        assert!(means_own("change_card", &json!({ "move_to": "Done" })));
        for args in [
            json!({ "boards": true }),
            json!({ "link": "https://trello.com/c/AbCdEf12" }),
            json!({ "board": "Cases" }),
            json!({ "find": "a case" }),
        ] {
            assert!(!means_own(READ, &args), "{args}");
        }
        assert!(!means_own(
            "change_card",
            &json!({ "card": "https://trello.com/c/AbCdEf12" })
        ));
        assert!(!means_own("add_card", &json!({ "name": "A case" })));
    }

    #[test]
    fn cards_and_boards_are_links_to_open_here() {
        for link in [
            "https://kanban.spheceo.com/b/BoArD123/a-board?card=AbCdEf12",
            "https://kanban.spheceo.com/b/BoArD123/a-board",
            "https://trello.com/b/BoArD123",
            "https://trello.com/c/AbCdEf12/1-a-card",
        ] {
            assert!(is_link(link), "{link}");
        }
        assert!(!is_link("https://trello.com/pricing"));
    }
}
