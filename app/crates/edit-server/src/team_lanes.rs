//! A channel's lane as an idea's or thumbnail's agent reads it (lanes.ts `section`, `teachingOf`): the lane's style in
//! the team's words (the channel's page), and every lesson the lane has been taught, whole. A channel's ideas and
//! thumbnails are written from what it was taught and nothing else.
//!
//! The lane tools that keep a lesson from the chat (remember, forget, read_skill, other_channels, channel_videos) are
//! the agent library's, which Slice 7 brings to these runs; until then a lesson is taught from the channel's page.

use serde_json::Value;

use crate::{agent_library, channels, App};

/// Whether a channel's lane has been taught anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Teaching {
    Taught,
    Untaught,
    Unknown,
}

fn lane_words(app: &App, channel: &str, lane: &str) -> String {
    app.channels
        .channel_of(Some(channel))
        .and_then(|found| {
            found
                .pointer(&format!("/lanes/{lane}"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default()
        .trim()
        .to_owned()
}

async fn lessons(app: &App, channel: &str, lane: &str) -> Result<Vec<(String, String)>, String> {
    if !agent_library::enabled(app) {
        return Err("this computer isn't signed in".to_owned());
    }
    let taught = channels::taught_of(app, channel)
        .await
        .map_err(|error| error.message)?;
    let mut out = Vec::new();
    for item in taught
        .get(lane)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        if item.get("kind").and_then(Value::as_str) != Some("skill") {
            continue;
        }
        let (Some(key), Some(name)) = (
            item.get("key").and_then(Value::as_str),
            item.get("name").and_then(Value::as_str),
        ) else {
            continue;
        };
        let text = agent_library::version(app, key, None)
            .await?
            .and_then(|found| found.version.text)
            .unwrap_or_default();
        if !text.trim().is_empty() {
            out.push((name.to_owned(), text.trim().to_owned()));
        }
    }
    Ok(out)
}

/// Whether the channel's lane was taught anything: its words on its page, or a lesson.
pub async fn teaching_of(app: &App, channel: &str, lane: &str) -> Teaching {
    if !lane_words(app, channel, lane).is_empty() {
        return Teaching::Taught;
    }
    match lessons(app, channel, lane).await {
        Ok(found) if found.is_empty() => Teaching::Untaught,
        Ok(_) => Teaching::Taught,
        Err(_) => Teaching::Unknown,
    }
}

/// What the lane's agent is told of the channel: its name, the lane's style and its lessons. "" with no channel.
pub async fn section(app: &App, channel: Option<&str>, lane: &str, many: &str) -> String {
    let Some(channel) = channel.filter(|channel| !channel.is_empty()) else {
        return String::new();
    };
    let found = app.channels.channel_of(Some(channel));
    let title = found
        .as_ref()
        .map_or(channel, |found| channels::title_of(found))
        .to_owned();
    let mut parts = vec![format!("These are {title}'s {many}.")];
    let words = lane_words(app, channel, lane);
    if !words.is_empty() {
        parts.push(format!("## Its style, in the team's words\n{words}"));
    }
    match lessons(app, channel, lane).await {
        Ok(found) if !found.is_empty() => {
            parts.push("## What it has been taught".to_owned());
            for (name, text) in found {
                parts.push(format!("### {name}\n{text}"));
            }
        }
        Ok(_) => {}
        Err(error) => parts.push(format!(
            "(Its lessons couldn't be read just now: {error}. Say so if it matters.)"
        )),
    }
    format!(
        "\n\n# This channel's {many}\nWhat follows is everything this channel's {many} are made from, taught by the team.\n\n{}",
        parts.join("\n\n")
    )
}
