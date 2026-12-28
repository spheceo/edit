//! `edit card` (cli_card.ts, #141): a Trello card as Edit understands it, read only: its board, list, title, labels
//! and script links, the channel Edit picks for it, and the script or edit project already made from it.
//! `--move <list>` (#187) is the one write: the relay moves the card to that list on its board.

use crate::client::Client;
use crate::commands::new::{default_channel, read_trello_card};
use crate::flags::Flags;
use crate::json::J;
use crate::words::ago_of;
use crate::{obj, out, Res};

pub const CARD_USAGE: &str =
    "usage: edit card <trello or kanban card url> [--move <list name>] [--json]";

/// The id in a card's link, on Trello (`trello.com/c/<id>`) or the team's Kanban, whose cards go by Trello's ids
/// (`kanban.spheceo.com/b/<board>/<name>?card=<id>`). The server's own rule (script/trello.rs `card_id`).
pub fn card_id(link: &str) -> Option<&str> {
    let after = |start: &str| link.split_once(start).map(|(_, rest)| rest);
    let id = after("trello.com/c/").or_else(|| {
        let page = after("kanban.spheceo.com/b/")?;
        let (_, query) = page.split_whitespace().next()?.split_once('?')?;
        query
            .split(['&', '#'])
            .find_map(|part| part.strip_prefix("card="))
    })?;
    id.split(|char: char| !char.is_ascii_alphanumeric())
        .next()
        .filter(|id| !id.is_empty())
}

/// Whether a project's script source is the card `id` (the slug after the id is optional).
pub fn source_is_card(source: Option<&str>, id: &str) -> bool {
    let Some(source) = source else { return false };
    if id.is_empty() {
        return false;
    }
    card_id(source).is_some_and(|on| on.eq_ignore_ascii_case(id))
}

/// The script made from `card`: first by the card link saved on it, then (older scripts) by its exact title.
pub fn script_for_card<'a>(card: &J, scripts: &'a [J]) -> Option<&'a J> {
    scripts
        .iter()
        .find(|one| one.string("trello").is_some() && one.string("trello") == card.string("url"))
        .or_else(|| {
            let name = card.text_at("name").to_lowercase();
            scripts
                .iter()
                .find(|one| one.text_at("title").to_lowercase() == name)
        })
}

fn text(card: &J, script: Option<&J>, project: &J, channel: Option<&J>) -> String {
    let labels: Vec<String> = card.items("labels").iter().map(J::cell).collect();
    let whose = match channel {
        Some(channel)
            if card.string("channel").is_some()
                && card.string("channel") == channel.string("key") =>
        {
            " (the card's)"
        }
        Some(_) => " (the one Edit would pick)",
        None => "",
    };
    let mut lines = vec![
        format!("{} · {}", card.text_at("name"), card.text_at("url")),
        format!(
            "Board: {} · List: {}",
            card.string("boardName").unwrap_or("unknown"),
            card.string("listName").unwrap_or("unknown")
        ),
        format!(
            "Labels: {}",
            if labels.is_empty() {
                "none".to_owned()
            } else {
                labels.join(", ")
            }
        ),
        format!(
            "Channel: {}{whose}",
            channel.map_or_else(|| "unknown".to_owned(), |channel| channel.cell_at("title"))
        ),
    ];
    match script {
        Some(script) => {
            let stage = script
                .string("stage")
                .filter(|stage| !stage.is_empty())
                .map(|stage| format!(" ({stage})"))
                .unwrap_or_default();
            lines.push(format!(
                "Script: {} ({} · {}) · {}{stage} · changed {}",
                script.text_at("title"),
                script.text_at("short"),
                script.text_at("id"),
                script.text_at("status"),
                ago_of(script.get("updatedAt"))
            ));
        }
        None => lines.push("Script: none yet".to_owned()),
    }
    let made = script
        .map(|script| script.get("editProject"))
        .filter(|made| !made.is_null());
    if let Some(made) = made {
        lines.push(format!(
            "Project: {} ({} · {})",
            made.text_at("name"),
            made.text_at("short"),
            made.text_at("id")
        ));
    } else if !project.is_null() {
        lines.push(format!(
            "Project: {} ({} · {})",
            project.text_at("name"),
            project.text_at("short"),
            project.text_at("id")
        ));
    } else {
        lines.push("Project: none yet".to_owned());
    }
    lines.push(String::new());
    lines.push("Links:".to_owned());
    let links = card.items("lines");
    if links.is_empty() {
        lines.push("  none found".to_owned());
    } else {
        lines.extend(links.iter().map(|line| format!("  {}", line.text())));
    }
    if let Some(problem) = card.string("problem").filter(|problem| !problem.is_empty()) {
        lines.push(String::new());
        lines.push(problem.to_owned());
    }
    lines.join("\n")
}

/// `edit card <link> [--move <list>]`.
pub async fn run(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    check_flags!(given, CARD_USAGE, &["move"]);
    let [link] = given.positionals(CARD_USAGE)?;
    let to = given.get("move");
    edit_formats::reject_if(given.has("move") && to.is_none(), CARD_USAGE)?;
    if let Some(list) = to {
        let moved = client
            .post(
                "/api/script/trello/move",
                &obj! { "link" => link.as_str(), "list" => list },
            )
            .await?;
        let board = moved
            .string("boardName")
            .filter(|board| !board.is_empty())
            .map(|board| format!(" on {board}"))
            .unwrap_or_default();
        out(&if given.json {
            moved.pretty()
        } else {
            format!(
                "{}: moved to {}{board}",
                moved.text_at("name"),
                moved.text_at("listName")
            )
        });
        return Ok(());
    }
    let (card, scripts, projects, channels) = tokio::join!(
        read_trello_card(client, link),
        client.get("/api/host/scripts"),
        client.get("/api/host/projects"),
        client.get("/api/channels")
    );
    let (card, scripts, projects, channels) = (card?, scripts?, projects?, channels?);
    let script = script_for_card(&card, scripts.items("scripts"));
    let projects = projects.items("projects");
    let project = if script.is_some() {
        J::Null
    } else {
        let name = card.text_at("name").to_lowercase();
        projects
            .iter()
            .find(|one| source_is_card(one.string("script_source"), card.text_at("id")))
            .or_else(|| projects.iter().find(|one| one.text_at("name").to_lowercase() == name))
            .map_or(J::Null, |one| obj! { "id" => one.get("id").clone(), "short" => one.get("short").clone(), "name" => one.get("name").clone() })
    };
    let channels = channels.items("channels");
    let own = card
        .string("channel")
        .and_then(|key| channels.iter().find(|one| one.string("key") == Some(key)))
        .cloned();
    let rows: Vec<J> = projects
        .iter()
        .map(|one| obj! { "id" => one.get("id").clone(), "channel" => one.get("channel").clone() })
        .collect();
    let picked = own.or_else(|| default_channel(channels, &rows).map(|(channel, _)| channel));
    if given.json {
        out(&obj! { "card" => card.clone(), "script" => script.cloned().unwrap_or(J::Null), "project" => project, "channel" => picked.unwrap_or(J::Null) }.pretty());
    } else {
        out(&text(&card, script, &project, picked.as_ref()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_move_without_a_list_reports_usage_before_contacting_the_server() {
        let client = Client::new(0, "", Some(false));
        let error = run(
            &client,
            &["https://trello.com/c/AbC123".into(), "--move".into()],
        )
        .await
        .unwrap_err();
        assert_eq!(
            error,
            crate::Fail {
                message: CARD_USAGE.into(),
                code: 2,
                status: None
            }
        );
    }

    #[test]
    fn knows_a_card_link() {
        assert!(source_is_card(
            Some("https://trello.com/c/AbC123/42-a-title"),
            "AbC123"
        ));
        assert!(source_is_card(
            Some("https://trello.com/c/abc123"),
            "AbC123"
        ));
        assert!(!source_is_card(
            Some("https://trello.com/c/AbC1234"),
            "AbC123"
        ));
        assert!(!source_is_card(None, "AbC123"));
        assert!(source_is_card(
            Some("https://kanban.spheceo.com/b/BoArD123/a-board?card=AbC123"),
            "AbC123"
        ));
        assert_eq!(
            card_id("https://kanban.spheceo.com/b/BoArD123/a-board"),
            None
        );
    }
}
