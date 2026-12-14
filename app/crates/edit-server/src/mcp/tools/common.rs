//! What every tool reads and saves through (edit_tools.ts's small readers, `live`, and the store's update as the
//! agent's): arguments read as serde_json's `as_*` would, the project as it is, and a save kept as the tool's.

use std::sync::Arc;

use edit_core::{Clip, Keyframe, Project};
use serde_json::Value;

use crate::mcp::registry::ToolCall;
use crate::mcp::ORIGIN;
use crate::store::Live;
use crate::App;

/// The project as it is now; `missing` when it's gone.
pub fn live(app: &App, id: &str) -> Result<Live, String> {
    live_or(app, id, "project vanished")
}

pub fn live_or(app: &App, id: &str, missing: &str) -> Result<Live, String> {
    app.store.get(id).ok_or_else(|| missing.to_owned())
}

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

/// File and engine work off the async workers.
pub async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| format!("it crashed ({error}); this is a bug in Edit"))?
}

/// `serde_json::from_value::<Vec<String>>`, its error as serde words it.
pub fn strings(value: Option<&Value>, prefix: &str) -> Result<Vec<String>, String> {
    serde_json::from_value::<Vec<String>>(value.cloned().unwrap_or(Value::Null))
        .map_err(|error| format!("{prefix}{error}"))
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

/// A whole number argument at least 0.
pub fn uint(call: &ToolCall, name: &str) -> Option<i64> {
    call.int(name).filter(|value| *value >= 0)
}

/// The app of a call.
pub fn app(call: &ToolCall) -> &Arc<App> {
    &call.app
}

/// Seconds as a timeline frame at the project's rate (rounded).
pub fn frame_of(project: &Project, seconds: f64) -> i64 {
    round(seconds * project.fps())
}
