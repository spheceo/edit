//! `edit card` (cli_card.ts, #141): a Trello card as Edit understands it, read only: its board, list, title, labels
//! and script links, the channel Edit picks for it, and the script or edit project already made from it.
//! `--move <list>` (#187) is the one write: the relay moves the card to that list on its board.

use crate::client::Client;
use crate::commands::new::{default_channel, read_trello_card};
use crate::flags::Flags;
use crate::json::J;
use crate::words::ago_of;
use crate::{obj, out, Fail, Res};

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
        .find(|one| {
            one.get("trello").str().is_some() && one.get("trello").str() == card.get("url").str()
        })
        .or_else(|| {
            let name = card.get("name").text().to_lowercase();
            scripts
                .iter()
                .find(|one| one.get("title").text().to_lowercase() == name)
        })
}

fn text(card: &J, script: Option<&J>, project: &J, channel: Option<&J>) -> String {
    let labels: Vec<String> = card.get("labels").arr().iter().map(J::cell).collect();
    let whose = match channel {
        Some(channel)
            if card.get("channel").str().is_some()
                && card.get("channel").str() == channel.get("key").str() =>
        {
            " (the card's)"
        }
        Some(_) => " (the one Edit would pick)",
        None => "",
    };
    let mut lines = vec![
        format!("{} · {}", card.get("name").text(), card.get("url").text()),
        format!(
            "Board: {} · List: {}",
            card.get("boardName").str().unwrap_or("unknown"),
            card.get("listName").str().unwrap_or("unknown")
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
            channel.map_or_else(
                || "unknown".to_owned(),
                |channel| channel.get("title").cell()
            )
        ),
    ];
    match script {
        Some(script) => {
            let stage = script
                .get("stage")
                .str()
                .filter(|stage| !stage.is_empty())
                .map(|stage| format!(" ({stage})"))
                .unwrap_or_default();
            lines.push(format!(
                "Script: {} ({} · {}) · {}{stage} · changed {}",
                script.get("title").text(),
                script.get("short").text(),
                script.get("id").text(),
                script.get("status").text(),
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
            made.get("name").text(),
            made.get("short").text(),
            made.get("id").text()
        ));
    } else if !project.is_null() {
        lines.push(format!(
            "Project: {} ({} · {})",
            project.get("name").text(),
            project.get("short").text(),
            project.get("id").text()
        ));
    } else {
        lines.push("Project: none yet".to_owned());
    }
    lines.push(String::new());
    lines.push("Links:".to_owned());
    let links = card.get("lines").arr();
    if links.is_empty() {
        lines.push("  none found".to_owned());
    } else {
        lines.extend(links.iter().map(|line| format!("  {}", line.text())));
    }
    if let Some(problem) = card
        .get("problem")
        .str()
        .filter(|problem| !problem.is_empty())
    {
        lines.push(String::new());
        lines.push(problem.to_owned());
    }
    lines.join("\n")
}

/// `edit card <link> [--move <list>]`.
pub async fn run(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if given.want_help() {
        out(CARD_USAGE);
        return Ok(());
    }
    given.check(&["move"], CARD_USAGE)?;
    let [link] = given.rest.as_slice() else {
        return Err(Fail::new(CARD_USAGE));
    };
    let to = given.get("move");
    if given.has("move") && to.is_none() {
        return Err(Fail::new(CARD_USAGE));
    }
    if let Some(list) = to {
        let moved = client
            .api(
                "POST",
                "/api/script/trello/move",
                Some(&obj! { "link" => link.as_str(), "list" => list }),
            )
            .await?;
        let board = moved
            .get("boardName")
            .str()
            .filter(|board| !board.is_empty())
            .map(|board| format!(" on {board}"))
            .unwrap_or_default();
        out(&if given.json {
            moved.pretty()
        } else {
            format!(
                "{}: moved to {}{board}",
                moved.get("name").text(),
                moved.get("listName").text()
            )
        });
        return Ok(());
    }
    let (card, scripts, projects, channels) = tokio::join!(
        read_trello_card(client, link),
        client.api("GET", "/api/host/scripts", None),
        client.api("GET", "/api/host/projects", None),
        client.api("GET", "/api/channels", None)
    );
    let (card, scripts, projects, channels) = (card?, scripts?, projects?, channels?);
    let script = script_for_card(&card, scripts.get("scripts").arr());
    let projects = projects.get("projects").arr();
    let project = if script.is_some() {
        J::Null
    } else {
        let name = card.get("name").text().to_lowercase();
        projects
            .iter()
            .find(|one| source_is_card(one.get("script_source").str(), card.get("id").text()))
            .or_else(|| projects.iter().find(|one| one.get("name").text().to_lowercase() == name))
            .map_or(J::Null, |one| obj! { "id" => one.get("id").clone(), "short" => one.get("short").clone(), "name" => one.get("name").clone() })
    };
    let channels = channels.get("channels").arr();
    let own = card
        .get("channel")
        .str()
        .and_then(|key| {
            channels
                .iter()
                .find(|one| one.get("key").str() == Some(key))
        })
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
