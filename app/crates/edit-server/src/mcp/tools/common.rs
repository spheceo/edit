//! What every tool reads and saves through (edit_tools.ts's small readers, `live`, and the store's update as the
//! agent's): arguments read as serde_json's `as_*` would, the project as it is, and a save kept as the tool's.

use edit_core::{Clip, ClipContent, Keyframe, Project};
use serde_json::Value;

use crate::mcp::registry::ToolCall;
use crate::mcp::ORIGIN;
use crate::store::Live;
/// The agent's save of its project: `edit` on a copy under the project's write lock, kept as this tool's change.
pub fn save<T>(
    call: &ToolCall,
    edit: impl FnOnce(&mut Project) -> Result<T, String>,
) -> Result<(Live, T), String> {
    crate::changes::as_call(&call.tool, &call.caller.key, || {
        call.app.store.update(&call.project, ORIGIN, edit)
    })
}

/// A save of a whole project made from `base` (a plan's), kept as this tool's change.
pub fn replace(
    call: &ToolCall,
    base: u64,
    project: Project,
) -> Result<Live, crate::store::UpdateError> {
    crate::changes::as_call(&call.tool, &call.caller.key, || {
        call.app
            .store
            .replace(&call.project, Some(base), project, ORIGIN)
    })
}

pub use crate::tool_work as blocking;

/// `serde_json::from_value::<Vec<String>>`, its error as serde words it.
pub fn strings(value: Option<&Value>, prefix: &str) -> Result<Vec<String>, String> {
    serde_json::from_value::<Vec<String>>(value.cloned().unwrap_or(Value::Null))
        .map_err(|error| format!("{prefix}{error}"))
}

/// The saved type tag, without serializing the clip and its keyframes.
pub(super) fn clip_type(clip: &Clip) -> &'static str {
    match &clip.content {
        ClipContent::Video { .. } => "video",
        ClipContent::Audio { .. } => "audio",
        ClipContent::Text { .. } => "text",
        ClipContent::Adjustment { .. } => "adjustment",
        ClipContent::Solid { .. } => "solid",
        ClipContent::Waveform { .. } => "waveform",
    }
}

/// A clip from its JSON, serde's error said after `prefix`.
pub fn clip_from(value: Value, prefix: &str) -> Result<Clip, String> {
    serde_json::from_value::<Clip>(value).map_err(|error| format!("{prefix}{error}"))
}

pub fn keyframes_from(value: Option<&Value>) -> Result<Vec<Keyframe>, String> {
    serde_json::from_value::<Vec<Keyframe>>(value.cloned().unwrap_or(Value::Null))
        .map_err(|error| format!("keyframes: {error}"))
}

/// A clip as JSON.
pub fn clip_json(clip: &Clip) -> Value {
    serde_json::to_value(clip).unwrap_or(Value::Null)
}

/// An object's fields, or none.
pub fn object_of(value: Option<&Value>) -> serde_json::Map<String, Value> {
    value
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// `value.toFixed(places)`.
pub fn fixed(value: f64, places: usize) -> String {
    format!("{value:.places$}")
}

/// Rust's `f64::round` as the TypeScript port rounds (half away from zero).
pub fn round(value: f64) -> i64 {
    #[allow(clippy::cast_possible_truncation)]
    {
        value.round() as i64
    }
}

pub fn floor(value: f64) -> i64 {
    #[allow(clippy::cast_possible_truncation)]
    {
        value.floor() as i64
    }
}

/// Seconds as a timeline frame at the project's rate (rounded).
pub fn frame_of(project: &Project, seconds: f64) -> i64 {
    round(seconds * project.fps())
}
