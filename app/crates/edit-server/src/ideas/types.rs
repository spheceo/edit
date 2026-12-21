//! An idea as mamagi keeps it and the page reads it (packages/edit-types/src/ideas.ts): a case repackaged into titles
//! and a thumbnail guide, then sent to the board. Fields Edit doesn't know yet are kept as they came (`rest`).

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

/// The kinds of idea, each with its own board and capability (`ideas.<workspace>`).
pub const WORKSPACES: [&str; 2] = ["interrogation", "bodycam"];

pub fn workspace_name(workspace: &str) -> &'static str {
    if workspace == "bodycam" {
        "Bodycam"
    } else {
        "Interrogation"
    }
}

/// The title niches the craft sorts a case into.
pub const NICHES: [&str; 4] = ["murder", "child-related", "karen", "other"];

/// A whole number from any JSON number (JavaScript writes times as numbers, sometimes with a fraction).
pub fn whole<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    Ok(whole_of(&Value::deserialize(deserializer)?).unwrap_or(0))
}

pub fn whole_opt<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<i64>, D::Error> {
    Ok(whole_of(&Value::deserialize(deserializer)?))
}

fn whole_of(value: &Value) -> Option<i64> {
    crate::team_docs::number(value)
}

/// A number as JavaScript writes it: whole ones without a fraction.
pub fn js_number<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
    if value.fract() == 0.0 && value.abs() < 9e15 {
        serializer.serialize_i64(*value as i64)
    } else {
        serializer.serialize_f64(*value)
    }
}

pub fn js_number_opt<S: Serializer>(value: &Option<f64>, serializer: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => js_number(value, serializer),
        None => serializer.serialize_none(),
    }
}

fn interrogation() -> String {
    "interrogation".to_owned()
}

fn draft() -> String {
    "draft".to_owned()
}

/// What an idea is made from: a YouTube video, or an article.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum Source {
    #[serde(rename = "youtube", rename_all = "camelCase")]
    Youtube {
        url: String,
        video_id: String,
        #[serde(default)]
        title: String,
        #[serde(default)]
        channel: String,
        #[serde(default, deserialize_with = "whole_opt")]
        views: Option<i64>,
        #[serde(default)]
        outlier: String,
        #[serde(default)]
        published_at: Option<String>,
        #[serde(default, serialize_with = "js_number_opt")]
        duration_seconds: Option<f64>,
        #[serde(default)]
        thumbnail: Option<String>,
    },
    #[serde(rename = "article")]
    Article {
        url: String,
        #[serde(default)]
        title: String,
        #[serde(default)]
        outlet: String,
    },
}

impl Source {
    pub fn url(&self) -> &str {
        match self {
            Self::Youtube { url, .. } | Self::Article { url, .. } => url,
        }
    }

    pub fn title(&self) -> &str {
        match self {
            Self::Youtube { title, .. } | Self::Article { title, .. } => title,
        }
    }

    pub fn video_id(&self) -> Option<&str> {
        match self {
            Self::Youtube { video_id, .. } => Some(video_id),
            Self::Article { .. } => None,
        }
    }

    /// A source's key: a video by its id, an article by its link.
    pub fn key(&self) -> String {
        match self {
            Self::Youtube { video_id, .. } => format!("youtube:{video_id}"),
            Self::Article { url, .. } => url.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Title {
    pub id: String,
    pub text: String,
    /// Who wrote it: "claude", or the person's name.
    #[serde(default)]
    pub by: String,
    #[serde(default, deserialize_with = "whole")]
    pub at: i64,
}

/// What a frame of the case's video is for.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    #[serde(default, serialize_with = "js_number")]
    pub at: f64,
    #[serde(rename = "use")]
    pub use_: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub who: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attached: Option<bool>,
}

/// A picture with the thumbnail guide: an idea's own (R2 `key`), or one already somewhere (`url`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Image {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// video, upload, card, base, frame.
    #[serde(default)]
    pub from: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<Frame>,
}

/// A piece of the footage for the script: a YouTube or Drive video, or a case reused as it was.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Footage {
    pub id: String,
    pub url: String,
    pub kind: String,
    #[serde(default)]
    pub reuse: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// A thumbnail that already worked (an approved card's cover), the guide's starting point.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Base {
    pub title: String,
    pub card_url: String,
    pub image: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Turn {
    pub role: String,
    pub text: String,
    #[serde(default, deserialize_with = "whole")]
    pub at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Value>>,
    #[serde(
        default,
        deserialize_with = "whole_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub worked_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<Image>>,
}

/// Claude's work on an idea: a repackaging or a chat turn, run on one Mac.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    pub what: String,
    pub state: String,
    #[serde(default)]
    pub holder: String,
    #[serde(default)]
    pub by: String,
    #[serde(default, deserialize_with = "whole")]
    pub started_at: i64,
    #[serde(
        default,
        deserialize_with = "whole_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub renewed_at: Option<i64>,
    #[serde(
        default,
        deserialize_with = "whole_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub ended_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub said: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Card {
    pub card_id: String,
    pub url: String,
    #[serde(default)]
    pub lane: String,
    #[serde(default)]
    pub list: String,
    #[serde(default, deserialize_with = "whole")]
    pub sent_at: i64,
    #[serde(default)]
    pub sent_by: String,
    #[serde(
        default,
        deserialize_with = "whole_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub updated_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Comment {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub at: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Changes {
    #[serde(default)]
    pub comments: Vec<Comment>,
    #[serde(default, deserialize_with = "whole")]
    pub at: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Duplicate {
    pub card_id: String,
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub list: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Idea {
    pub id: String,
    #[serde(default = "interrogation")]
    pub workspace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default)]
    pub sources: Vec<Source>,
    #[serde(default)]
    pub steer: String,
    #[serde(default)]
    pub wants_summary: bool,
    #[serde(default)]
    pub niche: Option<String>,
    #[serde(default)]
    pub titles: Vec<Title>,
    #[serde(default)]
    pub main: Option<String>,
    #[serde(default)]
    pub thumbnail_guide: String,
    #[serde(default)]
    pub guide_by: String,
    #[serde(default)]
    pub base: Option<Base>,
    #[serde(default)]
    pub images: Vec<Image>,
    #[serde(default)]
    pub summary: String,
    #[serde(default, deserialize_with = "footage_of")]
    pub footage: Vec<Footage>,
    #[serde(default)]
    pub notes: String,
    #[serde(default = "draft")]
    pub status: String,
    #[serde(default)]
    pub skipped: Option<String>,
    #[serde(default)]
    pub duplicate: Option<Duplicate>,
    #[serde(default)]
    pub card: Option<Card>,
    #[serde(default)]
    pub changes: Option<Changes>,
    #[serde(default)]
    pub run: Option<Run>,
    #[serde(default)]
    pub chat: Vec<Turn>,
    #[serde(default, deserialize_with = "whole")]
    pub created_at: i64,
    #[serde(default)]
    pub created_by: String,
    #[serde(default, deserialize_with = "whole")]
    pub updated_at: i64,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

impl crate::team_docs::Doc for Idea {
    const PROJECT_TYPE: &'static str = "idea";
    fn channel(&self) -> Option<&str> {
        self.channel.as_deref()
    }

    fn id(&self) -> &str {
        &self.id
    }

    fn set_updated_at(&mut self, at: i64) {
        self.updated_at = at;
    }
}

/// An idea's footage as a list: until Nov 2 it was one Drive folder's link.
fn footage_of<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Footage>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Array(_) => serde_json::from_value(value).unwrap_or_default(),
        Value::String(text) => footage_in(&text).0,
        _ => Vec::new(),
    })
}

/// What a footage link is: a YouTube or Drive video, a Google Doc (a script, reused), or None.
pub fn footage_kind(url: &str) -> Option<&'static str> {
    let text = url.trim();
    let lower = text.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return None;
    }
    let rest = lower
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let host_path = rest.trim_start_matches("www.").trim_start_matches("m.");
    if host_path.starts_with("youtube.com/") || host_path.starts_with("youtu.be/") {
        return Some("youtube");
    }
    if rest.starts_with("docs.google.com/document/") {
        return Some("doc");
    }
    if rest.starts_with("drive.google.com/") || rest.starts_with("docs.google.com/") {
        return Some("drive");
    }
    None
}

/// Footage as pasted: each link on its own, a reuse when its line says so ("REUSE <link>"), a Doc always a reuse.
/// Links that are neither YouTube nor Drive are given back apart.
pub fn footage_in(text: &str) -> (Vec<Footage>, Vec<String>) {
    let mut footage: Vec<Footage> = Vec::new();
    let mut refused = Vec::new();
    let Some(links) = crate::re!(r#"https?://[^\s)\]"'<>]+"#) else {
        return (footage, refused);
    };
    for line in text.split('\n').filter(|line| !line.is_empty()) {
        for found in links.find_iter(line) {
            let url = found.as_str().trim_end_matches(['.', ',', ';']).to_owned();
            let Some(kind) = footage_kind(&url) else {
                refused.push(url);
                continue;
            };
            if footage.iter().any(|one| one.url == url) {
                continue;
            }
            let rest = line.replacen(&url, "", 1).to_lowercase();
            let reuse = kind == "doc" || reuse_word(&rest);
            footage.push(Footage {
                id: short_id(),
                url,
                kind: kind.to_owned(),
                reuse,
                title: None,
                problem: None,
            });
        }
    }
    (footage, refused)
}

/// `\breuse` in a line.
fn reuse_word(line: &str) -> bool {
    line.match_indices("reuse").any(|(at, _)| {
        line.get(..at)
            .and_then(|before| before.chars().last())
            .is_none_or(|char| !(char.is_alphanumeric() || char == '_'))
    })
}

/// A footage line as Script mode reads it: "REUSE <link>" for a reuse.
pub fn footage_line(one: &Footage) -> String {
    if one.reuse {
        format!("REUSE {}", one.url)
    } else {
        one.url.clone()
    }
}

/// Eight letters and digits, as Bun's `Math.random().toString(36).slice(2, 10)`.
pub fn short_id() -> String {
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut bytes = [0u8; 8];
    let _ = getrandom::fill(&mut bytes);
    bytes
        .iter()
        .map(|byte| {
            char::from(
                ALPHABET
                    .get(usize::from(*byte) % ALPHABET.len())
                    .copied()
                    .unwrap_or(b'0'),
            )
        })
        .collect()
}

/// Random bytes as hex (a token).
pub fn hex_token(count: usize) -> String {
    let mut bytes = vec![0u8; count];
    let _ = getrandom::fill(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A fresh idea for these sources.
pub struct Fresh {
    pub workspace: String,
    pub channel: Option<String>,
    pub sources: Vec<Source>,
    pub steer: String,
    pub wants_summary: bool,
    pub images: Vec<Image>,
    pub footage: Vec<Footage>,
}

pub fn fresh(id: String, by: &str, given: Fresh) -> Idea {
    let now = crate::team_docs::now();
    Idea {
        id,
        workspace: given.workspace,
        channel: given.channel.filter(|channel| !channel.is_empty()),
        sources: given.sources,
        steer: given.steer,
        wants_summary: given.wants_summary,
        niche: None,
        titles: Vec::new(),
        main: None,
        thumbnail_guide: String::new(),
        guide_by: "claude".to_owned(),
        base: None,
        images: given.images,
        summary: String::new(),
        footage: given.footage,
        notes: String::new(),
        status: "draft".to_owned(),
        skipped: None,
        duplicate: None,
        card: None,
        changes: None,
        run: None,
        chat: Vec::new(),
        created_at: now,
        created_by: by.to_owned(),
        updated_at: now,
        rest: Map::new(),
    }
}

/// An idea's row in a list (mamagi keeps it beside the body).
pub fn summarize(idea: &Idea) -> Value {
    let video = idea
        .sources
        .iter()
        .find(|one| matches!(one, Source::Youtube { .. }));
    let first = idea.sources.first();
    let title = idea
        .main
        .clone()
        .or_else(|| idea.titles.first().map(|one| one.text.clone()))
        .unwrap_or_else(|| match first {
            None => "New idea".to_owned(),
            Some(first) if first.title().is_empty() => first.url().to_owned(),
            Some(first) => first.title().to_owned(),
        });
    let run = idea.run.as_ref();
    let step = match run {
        Some(run) if run.state == "running" || run.state == "queued" => run.step.clone(),
        Some(run) => run.error.clone(),
        None => None,
    };
    let (thumbnail, views, outlier) = match video {
        Some(Source::Youtube {
            thumbnail,
            views,
            outlier,
            ..
        }) => (
            thumbnail.clone().map_or(Value::Null, Value::String),
            views.map_or(Value::Null, Value::from),
            Value::String(outlier.clone()),
        ),
        _ => (Value::Null, Value::Null, Value::Null),
    };
    let card = idea.card.as_ref().map_or(Value::Null, |card| {
        let mut out =
            serde_json::json!({ "cardId": card.card_id, "url": card.url, "list": card.list });
        if let (Some(channel), Some(object)) = (&card.channel, out.as_object_mut()) {
            object.insert("channel".to_owned(), Value::String(channel.clone()));
        }
        out
    });
    let mut summary = serde_json::json!({
        "title": title,
        "status": idea.status,
        "run": run.map_or(Value::Null, |run| Value::String(run.state.clone())),
        "step": step,
        "sources": idea.sources.len(),
        "thumbnail": thumbnail,
        "views": views,
        "outlier": outlier,
        "card": card,
        "changes": idea.changes.as_ref().map_or(0, |changes| changes.comments.len()),
        "skipped": idea.skipped,
        "duplicate": idea.duplicate.as_ref().map(|one| one.name.clone()),
        "keys": idea.sources.iter().map(Source::key).collect::<Vec<_>>(),
        "niche": idea.niche,
        "source": first.map_or("", |first| first.title()),
    });
    if let Some(object) = summary.as_object_mut() {
        if let Some(channel) = idea.channel.as_ref().filter(|channel| !channel.is_empty()) {
            object.insert("channel".to_owned(), Value::String(channel.clone()));
        }
        // Repackaged: Home's New until its person opens it.
        if let Some(run) = run {
            if run.what == "repackage" && run.state == "done" {
                if let Some(ended) = run.ended_at {
                    object.insert("repackagedAt".to_owned(), Value::from(ended));
                }
            }
        }
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn footage_is_read_as_pasted() {
        let (footage, refused) = footage_in(
            "https://youtu.be/abcdefghijk\nREUSE https://drive.google.com/drive/folders/x.\nhttps://example.com/a\nhttps://docs.google.com/document/d/1/edit",
        );
        assert_eq!(footage.len(), 3);
        assert_eq!(footage[0].kind, "youtube");
        assert!(!footage[0].reuse);
        assert_eq!(footage[1].kind, "drive");
        assert!(footage[1].reuse);
        assert_eq!(footage[1].url, "https://drive.google.com/drive/folders/x");
        assert!(footage[2].reuse);
        assert_eq!(refused, vec!["https://example.com/a"]);
    }

    #[test]
    fn ideas_keep_what_they_dont_know() {
        let idea: Idea = serde_json::from_value(serde_json::json!({
            "id": "i1", "sources": [{ "kind": "youtube", "url": "u", "videoId": "v", "title": "t", "channel": "c",
            "views": 12.0, "outlier": "2x", "publishedAt": null, "durationSeconds": 61, "thumbnail": null }],
            "footage": "https://drive.google.com/x", "createdAt": 1.5e12, "future": { "a": 1 },
        }))
        .unwrap();
        assert_eq!(idea.workspace, "interrogation");
        assert_eq!(idea.footage.len(), 1);
        let back = serde_json::to_value(&idea).unwrap();
        assert_eq!(back["future"]["a"], 1);
        assert_eq!(back["sources"][0]["views"], 12);
        assert_eq!(back["sources"][0]["durationSeconds"], 61);
        assert_eq!(back["createdAt"], 1_500_000_000_000_i64);
        assert!(back["niche"].is_null());
        assert!(back.get("channel").is_none());
    }
}
