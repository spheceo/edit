//! A thumbnail's shape (packages/edit-types/src/thumbnails.ts): one for the server and the page. Its layers stay
//! JSON objects as the page and the drawing read them (design.rs checks and fills them in); the rest is typed, and
//! whatever a newer Edit adds rides along untouched (`rest`).

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::ideas::types::{js_number, js_number_opt, whole, whole_opt};
use crate::team_docs::{now, Doc};

/// The canvas: YouTube's 1280×720.
pub const WIDTH: f64 = 1280.0;
pub const HEIGHT: f64 = 720.0;

/// White and red captions (the face ships with Edit).
pub const WHITE_RED_FONT: &str = "Arabic-font-2013";
/// Black-box captions: the bold cut, shipped with Edit.
pub const BLACK_BOX_FONT: &str = "ITC Avant Garde Gothic";

/// The fonts a text can take: the first three ship with Edit, the rest are the Mac's own.
pub const FONTS: [(&str, &str); 6] = [
    (WHITE_RED_FONT, "the white and red captions"),
    (BLACK_BOX_FONT, "bold: the black-box captions"),
    ("Montserrat", "the older black-box face"),
    ("Helvetica Neue", "the Mac's own"),
    ("Arial Black", "heavy and wide"),
    ("Impact", "tall and condensed"),
];

/// Photoshop's few that the team uses, each 0 when untouched.
pub const ADJUST_KEYS: [&str; 9] = [
    "exposure",
    "contrast",
    "saturation",
    "vibrance",
    "warmth",
    "shadows",
    "highlights",
    "vignette",
    "sharpen",
];

/// A number as JavaScript writes it: whole ones without a fraction (Convex and the page compare them as written).
pub fn num(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9e15 {
        json!(value as i64)
    } else {
        serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
    }
}

/// Photoshop's drop shadow for the white-and-red captions: opacity 100, spread 36, size 32, angle 90 (the light
/// above), distance 6 (thumbnail_render.ts `HOUSE_SHADOW`).
pub fn house_shadow() -> Map<String, Value> {
    shadow(100.0, 90.0, 6.0, 36.0, 32.0)
}

fn shadow(opacity: f64, angle: f64, distance: f64, spread: f64, size: f64) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("color".into(), json!("#000000"));
    out.insert("opacity".into(), num(opacity));
    out.insert("angle".into(), num(angle));
    out.insert("distance".into(), num(distance));
    out.insert("spread".into(), num(spread));
    out.insert("size".into(), num(size));
    out
}

/// What a box-less caption used to be given: one still carrying any of these is drawn with the house's.
fn earlier_shadows() -> [Map<String, Value>; 3] {
    [
        shadow(70.0, 120.0, 6.0, 20.0, 20.0),
        shadow(75.0, 120.0, 6.0, 20.0, 18.0),
        shadow(100.0, 120.0, 6.0, 36.0, 32.0),
    ]
}

fn same_shadow(a: &Map<String, Value>, b: &Map<String, Value>) -> bool {
    let text = |map: &Map<String, Value>| {
        map.get("color")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase()
    };
    let number = |map: &Map<String, Value>, key: &str| map.get(key).and_then(Value::as_f64);
    text(a) == text(b)
        && ["opacity", "angle", "distance", "spread", "size"]
            .iter()
            .all(|key| number(a, key) == number(b, key))
}

/// The shadow a caption is drawn with: a box-less one still on an older house shadow takes the current one.
pub fn caption_shadow(
    has_box: bool,
    shadow: Option<Map<String, Value>>,
) -> Option<Map<String, Value>> {
    let shadow = shadow?;
    if has_box {
        return Some(shadow);
    }
    if earlier_shadows()
        .iter()
        .any(|one| same_shadow(&shadow, one))
    {
        Some(house_shadow())
    } else {
        Some(shadow)
    }
}

/// The thumbnail's pictures by id, the library's as `asset:<id>`.
pub fn asset_ref(id: &str) -> String {
    format!("asset:{id}")
}

pub fn asset_of(source: &str) -> Option<&str> {
    source.strip_prefix("asset:")
}

/// A picture the thumbnail has: made on OpenArt, uploaded, a frame, a graphic, a cut-out, or the layout drawn.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThumbImage {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub key: String,
    #[serde(default)]
    pub from: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphic: Option<Value>,
    #[serde(default, serialize_with = "js_number")]
    pub width: f64,
    #[serde(default, serialize_with = "js_number")]
    pub height: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub references: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut_from: Option<String>,
    #[serde(
        default,
        serialize_with = "js_number_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub credits: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, deserialize_with = "whole")]
    pub at: i64,
    #[serde(default)]
    pub by: String,
}

/// The thumbnail as it's drawn: the layers bottom first, each as the page and the drawing read it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Design {
    #[serde(default)]
    pub layers: Vec<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThumbTurn {
    pub role: String,
    #[serde(default)]
    pub text: String,
    #[serde(default, deserialize_with = "whole")]
    pub at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    #[serde(
        default,
        deserialize_with = "whole_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub worked_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<String>>,
}

/// Claude's turn on a thumbnail, run on one Mac under its lease (run_lease.rs).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThumbRun {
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
    pub said: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<Vec<Value>>,
}

/// A layout as it was before a change, and what the change was (undo's steps).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Step {
    #[serde(default)]
    pub design: Design,
    #[serde(default)]
    pub by: String,
    #[serde(default, deserialize_with = "whole")]
    pub at: i64,
    #[serde(default)]
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    #[serde(default)]
    pub by: String,
    #[serde(default)]
    pub text: String,
    #[serde(default, deserialize_with = "whole")]
    pub at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Settled {
    #[serde(default)]
    pub by: String,
    #[serde(default, deserialize_with = "whole")]
    pub at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A comment pinned to a spot on the thumbnail, numbered, on the version showing when it was left.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ThumbComment {
    pub id: String,
    #[serde(default, deserialize_with = "whole")]
    pub n: i64,
    #[serde(default, serialize_with = "js_number")]
    pub x: f64,
    #[serde(default, serialize_with = "js_number")]
    pub y: f64,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub by: String,
    #[serde(default, deserialize_with = "whole")]
    pub at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replies: Option<Vec<Reply>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled: Option<Settled>,
}

/// One saved version of a thumbnail's layout (V1, V2…).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ThumbVersion {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub design: Design,
    #[serde(default, deserialize_with = "whole")]
    pub at: i64,
    #[serde(default)]
    pub by: String,
}

/// The thumbnail as last drawn, under its folder, for lists and the card.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Render {
    pub key: String,
    #[serde(default, deserialize_with = "whole")]
    pub at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Thumbnail {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default)]
    pub brief: String,
    #[serde(default)]
    pub images: Vec<ThumbImage>,
    #[serde(default)]
    pub design: Design,
    #[serde(default)]
    pub render: Option<Render>,
    #[serde(default)]
    pub chat: Vec<ThumbTurn>,
    #[serde(default)]
    pub run: Option<ThumbRun>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<Vec<Step>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub future: Option<Vec<Step>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub versions: Option<Vec<ThumbVersion>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comments: Option<Vec<ThumbComment>>,
    #[serde(default, deserialize_with = "whole")]
    pub created_at: i64,
    #[serde(default)]
    pub created_by: String,
    #[serde(default, deserialize_with = "whole")]
    pub updated_at: i64,
    /// What a newer Edit keeps on it, kept as it is.
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

impl Doc for Thumbnail {
    const PROJECT_TYPE: &'static str = "thumbnail";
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

impl Thumbnail {
    pub fn image(&self, id: &str) -> Option<&ThumbImage> {
        self.images.iter().find(|one| one.id == id)
    }

    pub fn version_named(&self, wanted: &str) -> Option<&ThumbVersion> {
        let wanted = wanted.trim().to_lowercase();
        self.versions
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .find(|one| one.name.to_lowercase() == wanted)
    }

    /// The versions' names, for a refusal ("V1, V2").
    pub fn version_names(&self) -> String {
        self.versions
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .map(|one| one.name.clone())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The thumbnail's pictures, the newest 60 kept.
    pub fn add_images(&mut self, added: impl IntoIterator<Item = ThumbImage>) {
        self.images.extend(added);
        let extra = self.images.len().saturating_sub(60);
        self.images.drain(..extra);
    }
}

/// What the list shows of a thumbnail.
pub fn summarize(thumb: &Thumbnail) -> Value {
    let going = thumb
        .run
        .as_ref()
        .is_some_and(|run| run.state == "running" || run.state == "queued");
    let step = thumb.run.as_ref().and_then(|run| {
        if going {
            run.step.clone()
        } else {
            run.error.clone()
        }
    });
    let mut out = json!({
        "title": if thumb.title.is_empty() { "New thumbnail" } else { thumb.title.as_str() },
        "run": thumb.run.as_ref().map(|run| run.state.clone()),
        "step": step,
        "render": thumb.render.as_ref().map(|render| render.key.clone()),
        "layers": thumb.design.layers.len(),
        "images": thumb.images.len(),
    });
    if let (Some(channel), Some(object)) = (
        thumb.channel.as_ref().filter(|one| !one.is_empty()),
        out.as_object_mut(),
    ) {
        object.insert("channel".into(), json!(channel));
    }
    out
}

/// A fresh thumbnail.
pub fn fresh(id: &str, by: &str, title: &str, brief: &str) -> Thumbnail {
    let at = now();
    Thumbnail {
        id: id.to_owned(),
        title: title.to_owned(),
        brief: brief.to_owned(),
        created_at: at,
        created_by: by.to_owned(),
        updated_at: at,
        ..Thumbnail::default()
    }
}

/// An id like the page's (`t<time>-<random>`), with its prefix.
pub fn new_id(prefix: &str) -> String {
    let time = radix36(u64::try_from(now()).unwrap_or(0));
    let random: String = crate::ideas::types::short_id().chars().take(6).collect();
    format!("{prefix}{time}-{random}")
}

fn radix36(mut value: u64) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    loop {
        out.push(DIGITS.get((value % 36) as usize).copied().unwrap_or(b'0'));
        value /= 36;
        if value == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thumbnail_reads_and_writes_as_the_page_does() {
        let given = json!({
            "id": "t1", "title": "", "brief": "", "images": [{ "id": "a", "name": "x", "key": "k", "from": "upload", "width": 1280, "height": 720, "at": 1, "by": "me" }],
            "design": { "layers": [{ "id": "l", "kind": "image", "x": 0.5 }] }, "render": null, "chat": [], "run": null,
            "createdAt": 1, "createdBy": "me", "updatedAt": 2, "later": { "kept": true },
        });
        let thumb: Thumbnail = serde_json::from_value(given.clone()).unwrap();
        assert_eq!(serde_json::to_value(&thumb).unwrap(), given);
        assert_eq!(summarize(&thumb)["title"], "New thumbnail");
        assert_eq!(summarize(&thumb)["layers"], 1);
    }

    #[test]
    fn old_house_shadows_take_the_current_one() {
        let old = shadow(70.0, 120.0, 6.0, 20.0, 20.0);
        assert_eq!(
            caption_shadow(false, Some(old.clone())),
            Some(house_shadow())
        );
        assert_eq!(caption_shadow(true, Some(old.clone())), Some(old));
        assert!(new_id("t").starts_with('t'));
    }
}
