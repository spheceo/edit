//! What the agent reads after a message, unseen in the chat (media_tools.ts `messageContext`, playhead.ts): where the
//! editor's playhead is and what's under it and around it, footage that didn't come in, and a project whose footage
//! was cleared to save space. A queued message reads it as it goes, not when it was written.
//!
//! Left for later slices: the words heard around the playhead (transcripts), the effects whose render failed for
//! their code, the teaching draft and the team's queued notes.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use edit_core::Project;
use serde_json::Value;

use crate::App;

/// Seconds either side of the playhead whose clips are listed.
const AROUND: f64 = 15.0;

/// What the agent is told with each message while a project's footage is cleared.
pub const CLEARED_NOTE: &str = "This project's footage was cleared to save space after it was done and untouched for 30 days: its clips have no picture or sound until it's brought back, so looking at frames, rendering and exporting won't work. Don't work around it or import anything again. Tell the person so in a line and ask them to bring the footage back: reopening the project shows Bring the footage back.";

/// "1:02.5".
fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.0);
    let minutes = (seconds / 60.0).floor();
    format!("{minutes:.0}:{:04.1}", seconds - minutes * 60.0)
}

/// One clip in a line: id, track, kind and name, where it is and what it plays.
fn line(project: &Project, clip: &edit_core::Clip, fps: f64) -> String {
    let value = serde_json::to_value(clip).unwrap_or(Value::Null);
    let kind = value.get("type").and_then(Value::as_str).unwrap_or("clip");
    let track = project
        .track_label(&clip.track)
        .unwrap_or_default()
        .to_lowercase();
    let mut what = vec![format!("{} {track} {kind}", clip.id)];
    if let Some(name) = clip.name.as_deref().filter(|name| !name.is_empty()) {
        what.push(format!("\"{name}\""));
    }
    if kind == "text" {
        if let Some(text) = value.get("text").and_then(Value::as_str) {
            what.push(format!("\"{}\"", super::chat::take_chars(text, 80)));
        }
    }
    if matches!(kind, "video" | "audio") {
        if let Some(media) = value
            .get("media")
            .and_then(Value::as_str)
            .and_then(|id| project.media.iter().find(|one| one.id == id))
        {
            let source_in = value
                .get("source_in")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let speed = value.get("speed").and_then(Value::as_f64).unwrap_or(1.0);
            let faster = if (speed - 1.0).abs() > f64::EPSILON {
                format!(", {speed}×")
            } else {
                String::new()
            };
            what.push(format!("({} @ {source_in:.1} s{faster})", media.name));
        }
    }
    #[allow(clippy::cast_precision_loss)]
    let (start, end) = (clip.start as f64, clip.end() as f64);
    what.push(format!(
        "frames {}–{} ({}–{})",
        clip.start,
        clip.end(),
        clock(start / fps),
        clock(end / fps)
    ));
    what.join(" ")
}

/// What the agent reads after a message sent with the playhead at `frame`.
pub fn playhead_context(project: &Project, frame: f64) -> String {
    let fps = project.fps();
    #[allow(clippy::cast_possible_truncation)]
    let at = frame.max(0.0).round() as i64;
    let section = edit_core::sections(project)
        .parts
        .iter()
        .find(|part| part.start <= at && at < part.end)
        .map(|part| format!(", in {}", part.label))
        .unwrap_or_default();
    let under: Vec<&edit_core::Clip> = project
        .clips
        .iter()
        .filter(|clip| clip.contains(at))
        .collect();
    #[allow(clippy::cast_possible_truncation)]
    let reach = (AROUND * fps) as i64;
    let (from, to) = (at - reach, at + reach);
    let mut near: Vec<&edit_core::Clip> = project
        .clips
        .iter()
        .filter(|clip| !clip.contains(at) && clip.start < to && clip.end() > from)
        .collect();
    near.sort_by_key(|clip| clip.start);
    #[allow(clippy::cast_precision_loss)]
    let seconds = at as f64 / fps;
    let mut lines = vec![
        String::new(),
        String::new(),
        format!("(Edit, automatically) The playhead is at {} (frame {at}){section}. Unless my message is about another moment or the whole video, or leaves where to you (\"wherever you see best\", \"once or twice in the video\": then choose by the story, and the playhead says nothing), the change is HERE: make it at this spot, check this spot, and answer in a line or two (no whole-edit review).", clock(seconds)),
        format!("Under the playhead: {}", if under.is_empty() { "nothing" } else { "" }),
    ];
    lines.extend(
        under
            .iter()
            .take(12)
            .map(|clip| format!("- {}", line(project, clip, fps))),
    );
    if !near.is_empty() {
        lines.push(format!(
            "Within {AROUND:.0} s: {}",
            if near.len() > 30 {
                format!("(the first 30 of {})", near.len())
            } else {
                String::new()
            }
        ));
        lines.extend(
            near.iter()
                .take(30)
                .map(|clip| format!("- {}", line(project, clip, fps))),
        );
    }
    lines.join("\n")
}

/// Footage that didn't come in, said with every message so it's never cut around unsaid (missing_media.ts `forAgent`).
fn missing_for_agent(home: &Path, project: &Project) -> String {
    let (_, missing) = crate::missing_media::missing_of(home, project, false);
    let without: HashSet<String> = crate::missing_media::waived(home, &project.id)
        .into_iter()
        .collect();
    let used: HashSet<String> = project
        .clips
        .iter()
        .filter_map(|clip| {
            serde_json::to_value(clip)
                .ok()?
                .get("media")?
                .as_str()
                .map(str::to_owned)
        })
        .collect();
    let left: Vec<&str> = project
        .media
        .iter()
        .filter(|media| without.contains(&media.id) && used.contains(&media.id))
        .map(|media| media.name.as_str())
        .collect();
    let mut lines = Vec::new();
    if !missing.is_empty() {
        let names: Vec<&str> = missing.iter().map(|media| media.name.as_str()).collect();
        lines.push(format!("FOOTAGE MISSING: {}. Its clips have no picture or sound here, and Edit is still trying to bring it in; exporting and sharing wait for it. Don't cut around it or import it again: say so in a line where it matters.", crate::missing_media::line(&names)));
    }
    if !left.is_empty() {
        lines.push(format!("The person went on without {}, which didn't come in: their clips play black and silent. Say so wherever that leaves a gap.", left.join(", ")));
    }
    lines.join(" ")
}

/// The context set apart from the person's words it follows: a paragraph of its own.
fn apart(context: String) -> String {
    if context.is_empty() || context.starts_with('\n') {
        context
    } else {
        format!("\n\n{context}")
    }
}

/// What the agent reads after a message to project `id`, unseen in the chat (`playhead` its frame when sent from
/// the editor).
pub async fn message_context(
    app: &Arc<App>,
    id: &str,
    playhead: Option<f64>,
    _notes: bool,
) -> String {
    let Some(live) = app.store.get(id) else {
        return String::new();
    };
    let at = playhead.map_or_else(String::new, |frame| playhead_context(&live.project, frame));
    let cleared =
        if crate::archive::cleared_of(app, id).is_none() || crate::archive::back_running(app, id) {
            at
        } else if at.is_empty() {
            CLEARED_NOTE.to_owned()
        } else {
            format!("{CLEARED_NOTE}\n\n{at}")
        };
    let home = app.store.home().to_path_buf();
    let project = Arc::clone(&live.project);
    let gone = tokio::task::spawn_blocking(move || missing_for_agent(&home, &project))
        .await
        .unwrap_or_default();
    let said = if gone.is_empty() {
        String::new()
    } else {
        format!("\n\n(Edit, automatically) {gone}")
    };
    let where_now = if said.is_empty() || cleared.is_empty() || cleared.starts_with('\n') {
        format!("{said}{cleared}")
    } else {
        format!("{said}\n\n{cleared}")
    };
    apart(where_now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_read_as_minutes_and_tenths() {
        assert_eq!(clock(0.0), "0:00.0");
        assert_eq!(clock(62.54), "1:02.5");
        assert_eq!(clock(600.0), "10:00.0");
    }

    #[test]
    fn an_empty_edit_says_nothing_is_under_the_playhead() {
        let project = Project::new("p1-1".into(), "One".into(), edit_core::Settings::default());
        let said = playhead_context(&project, 30.0);
        assert!(said.starts_with("\n\n(Edit, automatically) The playhead is at 0:01.0 (frame 30)"));
        assert!(said.ends_with("Under the playhead: nothing"));
    }
}
