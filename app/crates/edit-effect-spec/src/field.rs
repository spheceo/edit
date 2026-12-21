//! The public contract in spec.json. A teacher can narrow a field's limits,
//! add choices or describe a setting. The renderer only ever receives data.
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::javascript::{safe_key, Binding};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Content,
    Controls,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Text,
    Media,
    Number,
    Integer,
    Boolean,
    Object,
    Array,
    // A nullable legacy input with no example to infer a narrower type from.
    Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Field {
    pub level: Level,
    #[serde(rename = "type")]
    pub kind: Kind,
    pub default: Value,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub nullable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_length: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<Value>,
}

pub(crate) fn is_media(s: &str) -> bool {
    s.rsplit_once('.').is_some_and(|(_, ext)| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "png"
                | "jpg"
                | "jpeg"
                | "webp"
                | "avif"
                | "gif"
                | "svg"
                | "mp4"
                | "mov"
                | "webm"
                | "m4v"
                | "wav"
                | "mp3"
                | "m4a"
        )
    })
}

pub(crate) fn file_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 400
        && !s.contains(['\\', ':', '?', '#', '%'])
        && !s.chars().any(char::is_control)
        && s.split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.'))
}

fn content(name: &str, value: &Value) -> bool {
    const CONTROLS: &str = "
        align at type mode corner side direction motion color style red shadow exit
        font titleFont follow fit strength light look layout track camera shot cam
        framing focus crop marks masks point target start end box times wordsAt lineAt
        dateOut size shake blur
        ";
    const CONTENT: &str = "
        text title date dateWords label name caption header meta words tag lines subs
        warningLines number n value from to amount num count items windows open next
        post screens notes note call channels cards centre nodes pages media files
        avatar picture video photos photo image images img bg background footage
        people person face clip segments messages bars rows charges tags titles
        speakers points events series phrases segs blocks writing shots place legend layers
        body arrows menu cuts
        ";
    !CONTROLS.split_whitespace().any(|k| k == name)
        && (value.is_string() || CONTENT.split_whitespace().any(|k| k == name))
}

impl Field {
    pub(crate) fn infer(name: &str, binding: &Binding) -> Self {
        let value = &binding.value;
        let kind = match value {
            Value::Number(_) if name == "fps" && binding.file == crate::SCENE => Kind::Number,
            Value::Number(_)
                if matches!(
                    name,
                    "frames" | "durationFrames" | "lengthFrames" | "clipFrames" | "fps" | "FPS"
                ) =>
            {
                Kind::Integer
            }
            Value::Number(_) => Kind::Number,
            Value::String(s) if is_media(s) => Kind::Media,
            Value::String(_) => Kind::Text,
            Value::Array(_) => Kind::Array,
            Value::Object(_) => Kind::Object,
            Value::Bool(_) => Kind::Boolean,
            Value::Null
                if matches!(name, "x" | "y" | "size" | "label_size" | "duration" | "max") =>
            {
                Kind::Number
            }
            Value::Null if matches!(name, "text" | "date" | "title" | "side" | "label") => {
                Kind::Text
            }
            Value::Null
                if matches!(
                    name,
                    "media" | "image" | "picture" | "avatar" | "video" | "background"
                ) =>
            {
                Kind::Media
            }
            Value::Null => Kind::Value,
        };
        let (min, max) = match (&kind, name) {
            (Kind::Integer, "frames" | "durationFrames" | "lengthFrames" | "clipFrames") => {
                (Some(1.), Some(1_000_000.))
            }
            (Kind::Integer | Kind::Number, "fps" | "FPS") => (Some(0.001), Some(240.)),
            (Kind::Number, "duration" | "seconds" | "length") => (Some(0.001), Some(86_400.)),
            (Kind::Number, "width" | "height" | "size" | "speed" | "fontSize" | "zoom") => {
                (Some(0.001), None)
            }
            (Kind::Number, "opacity" | "alpha")
                if value.as_f64().is_some_and(|v| (0.0..=1.0).contains(&v)) =>
            {
                (Some(0.), Some(1.))
            }
            _ => (None, None),
        };
        Self {
            level: if content(name, value) {
                Level::Content
            } else {
                Level::Controls
            },
            kind,
            default: value.clone(),
            nullable: value.is_null(),
            hint: binding.hint.clone(),
            min,
            max,
            max_length: None,
            choices: Vec::new(),
        }
    }

    pub(crate) fn check(&self, key: &str, value: &Value) -> Result<(), String> {
        if self.nullable && value.is_null() {
            return Ok(());
        }
        let valid = match self.kind {
            Kind::Text => value.is_string(),
            Kind::Media => value.as_str().is_some_and(|s| is_media(s) && file_name(s)),
            Kind::Number => value.is_number(),
            Kind::Integer => value.as_f64().is_some_and(|n| n.fract() == 0.),
            Kind::Boolean => value.is_boolean(),
            Kind::Object => value.is_object(),
            Kind::Array => value.is_array(),
            Kind::Value => true,
        };
        if !valid {
            return Err(format!(
                "{key} expects {}{}",
                serde_json::to_value(&self.kind).unwrap_or_default(),
                if self.kind == Kind::Media {
                    " (a media file inside the effect)"
                } else {
                    ""
                }
            ));
        }
        if !self.choices.is_empty() && !self.choices.contains(value) {
            return Err(format!(
                "{key} must be one of {}",
                Value::Array(self.choices.clone())
            ));
        }
        if let Some(n) = value.as_f64() {
            if let Some(bound) = self.min.filter(|min| n < *min) {
                return Err(format!("{key} must be at least {bound}"));
            }
            if let Some(bound) = self.max.filter(|max| n > *max) {
                return Err(format!("{key} must be at most {bound}"));
            }
        }
        if let Some(limit) = self.max_length {
            let len = value
                .as_str()
                .map(|s| s.chars().count())
                .or_else(|| value.as_array().map(Vec::len));
            if len.is_some_and(|len| len > limit) {
                return Err(format!("{key} exceeds its limit of {limit}"));
            }
        }
        Ok(())
    }
}

/// Check even newly appended or otherwise untyped data. In particular, an
/// object literal's __proto__ property has different semantics from JSON.
pub(crate) fn safe_data(value: &Value, depth: u8) -> Result<(), String> {
    if depth > 28 {
        return Err("Settings are too deeply nested".into());
    }
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                if !safe_key(k) {
                    return Err(format!("Invalid setting key {k:?}"));
                }
                safe_data(v, depth + 1)?;
            }
        }
        Value::Array(array) => {
            for v in array {
                safe_data(v, depth + 1)?;
            }
        }
        Value::String(s) if s.contains('\0') => return Err("Settings cannot contain NUL".into()),
        Value::Number(n) if n.as_f64().is_none_or(|v| v.abs() > 9_007_199_254_740_991.) => {
            return Err("Setting outside JavaScript's safe numeric range".into())
        }
        _ => {}
    }
    Ok(())
}
