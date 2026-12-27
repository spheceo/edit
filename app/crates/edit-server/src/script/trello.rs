//! Cards waiting for a script on Repack's Trello lists (script/trello.ts), read through Edit's relay with the
//! person's sign-in (`/v1/trello/cards?list=raw|comp`, `/v1/trello/card?card=<id>`) and parsed as Repack parses them.
//! One write exists: moving a card (`POST /v1/trello/card/move {card, list}`).
//!
//! The Raw Channels list holds one case a card: its footage is the first Drive folder (or Drive video), its article
//! the first other web page. The compilation list holds a compilation a card: its cases' links, "case N" line by
//! line. A compilation's case may be a YouTube video, a Drive video, or a Google Doc of a script the channel already
//! made, which is a reused case.
//!
//! A card says its channel: one remembered for its board/list on this machine (`<data>/trello-channels.json`), the
//! channel whose Trello board it's on, or else the one channel a label of the card names.

use std::path::{Path, PathBuf};
use std::time::Duration;

use parking_lot::Mutex;
use reqwest::Method;
use serde_json::{json, Map, Value};

use crate::files::{now_ms, write_atomic};
use crate::App;

/// A card labelled this is passed over, as Repack's Raw Channels skips it.
const SKIP_LABEL: &str = "missing footage";

fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|all| {
            all.iter()
                .filter_map(|one| one.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn text(value: Option<&Value>) -> String {
    value.and_then(Value::as_str).unwrap_or("").to_owned()
}

fn or_null(value: String) -> Value {
    if value.is_empty() {
        Value::Null
    } else {
        json!(value)
    }
}

fn clip(given: &str, count: usize) -> String {
    given.chars().take(count).collect()
}

/// One of Edit's relay's Trello routes, as the signed-in person.
pub(crate) async fn trello(
    app: &App,
    method: Method,
    route: &str,
    body: Option<&Value>,
) -> Result<Value, (u16, Value)> {
    let url = format!("{}{route}", app.relay.url().trim_end_matches('/'));
    let mut ask = app
        .relay
        .http()
        .request(method, &url)
        .timeout(Duration::from_secs(30));
    let headers = app
        .relay
        .signed_headers()
        .await
        .map_err(|error| (0, json!({"error": error})))?;
    ask = ask.headers(headers);
    if let Some(body) = body {
        ask = ask
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_string());
    }
    let answer = ask.send().await.map_err(|error| {
        (
            0,
            json!({"error": format!("{}: {error}", crate::relay::UNREACHABLE)}),
        )
    })?;
    let status = answer.status().as_u16();
    let bytes = answer.bytes().await.unwrap_or_default();
    let value: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    if !(200..300).contains(&status) {
        return Err((status, value));
    }
    Ok(value)
}

pub(crate) fn refusal(status: u16, value: &Value) -> String {
    value
        .get("error")
        .and_then(Value::as_str)
        .map_or_else(|| format!("Trello refused ({status})"), str::to_owned)
}

/// The id in a card's link: `trello.com/c/<id>/<slug>`, or `kanban.spheceo.com/b/<board>/<slug>?card=<id>`, the team's
/// own front for Trello, whose cards go by Trello's ids. The same rule as the pages' and the relay's `placeOf`
/// (`@edit/types/cards`) and the command's `card_id`.
pub fn card_id(link: &str) -> Option<String> {
    let after = |start: &str| link.split_once(start).map(|(_, rest)| rest);
    let id = after("trello.com/c/").or_else(|| {
        let page = after("kanban.spheceo.com/b/")?;
        let (_, query) = page.split_whitespace().next()?.split_once('?')?;
        query
            .split(['&', '#'])
            .find_map(|part| part.strip_prefix("card="))
    })?;
    let id: String = id.chars().take_while(char::is_ascii_alphanumeric).collect();
    (6..=32).contains(&id.len()).then_some(id)
}

/// This server's Trello picks.
#[derive(Default)]
pub struct Trello {
    memory: Mutex<Option<(PathBuf, Value)>>,
}

fn memory_path(data: &Path) -> PathBuf {
    data.join("trello-channels.json")
}

fn place_id(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .filter(|id| id.len() == 24 && id.chars().all(|char| matches!(char, 'a'..='f' | '0'..='9')))
        .unwrap_or("")
        .to_owned()
}

fn norm(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .map(|text| {
            text.to_lowercase()
                .chars()
                .filter(|char| char.is_alphanumeric())
                .collect()
        })
        .unwrap_or_default()
}

fn norm_text(text: &str) -> String {
    norm(Some(&json!(text)))
}

fn close(one: &str, other: &str) -> bool {
    !one.is_empty()
        && !other.is_empty()
        && (one == other
            || (one.chars().count().min(other.chars().count()) >= 5
                && (one.contains(other) || other.contains(one))))
}

impl Trello {
    fn memory(&self, data: &Path) -> Value {
        let mut held = self.memory.lock();
        if let Some((at, value)) = held.as_ref() {
            if at == data {
                return value.clone();
            }
        }
        let value = std::fs::read_to_string(memory_path(data))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        *held = Some((data.to_path_buf(), value.clone()));
        value
    }

    /// Remembers a Trello board/list as a channel's, so later cards on shared boards propose it.
    pub fn remember(&self, data: &Path, place: &Value, channel: &str) {
        let list = place_id(place.get("list"));
        let board = place_id(place.get("board"));
        if list.is_empty() && board.is_empty() {
            return;
        }
        let mut kept = self.memory(data);
        let mut entry = Map::new();
        entry.insert("channel".to_owned(), json!(channel));
        for field in ["boardName", "listName"] {
            if let Some(name) = place.get(field).filter(|one| one.is_string()) {
                entry.insert(field.to_owned(), name.clone());
            }
        }
        entry.insert("at".to_owned(), json!(now_ms()));
        let places = super::store::object(&mut kept)
            .entry("places")
            .or_insert_with(|| json!({}));
        if !places.is_object() {
            *places = json!({});
        }
        super::store::object(places).insert(format!("{board}|{list}"), Value::Object(entry));
        let _ = std::fs::create_dir_all(data);
        let _ = write_atomic(&memory_path(data), super::store::pretty(&kept).as_bytes());
        *self.memory.lock() = Some((data.to_path_buf(), kept));
    }

    fn remembered(&self, data: Option<&Path>, place: &Value) -> Option<String> {
        let data = data?;
        let list = place_id(place.get("list"));
        let board = place_id(place.get("board"));
        let memory = self.memory(data);
        let entries: Vec<(String, Value)> = memory
            .get("places")
            .and_then(Value::as_object)
            .map(|all| {
                all.iter()
                    .map(|(key, row)| (key.clone(), row.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let only = |found: Vec<String>| {
            let mut keys: Vec<String> = found.into_iter().filter(|one| !one.is_empty()).collect();
            keys.sort();
            keys.dedup();
            (keys.len() == 1).then(|| keys.remove(0))
        };
        let exact: Vec<String> = entries
            .iter()
            .filter(|(key, _)| {
                *key == format!("{board}|{list}")
                    || (!list.is_empty() && key.ends_with(&format!("|{list}")))
            })
            .map(|(_, row)| text(row.get("channel")))
            .collect();
        if let Some(first) = only(exact) {
            return Some(first);
        }
        let named: Vec<String> = entries
            .iter()
            .filter(|(key, row)| {
                let saved_board = key.split('|').next().unwrap_or("");
                let same_board = !board.is_empty() && saved_board == board;
                let board_named = !norm(row.get("boardName")).is_empty()
                    && close(&norm(row.get("boardName")), &norm(place.get("boardName")));
                close(&norm(row.get("listName")), &norm(place.get("listName")))
                    && (same_board
                        || board_named
                        || (board.is_empty() && norm(place.get("boardName")).is_empty()))
            })
            .map(|(_, row)| text(row.get("channel")))
            .collect();
        only(named)
    }

    /// The key of the one channel a card is for, or `None` for none or several.
    pub fn channel_of_card(
        &self,
        channels: &[Value],
        data: Option<&Path>,
        place: &Value,
        labels: &[String],
    ) -> Option<String> {
        let live: Vec<&Value> = channels
            .iter()
            .filter(|one| one.get("archived") != Some(&json!(true)))
            .collect();
        let key = |one: &Value| text(one.get("key"));
        let only = |found: Vec<&Value>| match found.as_slice() {
            [one] => Some(key(one)),
            _ => None,
        };
        let board_id = place_id(place.get("board"));
        let list_id = place_id(place.get("list"));
        if let Some(remembered) = self.remembered(data, place) {
            if live.iter().any(|one| key(one) == remembered) {
                return Some(remembered);
            }
        }
        let on_board: Vec<&Value> = if board_id.is_empty() {
            Vec::new()
        } else {
            live.iter()
                .copied()
                .filter(|one| {
                    one.pointer("/trello/boardId").and_then(Value::as_str)
                        == Some(board_id.as_str())
                })
                .collect()
        };
        if !list_id.is_empty() {
            let by_list: Vec<&Value> = on_board
                .iter()
                .copied()
                .filter(|one| {
                    one.pointer("/trello/lanes")
                        .and_then(Value::as_array)
                        .is_some_and(|lanes| {
                            lanes.iter().any(|lane| {
                                lane.get("id").and_then(Value::as_str) == Some(list_id.as_str())
                            })
                        })
                })
                .collect();
            if !by_list.is_empty() {
                return only(by_list);
            }
        }
        if on_board.len() == 1 {
            return on_board.first().map(|one| key(one));
        }
        let names = |one: &Value| -> Vec<String> {
            ["title", "label", "handle"]
                .iter()
                .map(|field| norm(one.get(*field)))
                .filter(|name| !name.is_empty())
                .collect()
        };
        let exact_names: Vec<String> = labels.iter().map(|label| norm_text(label)).collect();
        let exact: Vec<&Value> = live
            .iter()
            .copied()
            .filter(|one| names(one).iter().any(|name| exact_names.contains(name)))
            .collect();
        if !exact.is_empty() {
            return only(exact);
        }
        let mut fuzzy_text: Vec<String> =
            vec![norm(place.get("listName")), norm(place.get("boardName"))];
        fuzzy_text.extend(labels.iter().map(|label| norm_text(label)));
        let fuzzy: Vec<&Value> = live
            .iter()
            .copied()
            .filter(|one| {
                names(one)
                    .iter()
                    .any(|name| fuzzy_text.iter().any(|given| close(name, given)))
            })
            .collect();
        only(fuzzy)
    }
}

/// A link found on a card: its address, whether it's a reused case, and where that case's earlier script is.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub url: String,
    pub reuse: bool,
    pub earlier: Option<String>,
}

/// The line New script takes: "REUSE <video> <earlier card> case N".
pub fn line(link: &Link) -> String {
    match (&link.earlier, link.reuse) {
        (Some(earlier), true) => format!("REUSE {} {earlier}", link.url),
        (None, true) => format!("REUSE {}", link.url),
        _ => link.url.clone(),
    }
}

fn lead_word(given: &str) -> &str {
    given.trim_start_matches(|char: char| !char.is_alphanumeric())
}

fn reference_label(given: &str) -> bool {
    let label = lead_word(given)
        .split(|char: char| char.is_whitespace() || char == ':')
        .next()
        .unwrap_or("")
        .to_lowercase();
    [
        "thumb",
        "thumbnail",
        "cover",
        "reference",
        "references",
        "article",
        "articles",
    ]
    .contains(&label.as_str())
}

fn source_label(given: &str) -> bool {
    let rest = lead_word(given);
    let Some((before, _)) = rest.split_once(':') else {
        return false;
    };
    ["footage", "source", "video", "script"].contains(&before.trim().to_lowercase().as_str())
}

/// "case 1 - Reuse:", "Case 4:", "**CASE #2**", "- case no. 3".
fn case_line(given: &str) -> bool {
    let lower = lead_word(given).to_lowercase();
    let Some(rest) = lower.strip_prefix("case") else {
        return false;
    };
    let mut rest = rest.trim_start();
    for prefix in ["#", "no.", "no", "number"] {
        if let Some(after) = rest.strip_prefix(prefix) {
            rest = after;
            break;
        }
    }
    let digits = rest
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .count();
    (1..=2).contains(&digits)
}

/// A line that only titles what follows it: "Thumb:", "## Notes".
fn heading_line(given: &str) -> bool {
    let trimmed = given.trim_start();
    let hashes = trimmed.chars().take_while(|char| *char == '#').count();
    if (1..=6).contains(&hashes)
        && trimmed
            .get(hashes..)
            .and_then(|rest| rest.chars().next())
            .is_some_and(char::is_whitespace)
    {
        return true;
    }
    let Some(at) = given.find(':') else {
        return false;
    };
    let before = given.get(..at).map_or(0, |before| before.chars().count());
    (1..=40).contains(&before)
        && !given
            .get(at + 1..)
            .is_some_and(|after| after.chars().any(char::is_alphanumeric))
}

/// "(Case 4)", "**case 2**", "case #3": the case's number in an earlier compilation.
fn case_number(words: &str) -> Option<u32> {
    let lower = words.to_lowercase();
    let mut rest = lower.as_str();
    while let Some(at) = rest.find("case") {
        let after = rest
            .get(at + 4..)
            .unwrap_or("")
            .trim_start_matches(|char: char| {
                char.is_whitespace() || matches!(char, '#' | '*' | '.' | ':' | 'n' | 'o')
            });
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if (1..=2).contains(&digits.len()) {
            return digits.parse::<u32>().ok().filter(|number| *number > 0);
        }
        rest = rest.get(at + 4..).unwrap_or("");
    }
    None
}

fn says_reuse(words: &str) -> bool {
    words
        .to_lowercase()
        .split(|char: char| !(char.is_alphanumeric() || char == '-'))
        .any(|word| {
            ["reuse", "re-use", "reused", "re-used", "reuses"].contains(&word.trim_matches('-'))
        })
}

/// The links in a line, without the punctuation a sentence leaves after one.
pub fn urls(given: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = given;
    while let Some(at) = rest.find("http") {
        let tail = rest.get(at..).unwrap_or("");
        if !tail.starts_with("https://") && !tail.starts_with("http://") {
            rest = rest.get(at + 4..).unwrap_or("");
            continue;
        }
        let end = tail.find(|char: char| char.is_whitespace() || "\"'<>()[]`".contains(char));
        let url = end.map_or(tail, |end| tail.get(..end).unwrap_or(tail));
        let url = url.trim_end_matches(['.', ',', ';', ':', '!', '?', '*', '_']);
        if url.len() > "https://".len() {
            out.push(url.to_owned());
        }
        rest = end.map_or("", |end| tail.get(end..).unwrap_or(""));
    }
    out
}

/// Google's "https://www.google.com/url?q=…" redirect, taken off.
pub fn unwrap_redirect(url: &str) -> String {
    if !url.contains("google.com/url?") {
        return url.to_owned();
    }
    url.split(['?', '&'])
        .find_map(|pair| pair.strip_prefix("q="))
        .map_or_else(|| url.to_owned(), super::decode)
}

/// A Drive link's kind and id: `(true, id)` for a folder, `(false, id)` for a file.
pub fn drive_link(given: &str) -> Option<(bool, String)> {
    let url = given.trim();
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let (host, tail) = rest.split_once('/').unwrap_or((rest, ""));
    if host != "drive.google.com" {
        return None;
    }
    let (path, query) = tail.split_once('?').unwrap_or((tail, ""));
    let ok = |id: &str| {
        (10..=200).contains(&id.len())
            && id
                .chars()
                .all(|char| char.is_ascii_alphanumeric() || char == '_' || char == '-')
    };
    let after = |marker: &str| {
        path.split_once(marker)
            .map(|(_, after)| after.split('/').next().unwrap_or("").to_owned())
    };
    if let Some(folder) = after("folders/") {
        return ok(&folder).then_some((true, folder));
    }
    if let Some(file) = after("file/d/") {
        return ok(&file).then_some((false, file));
    }
    let id = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("id="))
        .unwrap_or("");
    ok(id).then(|| (false, id.to_owned()))
}

fn is_youtube(url: &str) -> bool {
    super::sources::video_id(url).is_some()
}

/// Whether a link is a Google Doc: a reused case given as its earlier script.
pub fn is_doc(url: &str) -> bool {
    url.strip_prefix("https://docs.google.com/document/d/")
        .is_some_and(|rest| !rest.split(['/', '?', '#']).next().unwrap_or("").is_empty())
}

fn key(url: &str) -> String {
    if is_doc(url) {
        let id = url
            .split("docs.google.com/document/d/")
            .nth(1)
            .unwrap_or("")
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("");
        return format!("doc {id}");
    }
    if let Some((folder, id)) = drive_link(url) {
        return format!("{} {id}", if folder { "folder" } else { "drive" });
    }
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    if let Some(id) = query.split('&').find_map(|pair| pair.strip_prefix("v=")) {
        return format!("yt {id}");
    }
    format!(
        "yt {}",
        path.trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(path)
    )
}

/// The same video or Doc, however its link is written.
fn same_video(a: &str, b: &str) -> bool {
    let hints = |url: &str| {
        let query = url
            .split_once('?')
            .map_or("", |(_, query)| query.split('#').next().unwrap_or(""));
        let value = |name: &str| {
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix(&format!("{name}=")))
                .unwrap_or("")
                .to_owned()
        };
        let seconds = |given: String| -> String {
            if given.is_empty() || given.chars().all(|char| char.is_ascii_digit()) {
                return given;
            }
            let mut total = 0_u64;
            let mut number = String::new();
            for char in given.chars() {
                match char {
                    '0'..='9' => number.push(char),
                    'h' | 'm' | 's' => {
                        let value: u64 = number.parse().unwrap_or(0);
                        total += value
                            * if char == 'h' {
                                3600
                            } else if char == 'm' {
                                60
                            } else {
                                1
                            };
                        number.clear();
                    }
                    _ => return given,
                }
            }
            if number.is_empty() {
                total.to_string()
            } else {
                given
            }
        };
        format!(
            "{}|{}|{}",
            seconds(value("t")),
            seconds(value("start")),
            seconds(value("end"))
        )
    };
    key(a) == key(b) && hints(a) == hints(b)
}

/// The video and script links in some text, in order. A link is a reuse when its line says so ("REUSE https://…"),
/// the line above it holds that word and no link, or it's under a heading that does ("Reused:"); a Google Doc is
/// always one. A reused video followed by another Trello card and "case N" (or a Doc) is a case of that earlier
/// compilation: where its script is.
pub fn links_in(given: &str) -> Vec<Link> {
    let mut found: Vec<Link> = Vec::new();
    let mut marked = false;
    let mut section = false;
    let mut open = false;
    let mut scope = 0;
    let mut numbered = false;
    let mut current: Option<u32> = None;
    for row in given.split('\n') {
        if case_line(row) {
            let number = case_number(row);
            if !numbered || number != current {
                scope = found.len();
            }
            current = number;
            numbered = true;
        } else if !numbered {
            scope = found.len();
        }
        let all: Vec<String> = urls(row).iter().map(|url| unwrap_redirect(url)).collect();
        let mut words = row.to_owned();
        for url in &all {
            words = words.replace(url.as_str(), " ");
        }
        let says = says_reuse(&words);
        let wordy = words.chars().any(char::is_alphanumeric);
        if all.is_empty() {
            if case_line(row) {
                section = false;
            } else if heading_line(row) {
                section = says;
            }
            if says {
                marked = true;
            } else if wordy {
                marked = false;
                open = false;
            }
            continue;
        }
        let videos: Vec<&String> = all
            .iter()
            .filter(|url| is_youtube(url) || drive_link(url).is_some())
            .collect();
        if case_line(row) {
            section = false;
            marked = false;
        }
        let marked_here = says || marked || section;
        let all_docs: Vec<&String> = all.iter().filter(|url| is_doc(url)).collect();
        let (beside, docs): (Vec<&String>, Vec<&String>) = if marked_here && !videos.is_empty() {
            (all_docs, Vec::new())
        } else {
            (Vec::new(), all_docs)
        };
        let card = all
            .iter()
            .find_map(|url| card_id(url))
            .map(|id| format!("https://trello.com/c/{id}"));
        let base = card.or_else(|| beside.first().map(|one| (*one).clone()));
        let number = case_number(&words);
        let earlier = base.map(|base| match number {
            Some(number) => format!("{base} case {number}"),
            None => base,
        });
        if videos.is_empty() && docs.is_empty() && beside.is_empty() {
            if let (true, Some(earlier), Some(last)) = (open, earlier.as_ref(), found.last_mut()) {
                if last.earlier.is_none()
                    && !is_doc(&last.url)
                    && (last.reuse || earlier.contains(" case "))
                {
                    last.reuse = true;
                    last.earlier = Some(earlier.clone());
                }
            }
            open = false;
            continue;
        }
        for url in &all {
            let doc = docs.contains(&url);
            if !doc && !videos.contains(&url) {
                continue;
            }
            let reuse = doc
                || marked_here
                || earlier
                    .as_ref()
                    .is_some_and(|earlier| earlier.contains(" case "));
            let known = found
                .iter_mut()
                .skip(scope)
                .find(|one| same_video(&one.url, url));
            match known {
                Some(known) => {
                    known.reuse = known.reuse || reuse;
                    if known.earlier.is_none() && reuse && !doc {
                        known.earlier = earlier.clone();
                    }
                }
                None => found.push(Link {
                    url: url.clone(),
                    reuse,
                    earlier: if reuse && !doc { earlier.clone() } else { None },
                }),
            }
        }
        open = !videos.is_empty() && found.last().is_some_and(|last| last.earlier.is_none());
        marked = false;
    }
    found
}

fn case_sections(description: &str) -> Vec<(Option<u32>, String)> {
    let all: Vec<&str> = description.split('\n').collect();
    if !all.iter().any(|row| case_line(row)) {
        return vec![(None, description.to_owned())];
    }
    let mut sections: Vec<(Option<u32>, String)> = Vec::new();
    let mut current: Option<usize> = None;
    for given in all {
        if case_line(given) {
            sections.push((case_number(given), String::new()));
            current = Some(sections.len() - 1);
        } else if let Some(at) = current {
            let has_source = sections
                .get(at)
                .is_some_and(|(_, body)| !links_in(body).is_empty());
            if reference_label(given)
                || (source_label(given) && has_source)
                || (heading_line(given) && !says_reuse(given) && !source_label(given))
            {
                current = None;
            }
        }
        if let Some(section) = current.and_then(|at| sections.get_mut(at)) {
            section.1.push_str(given);
            section.1.push('\n');
        }
    }
    sections
}

/// Cases in the description lead; supported sources elsewhere supplement them.
fn card_sections(description: &str, more: &[String]) -> Vec<(Option<u32>, String)> {
    let mut sections = case_sections(description);
    let excluded: Vec<String> = more
        .iter()
        .filter(|given| reference_label(given))
        .flat_map(|given| urls(given))
        .map(|url| key(&unwrap_redirect(&url)))
        .collect();
    for given in more {
        if reference_label(given) {
            continue;
        }
        let number = if case_line(given) {
            case_number(given)
        } else {
            None
        };
        if let Some(number) = number {
            if let Some(section) = sections
                .iter_mut()
                .find(|(known, _)| *known == Some(number))
            {
                section.1.push('\n');
                section.1.push_str(given);
            } else {
                let at = sections
                    .iter()
                    .position(|(known, _)| known.is_some_and(|known| known > number))
                    .unwrap_or(sections.len());
                sections.insert(at, (Some(number), given.clone()));
            }
            continue;
        }
        for found in links_in(given) {
            if excluded.contains(&key(&found.url)) {
                continue;
            }
            let known = sections
                .iter()
                .flat_map(|(_, body)| links_in(body))
                .any(|known| same_video(&known.url, &found.url));
            if !known {
                sections.push((None, line(&found)));
            }
        }
    }
    sections
}

/// The cases a card numbers and gives no link for, as it titles them ("Case 3: the park"), so a compilation missing one
/// is known before its footage comes in (ready.rs). Links outside the cases, or after the whole list of them, are for
/// the cases without their own, whichever: only as many as they fall short are missing.
pub fn unlinked_cases(description: &str, more: &[String]) -> Vec<String> {
    let sections = card_sections(description, more);
    let mut loose = 0;
    // Each case once: its number, its title, how many links it has, and whether it says it's reused (which needs none).
    let mut cases: Vec<(u32, String, usize, bool)> = Vec::new();
    for (number, body) in &sections {
        let links = links_in(body).len();
        let Some(number) = *number else {
            loose += links;
            continue;
        };
        let reused = says_reuse(body);
        if let Some(known) = cases.iter_mut().find(|known| known.0 == number) {
            known.2 += links;
            known.3 |= reused;
        } else {
            let title = body.lines().next().unwrap_or("");
            let title = clip(lead_word(title).trim_matches(['*', '_', ':', ' ']), 180);
            cases.push((number, title, links, reused));
        }
    }
    // All of them listed first, then the links: the last one's are everyone's, unless its own line has one.
    let numbered = sections.iter().rev().find(|(number, _)| number.is_some());
    let listed_first = numbered.is_some_and(|(_, body)| {
        !body
            .lines()
            .any(|row| case_line(row) && (!links_in(row).is_empty() || says_reuse(row)))
    });
    if let Some(((last, _, links, reused), others)) = cases.split_last_mut() {
        let its_own = sections
            .iter()
            .filter(|(number, _)| *number == Some(*last))
            .count()
            == 1;
        if listed_first && its_own && !others.is_empty() && others.iter().all(|one| one.2 == 0) {
            if *links > 0 {
                *reused = false;
            }
            loose += std::mem::take(links);
        }
    }
    let without: Vec<String> = cases
        .into_iter()
        .filter(|(_, _, links, reused)| *links == 0 && !reused)
        .map(|(_, title, _, _)| title)
        .collect();
    let short = without.len().saturating_sub(loose);
    if short == without.len() {
        return without;
    }
    let Some((last, first)) = without.split_last() else {
        return Vec::new();
    };
    let which = format!("{} and {last}", first.join(", "));
    (0..short)
        .map(|at| format!("{} of {which}", if at == 0 { "One" } else { "Another" }))
        .collect()
}

/// `unlinked_cases` of a paste, every link of which is imported wherever it stands.
pub fn unlinked_in(lines: &[String]) -> Vec<String> {
    let outside: Vec<String> = lines
        .iter()
        .filter(|line| !case_line(line))
        .cloned()
        .collect();
    unlinked_cases(&lines.join("\n"), &outside)
}

pub fn card_links(description: &str, more: &[String]) -> Vec<Link> {
    let sections = card_sections(description, more);
    let all: Vec<Link> = sections
        .iter()
        .flat_map(|(_, body)| links_in(body))
        .collect();
    all.iter()
        .enumerate()
        .filter(|(at, one)| {
            !all.iter()
                .take(*at)
                .any(|earlier| earlier.reuse == one.reuse && same_video(&earlier.url, &one.url))
        })
        .map(|(_, one)| one.clone())
        .collect()
}

/// Hosts whose pages are never a case's article, as Repack's NOT_ARTICLE.
const NOT_ARTICLE: [&str; 18] = [
    "spheceo.com",
    "google.com",
    "youtube.com",
    "youtu.be",
    "trello.com",
    "dropbox.com",
    "facebook.com",
    "instagram.com",
    "tiktok.com",
    "x.com",
    "twitter.com",
    "reddit.com",
    "evidence.com",
    "evidencelibrary.com",
    "justfoia.com",
    "nextrequest.com",
    "govqa.us",
    "visuallabsinc.com",
];

/// A case card's footage (its first Drive folder, or failing that its first Drive video) and article.
pub fn case_links(description: &str, attachments: &[String]) -> (Option<String>, Option<String>) {
    let all: Vec<String> = description
        .split('\n')
        .flat_map(urls)
        .chain(attachments.iter().flat_map(|given| urls(given)))
        .map(|url| unwrap_redirect(&url))
        .collect();
    let driven: Vec<(String, bool)> = all
        .iter()
        .filter_map(|url| drive_link(url))
        .map(|(folder, id)| {
            if folder {
                (format!("https://drive.google.com/drive/folders/{id}"), true)
            } else {
                (format!("https://drive.google.com/file/d/{id}/view"), false)
            }
        })
        .collect();
    let footage = driven
        .iter()
        .find(|(_, folder)| *folder)
        .or_else(|| driven.first())
        .map(|(url, _)| url.clone());
    let article = all
        .iter()
        .find(|url| {
            let Some(rest) = url.strip_prefix("https://") else {
                return false;
            };
            let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
            let host = host.to_lowercase();
            let path = path.split(['?', '#']).next().unwrap_or("");
            !path.is_empty()
                && !NOT_ARTICLE
                    .iter()
                    .any(|blocked| host == *blocked || host.ends_with(&format!(".{blocked}")))
        })
        .cloned();
    (footage, article)
}

/// What a card reads as, before what's made of it; `fallback` is the (url, id) a pasted link gives a card whose
/// answer leaves them out.
fn base_card(
    app: &App,
    data: &Path,
    given: &Value,
    name: &str,
    titles: &[String],
    kind: &str,
    (fallback_url, fallback_id): (&str, &str),
) -> Map<String, Value> {
    let labels = strings(given.get("labels"));
    let channel =
        app.script
            .trello
            .channel_of_card(&app.channels.known(), Some(data), given, &labels);
    let mut card = Map::new();
    card.insert(
        "id".to_owned(),
        json!(given
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or(fallback_id)),
    );
    card.insert("name".to_owned(), json!(name));
    card.insert(
        "url".to_owned(),
        json!(given
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or(fallback_url)),
    );
    card.insert("labels".to_owned(), json!(labels));
    card.insert(
        "activity".to_owned(),
        given
            .get("activity")
            .filter(|one| one.is_string())
            .cloned()
            .unwrap_or(Value::Null),
    );
    card.insert("kind".to_owned(), json!(kind));
    card.insert("footage".to_owned(), Value::Null);
    card.insert("article".to_owned(), Value::Null);
    card.insert("lines".to_owned(), json!([]));
    card.insert("videos".to_owned(), json!(0));
    card.insert("reuses".to_owned(), json!(0));
    card.insert("problem".to_owned(), Value::Null);
    card.insert(
        "scripted".to_owned(),
        json!(titles.contains(&name.to_lowercase())),
    );
    card.insert("channel".to_owned(), json!(channel));
    for field in ["board", "boardName", "list", "listName"] {
        card.insert(field.to_owned(), or_null(text(given.get(field))));
    }
    card
}

/// One card of a list, parsed for what a script needs; `None` when it isn't one.
pub fn parse(
    app: &App,
    data: &Path,
    given: &Value,
    compilation: bool,
    titles: &[String],
) -> Option<Value> {
    let name = clip(given.get("name")?.as_str()?.trim(), 180);
    let labels = strings(given.get("labels"));
    if !compilation
        && labels
            .iter()
            .any(|label| label.trim().to_lowercase() == SKIP_LABEL)
    {
        return None;
    }
    let desc = text(given.get("desc"));
    let attachments: Vec<String> = ["attachmentLabels", "attachments"]
        .iter()
        .flat_map(|field| strings(given.get(*field)))
        .collect();
    let mut card = base_card(
        app,
        data,
        given,
        &name,
        titles,
        if compilation { "compilation" } else { "case" },
        ("", ""),
    );
    if compilation {
        let links = card_links(&desc, &attachments);
        let videos = links.iter().filter(|one| !one.reuse).count();
        card.insert("videos".to_owned(), json!(videos));
        card.insert("reuses".to_owned(), json!(links.len() - videos));
        card.insert(
            "lines".to_owned(),
            json!(links.iter().map(line).collect::<Vec<_>>()),
        );
        if videos == 0 {
            card.insert(
                "problem".to_owned(),
                json!("No new footage links on the card."),
            );
        } else if links.len() < 2 {
            card.insert(
                "problem".to_owned(),
                json!("A compilation needs at least two cases."),
            );
        }
    } else {
        let (footage, article) = case_links(&desc, &attachments);
        if footage.is_none() {
            card.insert(
                "problem".to_owned(),
                json!("No Google Drive footage on the card."),
            );
        }
        card.insert("footage".to_owned(), json!(footage));
        card.insert("article".to_owned(), json!(article));
    }
    Some(Value::Object(card))
}

/// A pasted card: its videos, from wherever on the card they are, as a compilation's lines when there are two or
/// more, or as one video's import.
pub fn pasted_card(
    app: &App,
    data: &Path,
    value: &Value,
    id: &str,
    link: &str,
    titles: &[String],
) -> Value {
    let name = clip(
        value
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("Trello card")
            .trim(),
        180,
    );
    let more: Vec<String> = ["attachmentLabels", "attachments", "checklists", "comments"]
        .iter()
        .flat_map(|field| strings(value.get(*field)))
        .collect();
    let links = card_links(&text(value.get("desc")), &more);
    let videos = links.iter().filter(|one| !one.reuse).count();
    let mut card = base_card(
        app,
        data,
        value,
        &name,
        titles,
        if links.len() >= 2 {
            "compilation"
        } else {
            "video"
        },
        (link, id),
    );
    card.insert(
        "lines".to_owned(),
        json!(links.iter().map(line).collect::<Vec<_>>()),
    );
    card.insert(
        "unlinked".to_owned(),
        json!(unlinked_cases(&text(value.get("desc")), &more)),
    );
    card.insert("videos".to_owned(), json!(videos));
    card.insert("reuses".to_owned(), json!(links.len() - videos));
    if videos == 1 {
        card.insert(
            "footage".to_owned(),
            json!(links
                .iter()
                .find(|one| !one.reuse)
                .map(|one| one.url.clone())),
        );
    }
    if videos == 0 {
        card.insert(
            "problem".to_owned(),
            json!("No YouTube or Drive video on the card."),
        );
    }
    Value::Object(card)
}

/// One list's cards, `raw` or `comp`, each parsed for what a script needs.
pub async fn cards(app: &App, data: &Path, list: &str, titles: &[String]) -> Result<Value, String> {
    if list != "raw" && list != "comp" {
        return Err("Choose the Raw Channels list or the compilation list.".to_owned());
    }
    let value = trello(
        app,
        Method::GET,
        &format!("/v1/trello/cards?list={list}"),
        None,
    )
    .await
    .map_err(|(status, value)| refusal(status, &value))?;
    let compilation = list == "comp";
    let parsed: Vec<Value> = value
        .get("cards")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter_map(|card| parse(app, data, card, compilation, titles))
        .collect();
    Ok(json!({"list": value.get("list").and_then(Value::as_str).unwrap_or(list), "cards": parsed}))
}

const NOT_A_CARD: &str =
    "That isn't a card's link: open the card on Kanban or Trello and copy its link.";

/// The card a pasted link names.
pub async fn card(app: &App, data: &Path, link: &str, titles: &[String]) -> Result<Value, String> {
    let id = card_id(link).ok_or(NOT_A_CARD)?;
    let value = trello(
        app,
        Method::GET,
        &format!("/v1/trello/card?card={}", super::encode(&id)),
        None,
    )
    .await
    .map_err(|(status, value)| refusal(status, &value))?;
    Ok(pasted_card(app, data, &value, &id, link, titles))
}

/// Moves `link`'s card to `list` through the relay; the relay matches the list name on the card's board.
pub async fn move_card(app: &App, link: &str, list: &str) -> Result<Value, String> {
    let id = card_id(link).ok_or(NOT_A_CARD)?;
    trello(
        app,
        Method::POST,
        "/v1/trello/card/move",
        Some(&json!({"card": id, "list": list})),
    )
    .await
    .map_err(|(status, value)| {
        let lists = strings(value.get("lists"));
        let choices = if lists.is_empty() {
            String::new()
        } else {
            format!(" Its lists are: {}.", lists.join(", "))
        };
        format!("{}{choices}", refusal(status, &value))
    })
}

// A board may not have a review or done lane. Move only on an exact
// case/whitespace-insensitive match, in this order of preference.
const REVIEW: &[&str] = &[
    "In review",
    "Review",
    "Ready for review",
    "Needs review",
    "Edited",
    "Edit done",
    "Editing done",
    "For review",
];
const DONE: &[&str] = &[
    "Done",
    "Published",
    "Posted",
    "Uploaded",
    "Complete",
    "Completed",
];

fn stage_list<'a>(lists: &'a [String], wanted: &[&str]) -> Option<&'a str> {
    let key = |s: &str| {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    wanted.iter().find_map(|name| {
        lists
            .iter()
            .find(|list| key(list) == key(name))
            .map(String::as_str)
    })
}

/// The id of the card a project is from: its script's, or the one it was made from itself.
pub(crate) async fn card_of(app: &App, project: &str) -> Option<String> {
    let live = app.store.get(project)?;
    let source = live.project.script.as_ref()?.source.as_deref()?;
    if let Some(id) = crate::project_script::script_of_source(source) {
        let script = crate::script_handoff::fetch_script(app, id).await.ok()?;
        card_id(script.get("trello")?.as_str()?)
    } else if source.trim().contains(char::is_whitespace) {
        // A pasted script: a card in its words is where a reused case came from, not its own.
        None
    } else {
        card_id(source)
    }
}

pub(crate) async fn follow(app: &App, project: &str, done: bool) -> Option<Value> {
    let card = card_of(app, project).await?;
    let wanted = if done { DONE } else { REVIEW };
    let first = *wanted.first()?;
    let answer = trello(
        app,
        Method::POST,
        "/v1/trello/card/move",
        Some(&json!({"card":card,"list":first})),
    )
    .await;
    let result = match answer {
        Err((404, report)) if report.get("lists").is_some() => {
            let lists = strings(report.get("lists"));
            let list = stage_list(&lists, wanted)?;
            move_card(app, &format!("https://trello.com/c/{card}"), list).await
        }
        other => other.map_err(|(status, report)| refusal(status, &report)),
    };
    Some(result.unwrap_or_else(|problem| {
        crate::diag::warn(
            "trello",
            &format!("{project}: card wasn't moved: {problem}"),
        );
        json!({"problem":problem})
    }))
}

#[test]
fn trello_stages_follow_board_names_and_prefer_review() {
    let names = ["Edited", " IN   Review ", "Published"].map(String::from);
    assert_eq!(stage_list(&names, REVIEW), Some(" IN   Review "));
    assert_eq!(stage_list(&names, DONE), Some("Published"));
    assert_eq!(stage_list(&["Not done".into()], DONE), None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_case_a_card_numbers_without_a_link_is_named() {
        let desc = "Case 1:\nhttps://youtu.be/aaaaaaaaaaa\n**Case 2: The park**\nBodycam, asked for on Nov 3\nCase 3 - Reuse from the last one\nCase 4: https://youtu.be/bbbbbbbbbbb";
        assert_eq!(unlinked_cases(desc, &[]), ["Case 2: The park"]);
        // Its link can be on an attachment that names it, or anywhere else on the card.
        let named = ["Case 2 https://youtu.be/ccccccccccc".to_owned()];
        assert!(unlinked_cases(desc, &named).is_empty());
        let loose = ["https://youtu.be/ccccccccccc".to_owned()];
        assert!(unlinked_cases(desc, &loose).is_empty());
        assert!(unlinked_cases("Notes only", &[]).is_empty());
        // The cases listed first, then their links: as many as there are links are in, whichever they are.
        let listed = "Case 1: The arrest\nCase 2: The park\nCase 3: The diner\nhttps://youtu.be/aaaaaaaaaaa\nhttps://youtu.be/bbbbbbbbbbb";
        assert_eq!(
            unlinked_cases(listed, &[]),
            ["One of Case 1: The arrest, Case 2: The park and Case 3: The diner"]
        );
        assert!(unlinked_cases(listed, &loose).is_empty());
        // "Reuse" in a note after the list is no link.
        let noted = listed.replace("The diner\n", "The diner\nNotes: we reuse the B-roll\n");
        assert_eq!(unlinked_cases(&noted, &[]).len(), 1);
        // The last one's own line has its link: it's the others that have none.
        let own = "Case 1: The arrest\nCase 2: The park https://youtu.be/aaaaaaaaaaa";
        assert_eq!(unlinked_cases(own, &[]), ["Case 1: The arrest"]);
    }

    #[test]
    fn the_cases_a_paste_names_without_a_link() {
        const A: &str = "https://youtu.be/aaaaaaaaaaa";
        const B: &str = "https://youtu.be/bbbbbbbbbbb";
        const C: &str = "https://youtu.be/ccccccccccc";
        let read = |rows: &[&str]| {
            unlinked_in(&rows.iter().map(|row| (*row).to_owned()).collect::<Vec<_>>())
        };
        let none: [&str; 0] = [];
        let (one, two, three) = (
            "Case 1: The arrest",
            "Case 2: The park",
            "Case 3: The diner",
        );
        let which = |how: &str| format!("{how} of {one}, {two} and {three}");
        // A case's link is on its line or below it, up to the next case.
        assert_eq!(read(&[one, A, two, "Notes on it", B]), none);
        assert_eq!(
            read(&[&format!("{one} {A}"), two, &format!("{three} {B}")]),
            [two]
        );
        assert_eq!(read(&[one, A, two]), [two]);
        assert_eq!(read(&[one, &format!("{two} {A}")]), [one]);
        assert_eq!(read(&["Case 1", "Case 2", one, A, two, B]), none);
        assert_eq!(read(&["Case 4: The diner"]), ["Case 4: The diner"]);
        assert_eq!(read(&[A, B]), none);
        // Links outside the cases are any of theirs: only as many as they fall short are missing.
        assert_eq!(read(&[one, two, A, B]), none);
        assert_eq!(read(&[A, B, one]), none);
        assert_eq!(read(&[one, two, three, A, B]), [which("One")]);
        assert_eq!(
            read(&[one, two, three, A]),
            [which("One"), which("Another")]
        );
        assert_eq!(
            read(&[A, one, two, three]),
            [which("One"), which("Another")]
        );
        assert_eq!(read(&[one, two, three, &format!("{A} {B}"), C]), none);
        // A reused case needs no link, nor does one with its earlier script's Doc; the word in a note is only a word.
        assert_eq!(read(&[one, A, two, "Reuse this one"]), none);
        assert_eq!(
            read(&[
                &format!("{one} {A}"),
                &format!(
                    "{two} https://docs.google.com/document/d/abcdefghijklmnopqrstuvwxyz/edit"
                )
            ]),
            none
        );
        assert_eq!(
            read(&[one, two, "Case 3 - Reuse: The diner", A, B]),
            [one, two]
        );
        assert_eq!(
            read(&[one, two, three, "Notes: we reuse the B-roll", A, B]),
            [which("One")]
        );
        assert_eq!(
            read(&["We reuse the B-roll", one, two, three, A, B]),
            [which("One")]
        );
    }

    #[test]
    fn a_compilation_card_reads_its_cases_and_reuses() {
        let desc = "Case 1:\nhttps://www.youtube.com/watch?v=aaaaaaaaaaa\nCase 2 - Reuse:\nhttps://youtu.be/bbbbbbbbbbb https://trello.com/c/AbCdEf12 (Case 4)\nThumb:\nhttps://example.com/thumb.png";
        let links = card_links(desc, &[]);
        assert_eq!(links.len(), 2);
        assert_eq!(
            line(&links[0]),
            "https://www.youtube.com/watch?v=aaaaaaaaaaa"
        );
        assert_eq!(
            line(&links[1]),
            "REUSE https://youtu.be/bbbbbbbbbbb https://trello.com/c/AbCdEf12 case 4"
        );
        assert_eq!(
            card_id("https://trello.com/c/AbCdEf12/12-name"),
            Some("AbCdEf12".to_owned())
        );
        assert_eq!(card_id("https://trello.com/b/AbCdEf12"), None);
    }

    #[test]
    fn a_kanban_link_is_the_card_open_on_it() {
        let card = Some("AbCdEf12".to_owned());
        for link in [
            "https://kanban.spheceo.com/b/BoArD123/a-board?card=AbCdEf12",
            "https://kanban.spheceo.com/b/BoArD123?view=1&card=AbCdEf12#top",
            "kanban.spheceo.com/b/BoArD123/a-board?card=AbCdEf12 (the card)",
        ] {
            assert_eq!(card_id(link), card, "{link}");
        }
        for link in [
            "https://kanban.spheceo.com/b/BoArD123/a-board",
            "https://kanban.spheceo.com/b/BoArD123/a-board and ?card=AbCdEf12",
            "https://kanban.spheceo.com/",
        ] {
            assert_eq!(card_id(link), None, "{link}");
        }
        // On a compilation card, the earlier card a reused case is on.
        let links = card_links("Case 2 - Reuse:\nhttps://youtu.be/bbbbbbbbbbb https://kanban.spheceo.com/b/BoArD123/a-board?card=AbCdEf12 (Case 4)", &[]);
        assert_eq!(
            links.iter().map(line).collect::<Vec<_>>(),
            ["REUSE https://youtu.be/bbbbbbbbbbb https://trello.com/c/AbCdEf12 case 4"]
        );
    }

    #[test]
    fn a_case_card_finds_its_footage_and_article() {
        let (footage, article) = case_links(
            "Footage: https://drive.google.com/drive/folders/abcdefghij12\nhttps://news.example.com/story/1.",
            &[],
        );
        assert_eq!(
            footage.as_deref(),
            Some("https://drive.google.com/drive/folders/abcdefghij12")
        );
        assert_eq!(article.as_deref(), Some("https://news.example.com/story/1"));
        assert!(same_video(
            "https://youtu.be/aaaaaaaaaaa?t=63",
            "https://youtu.be/aaaaaaaaaaa?t=1m3s"
        ));
    }
}
