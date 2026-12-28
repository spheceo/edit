//! Each workspace's board (Interrogation's, bodycam's Raw Channels), or a channel's own (pasted on its page), through
//! the relay, which holds the Trello key and writes only to the repackaging lanes (ideas/board.ts): the cards that
//! already have a video, the titles the team approved, where a sent card is now, the cards waiting on changes, and an
//! idea's card written as the board writes one (Titles, Thumbnail Guide, Case).

use crate::fields::Fields as _;
pub use crate::http::uri::component as encode;
use std::collections::HashMap;
use std::time::Duration;

use axum::http::Method;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};

use super::policy::clean_title;
use super::types::{footage_line, Card, Comment, Duplicate, Idea};
use crate::patterns::replaced;
use crate::re;
use crate::team_docs::{now, Failure};
use crate::{channels, App};

/// Which board: a channel's own when it has one (pasted on its page), else the workspace's.
#[derive(Clone, Debug, PartialEq)]
pub struct Where {
    pub workspace: String,
    pub channel: Option<String>,
}

pub fn in_workspace(workspace: &str) -> Where {
    Where {
        workspace: workspace.to_owned(),
        channel: None,
    }
}

/// Whether a channel has its own board (its page's `trello`).
pub fn has_board(app: &App, channel: &str) -> bool {
    app.channels.known().iter().any(|one| {
        channels::key_of(one) == channel && one.get("trello").is_some_and(|board| !board.is_null())
    })
}

/// An idea's board: where its card went when it was sent; before that, its channel's when the channel has one, else
/// its workspace's.
pub fn where_of(app: &App, idea: &Idea) -> Where {
    if let Some(card) = &idea.card {
        return Where {
            workspace: idea.workspace.clone(),
            channel: card.channel.clone(),
        };
    }
    let channel = idea
        .channel
        .clone()
        .filter(|channel| has_board(app, channel));
    Where {
        workspace: idea.workspace.clone(),
        channel,
    }
}

fn on(at: &Where) -> String {
    match &at.channel {
        Some(channel) => format!("channel={}", encode(channel)),
        None => format!("workspace={}", at.workspace),
    }
}

fn named(at: &Where) -> Map<String, Value> {
    let mut out = Map::new();
    match &at.channel {
        Some(channel) => out.insert("channel".to_owned(), json!(channel)),
        None => out.insert("workspace".to_owned(), json!(at.workspace)),
    };
    out
}

fn tag(at: &Where) -> String {
    at.channel.clone().unwrap_or_else(|| at.workspace.clone())
}

/// What was read of the boards a while: Home asks every few seconds, and many runs ask at once.
#[derive(Default)]
pub struct Kept(Mutex<HashMap<String, (i64, Value)>>);

impl Kept {
    /// Forgets what was read (after a send or an update).
    pub fn forget(&self) {
        self.0.lock().clear();
    }
}

async fn shared(
    app: &App,
    key: String,
    ms: i64,
    route: String,
    body: Option<Value>,
    feature: &str,
    secs: u64,
) -> Result<Value, Failure> {
    if let Some((at, value)) = app.ideas.board.0.lock().get(&key) {
        if now() - at < ms {
            return Ok(value.clone());
        }
    }
    let method = if body.is_some() {
        Method::POST
    } else {
        Method::GET
    };
    let value = app
        .relay
        .json(
            method,
            &route,
            body.as_ref(),
            feature,
            Duration::from_secs(secs),
        )
        .await?;
    app.ideas.board.0.lock().insert(key, (now(), value.clone()));
    Ok(value)
}

/// A board's lanes (where a card is sent): `{key, name}`.
pub async fn lanes(app: &App, at: &Where) -> Result<Vec<Value>, Failure> {
    let found = shared(
        app,
        format!("{}:lanes", tag(at)),
        3_600_000,
        format!("/v1/ideas/lanes?{}", on(at)),
        None,
        "the board's lanes",
        30,
    )
    .await?;
    Ok(found.items("lanes").to_vec())
}

/// The cards anywhere on the board that already have these videos, by video id.
pub async fn duplicates(
    app: &App,
    ids: &[String],
    at: &Where,
) -> Result<Map<String, Value>, Failure> {
    if ids.is_empty() {
        return Ok(Map::new());
    }
    let mut body = named(at);
    body.insert(
        "ids".to_owned(),
        json!(ids.iter().take(50).collect::<Vec<_>>()),
    );
    let found = app
        .relay
        .json(
            Method::POST,
            "/v1/ideas/trello/duplicates",
            Some(&Value::Object(body)),
            "the board's duplicates",
            Duration::from_secs(60),
        )
        .await?;
    Ok(found.object("found").cloned().unwrap_or_default())
}

/// Check again at each decision: the board may have changed since we made
/// the idea. When several links match, show the first source in the idea.
pub(crate) async fn check_duplicate(
    app: &App,
    idea: &Idea,
    by: &str,
) -> Result<Option<String>, Failure> {
    let ids: Vec<_> = idea
        .sources
        .iter()
        .filter_map(|s| s.video_id().map(str::to_owned))
        .collect();
    let hits = duplicates(app, &ids, &where_of(app, idea)).await?;
    let Some(hit) = ids
        .iter()
        .find_map(|id| hits.get(id))
        .or_else(|| hits.values().next())
    else {
        return Ok(None);
    };
    let duplicate = Duplicate {
        card_id: hit.text("cardId").to_owned(),
        name: hit.text("name").to_owned(),
        url: hit.text("url").to_owned(),
        list: hit.text("list").to_owned(),
    };
    let list = if duplicate.list.is_empty() {
        "archived"
    } else {
        &duplicate.list
    };
    let said = format!(
        "It's already on the board as “{}” ({list}).",
        duplicate.name
    );
    app.ideas
        .docs
        .edit(&idea.id, by, move |fresh| {
            fresh.duplicate = Some(duplicate.clone());
            Ok(true)
        })
        .await?;
    Ok(Some(said))
}

/// An approved title: `{id, title, list, url, cover}`.
pub struct Approved {
    pub title: String,
    pub url: String,
    pub cover: Option<String>,
}

/// The titles the team approved, newest first.
pub async fn approved(app: &App, at: &Where) -> Result<Vec<Approved>, Failure> {
    let found = shared(
        app,
        format!("{}:approved", tag(at)),
        600_000,
        format!("/v1/ideas/trello/approved?{}", on(at)),
        None,
        "the approved titles",
        60,
    )
    .await?;
    Ok(found
        .items("titles")
        .to_vec()
        .iter()
        .map(|one| Approved {
            title: one.text("title").to_owned(),
            url: one.text("url").to_owned(),
            cover: one.owned_string("cover"),
        })
        .collect())
}

/// Where each sent card is now: `{cardId: {list, closed, approved, changes, missing}}`.
pub async fn where_cards(
    app: &App,
    cards: &[String],
    at: &Where,
) -> Result<Map<String, Value>, Failure> {
    let mut ids: Vec<String> = cards
        .iter()
        .filter(|id| {
            id.len() == 24
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
        .cloned()
        .collect();
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        return Ok(Map::new());
    }
    let mut body = named(at);
    body.insert(
        "cards".to_owned(),
        json!(ids.iter().take(300).collect::<Vec<_>>()),
    );
    let found = shared(
        app,
        format!("{}:where:{}", tag(at), ids.join(",")),
        60_000,
        "/v1/ideas/trello/where".to_owned(),
        Some(Value::Object(body)),
        "the board",
        60,
    )
    .await?;
    Ok(found.object("places").cloned().unwrap_or_default())
}

/// The lanes' cards waiting on changes, with their comments.
pub async fn changes(app: &App, at: &Where) -> Result<Vec<Value>, Failure> {
    let found = shared(
        app,
        format!("{}:changes", tag(at)),
        60_000,
        format!("/v1/ideas/trello/changes?{}", on(at)),
        None,
        "the board's changes",
        90,
    )
    .await?;
    Ok(found.items("cards").to_vec())
}

/// One card, whole: `{id, name, url, list, comments, cover, desc, closed, changes, attachments}`.
pub async fn card(app: &App, id: &str, at: &Where) -> Result<Value, Failure> {
    Ok(app
        .relay
        .json(
            Method::GET,
            &format!("/v1/ideas/trello/card?card={}&{}", encode(id), on(at)),
            None,
            "the card",
            Duration::from_secs(60),
        )
        .await?)
}

/// A card's comments as an idea keeps them.
pub fn comments_of(card: &Value) -> Vec<Comment> {
    card.items("comments")
        .to_vec()
        .iter()
        .map(|one| Comment {
            id: one.text("id").to_owned(),
            text: one.text("text").to_owned(),
            author: one.text("author").to_owned(),
            at: one.text("at").to_owned(),
        })
        .collect()
}

fn main_title(idea: &Idea) -> Option<&str> {
    idea.main
        .as_deref()
        .filter(|name| idea.titles.iter().any(|t| t.text == *name))
        .or_else(|| idea.titles.first().map(|t| t.text.as_str()))
}

/// The titles in the order the card lists them: the main one (its name) first.
pub fn ordered_titles(idea: &Idea) -> Vec<String> {
    let Some(main) = main_title(idea) else {
        return Vec::new();
    };
    std::iter::once(main.to_owned())
        .chain(
            idea.titles
                .iter()
                .filter(|t| t.text != main)
                .map(|t| t.text.clone()),
        )
        .collect()
}

/// The card's description, as the board writes one: the summary when there is one, Titles, Thumbnail Guide (its
/// pictures where the `[image]` lines are), Case, and Footage.
pub fn card_text(idea: &Idea) -> String {
    let mut lines: Vec<String> = Vec::new();
    if !idea.summary.trim().is_empty() {
        lines.push(format!("Summary: {}", idea.summary.trim()));
        lines.push(String::new());
    }
    lines.push("Titles:".to_owned());
    lines.extend(ordered_titles(idea).iter().map(|one| format!("- {one}")));
    lines.push(String::new());
    lines.push("Thumbnail Guide:".to_owned());
    lines.push(idea.thumbnail_guide.trim().to_owned());
    lines.extend(idea.images.iter().map(|_| "[image]".to_owned()));
    lines.push(String::new());
    lines.push("Case:".to_owned());
    lines.extend(idea.sources.iter().map(|one| one.url().to_owned()));
    lines.push(String::new());
    if !idea.footage.is_empty() {
        lines.push("Footage:".to_owned());
        lines.extend(idea.footage.iter().map(footage_line));
    }
    lines.join("\n").trim().to_owned()
}

/// The idea's pictures as the relay takes them: the cover first.
pub fn card_images(idea: &Idea) -> Vec<Value> {
    idea.images
        .iter()
        .map(|one| match &one.key {
            Some(key) => json!({ "name": one.name, "key": key }),
            None => json!({ "name": one.name, "url": one.url }),
        })
        .collect()
}

/// Both writes send the same name, description and pictures. Only sending
/// chooses a lane. Retrying an interrupted send can carry an existing card id.
async fn write_card(app: &App, idea: &Idea, lane: Option<&str>) -> Result<(Value, Where), Failure> {
    if lane.is_none() && idea.card.is_none() {
        return Err(Failure::Said(
            "This idea isn't on the board yet.".to_owned(),
        ));
    }
    let Some(name) = main_title(idea) else {
        return Err(Failure::Said(
            "Write a title first: the main one names the card.".to_owned(),
        ));
    };
    let at = where_of(app, idea);
    let mut body = named(&at);
    let route = if let Some(lane) = lane {
        body.insert("lane".to_owned(), json!(lane));
        "/v1/ideas/trello/send"
    } else {
        "/v1/ideas/trello/update"
    };
    if let Some(card) = &idea.card {
        body.insert("cardId".to_owned(), json!(card.card_id));
    }
    body.insert("name".to_owned(), json!(name));
    body.insert("desc".to_owned(), json!(card_text(idea)));
    body.insert("images".to_owned(), json!(card_images(idea)));
    let sent = app
        .relay
        .json(
            Method::POST,
            route,
            Some(&Value::Object(body)),
            "the board",
            Duration::from_secs(180),
        )
        .await?;
    app.ideas.board.forget();
    Ok((sent, at))
}

/// Sends an idea to a lane: the card made (or the one a send began, finished).
pub async fn send(app: &App, idea: &Idea, lane: &str, by: &str) -> Result<Card, Failure> {
    let (sent, at) = write_card(app, idea, Some(lane)).await?;
    // The board it went to stays the card's, whatever the channel's is later.
    Ok(Card {
        card_id: sent.text("cardId").to_owned(),
        url: sent.text("url").to_owned(),
        lane: sent.text("lane").to_owned(),
        list: sent.text("list").to_owned(),
        sent_at: idea.card.as_ref().map_or_else(now, |card| card.sent_at),
        sent_by: idea
            .card
            .as_ref()
            .map_or_else(|| by.to_owned(), |card| card.sent_by.clone()),
        updated_at: Some(now()),
        channel: at.channel,
    })
}

/// Writes an idea back onto its card (its changes made: the card gets Changes Made): `{url, labelled}`.
pub async fn update(app: &App, idea: &Idea) -> Result<Value, Failure> {
    write_card(app, idea, None).await.map(|(done, _)| done)
}

/// What a card's description says, read as the board writes it (and as people write it by hand).
#[derive(Debug, Default, PartialEq)]
pub struct Parsed {
    pub titles: Vec<String>,
    pub guide: String,
    pub links: Vec<String>,
    /// The Footage section's lines as written.
    pub footage: String,
    pub summary: String,
    pub pictures: Vec<String>,
}

pub fn parse_card(name: &str, desc: &str) -> Parsed {
    // Trello's Markdown: zero-width joiners on empty lines, escaped underscores, links as [url](url "title").
    let text: String = desc
        .chars()
        .filter(|char| !('\u{200B}'..='\u{200D}').contains(char) && *char != '\u{FEFF}')
        .collect::<String>()
        .replace("\\_", "_");
    let mut out = Parsed::default();
    let mut footage: Vec<String> = Vec::new();
    let mut guide: Vec<String> = Vec::new();
    let mut section = String::new();
    for raw in text.split('\n') {
        let line = raw.trim();
        if let Some(re) = re!(r"!\[[^\]]*\]\((https?://[^)\s]+)[^)]*\)") {
            for picture in re.captures_iter(line) {
                if let Some(url) = picture.get(1) {
                    out.pictures.push(url.as_str().to_owned());
                }
            }
        }
        let bare = replaced(re!(r"!\[[^\]]*\]\([^)]*\)"), line, "");
        let bare = replaced(re!(r"\[([^\]]*)\]\((https?://[^)\s]+)[^)]*\)"), &bare, "$2")
            .trim()
            .to_owned();
        let heading = re!(r"(?i)^\s*\**\s*(titles?|thumbnail guide|thumb(?:nail)?|case|footage|summary|context(?: and more)?|guide \d+.*?)\s*\**\s*:\s*(.*)$")
            .and_then(|re| re.captures(&bare));
        if let Some(heading) = heading {
            let word = heading.get(1).map_or("", |one| one.as_str()).to_lowercase();
            section = if word.starts_with("title") {
                "titles".to_owned()
            } else if word.starts_with("thumb") {
                "guide".to_owned()
            } else if word.starts_with("guide") || word.starts_with("context") {
                "skip".to_owned()
            } else {
                word
            };
            let rest = heading
                .get(2)
                .map_or("", |one| one.as_str())
                .trim()
                .to_owned();
            // A heading written bold by hand ("**Thumbnail Guide:**") leaves only its closing marks.
            if rest.chars().all(|one| one == '*') {
                continue;
            }
            match section.as_str() {
                "summary" => out.summary = rest,
                "case" => collect(&rest, &mut out),
                "footage" => footage.push(rest),
                "guide" => guide.push(rest),
                _ => {}
            }
            continue;
        }
        if bare.is_empty() {
            continue;
        }
        match section.as_str() {
            "titles" => {
                if crate::patterns::matches(re!(r"^(?:[-*•]|\d+[.)])\s+"), &bare) {
                    out.titles.push(clean_title(&bare));
                } else if !bare.starts_with("http://") && !bare.starts_with("https://") {
                    section = "after-titles".to_owned();
                }
            }
            "guide" => {
                let words = replaced(re!(r"^[-*•]+\s*"), &bare, "").trim().to_owned();
                if !words.is_empty()
                    && !crate::patterns::matches(re!(r"(?i)^text\s*:?$"), &words)
                    && !words.starts_with("http://")
                    && !words.starts_with("https://")
                {
                    guide.push(words);
                }
            }
            "case" => collect(&bare, &mut out),
            "footage" => footage.push(bare),
            _ => {}
        }
    }
    out.footage = footage.join("\n");
    if out.links.is_empty() {
        if let Some(re) = re!(r#"https?://(?:www\.)?(?:youtube\.com|youtu\.be)/[^\s)\]"']+"#) {
            for link in re.find_iter(&text) {
                if !out.links.iter().any(|one| one == link.as_str()) {
                    out.links.push(link.as_str().to_owned());
                }
            }
        }
    }
    let clean_name = replaced(re!(r"^\s*\d+\)\s*"), name, "").trim().to_owned();
    if out.titles.is_empty()
        && clean_name.chars().any(char::is_alphabetic)
        && !clean_name.starts_with("http://")
        && !clean_name.starts_with("https://")
    {
        out.titles.push(clean_name);
    }
    out.guide = guide.join(" ").trim().to_owned();
    out
}

fn collect(text: &str, out: &mut Parsed) {
    let Some(re) = re!(r#"https?://[^\s)\]"']+"#) else {
        return;
    };
    for link in re.find_iter(text) {
        let url = link.as_str().trim_end_matches(['.', ',']).to_owned();
        crate::push_unique(&mut out.links, url);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_are_read_as_the_board_writes_them() {
        let parsed = parse_card(
            "1) Mom Lies",
            "Summary: A mom lies.\n\nTitles:\n- Mom Lies To Cops\n- “Quiet” Dad Snaps\n\n**Thumbnail Guide:**\ntake the woman from the original thumbnail.\n\nCase:\n[https://youtu.be/abcdefghijk](https://youtu.be/abcdefghijk \"x\")\n\nFootage:\nREUSE https://drive.google.com/x",
        );
        assert_eq!(parsed.summary, "A mom lies.");
        assert_eq!(parsed.titles, vec!["Mom Lies To Cops", "“Quiet” Dad Snaps"]);
        assert_eq!(parsed.guide, "take the woman from the original thumbnail.");
        assert_eq!(parsed.links, vec!["https://youtu.be/abcdefghijk"]);
        assert_eq!(parsed.footage, "REUSE https://drive.google.com/x");
        let named = parse_card("2) Dad Snaps", "nothing here");
        assert_eq!(named.titles, vec!["Dad Snaps"]);
    }
}
