//! What the agent reads after a message, unseen in the chat (media_tools.ts `messageContext`, playhead.ts): where the
//! editor's playhead is and what's under it and around it, footage that didn't come in, and a project whose footage
//! was cleared to save space. A queued message reads it as it goes, not when it was written.
//! Cached speech and the channel's teaching draft accompany the edit. Only a message taking notes consumes
//! the team's queued comments and previously unreported effect code failures.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use edit_core::{ClipContent, Project};
use serde_json::Value;

use crate::transcribe::Transcript;
use crate::App;

/// Seconds either side of the playhead whose clips are listed.
const AROUND: f64 = 15.0;

/// What the agent is told with each message while a project's footage is cleared.
pub const CLEARED_NOTE: &str = "This project's footage was cleared to save space after it was done and left untouched: its clips have no picture or sound until it's brought back, so looking at frames, rendering and exporting won't work. Don't work around it or import anything again. Tell the person so in a line and ask them to bring the footage back: reopening the project shows Bring the footage back.";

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
#[allow(clippy::cast_precision_loss)]
fn playhead_context(
    project: &Project,
    frame: f64,
    mut read: impl FnMut(&str) -> Option<Transcript>,
) -> String {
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
    let reach = (AROUND * fps).ceil() as i64;
    let (from, to) = (at - reach, at.saturating_add(reach));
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
    // Only read cached transcripts for audio overlapping the eight-second window, once per source.
    let mut heard = HashMap::new();
    let mut words = Vec::new();
    let radius = 4.0 * fps;
    for clip in &project.clips {
        let ClipContent::Audio {
            media,
            source_in,
            speed,
            ..
        } = &clip.content
        else {
            continue;
        };
        if clip.start as f64 > at as f64 + radius || (clip.end() as f64) < at as f64 - radius {
            continue;
        }
        let Some(transcript) = heard.entry(media).or_insert_with(|| read(media)) else {
            continue;
        };
        let end = source_in + clip.duration as f64 / fps * speed;
        for word in &transcript.words {
            if word.start < *source_in || word.end > end {
                continue;
            }
            let placed = clip.start as f64 + (word.start - source_in) / speed * fps;
            if (placed - at as f64).abs() <= radius {
                words.push((placed, word.text.clone()));
            }
        }
    }
    if !words.is_empty() {
        words.sort_by(|a, b| a.0.total_cmp(&b.0));
        let text = words
            .into_iter()
            .take(60)
            .map(|(_, text)| text)
            .collect::<Vec<_>>()
            .join(" ");
        lines.push(format!("Said around it: \"{text}\""));
    }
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
    let used: HashSet<&str> = project
        .clips
        .iter()
        .filter_map(edit_core::Clip::media_id)
        .collect();
    let left: Vec<&str> = project
        .media
        .iter()
        .filter(|media| without.contains(&media.id) && used.contains(media.id.as_str()))
        .map(|media| media.name.as_str())
        .collect();
    let mut lines = Vec::new();
    if !missing.is_empty() {
        let names: Vec<&str> = missing.iter().map(|media| media.name.as_str()).collect();
        lines.push(format!("FOOTAGE MISSING: {}. Its clips have no picture or sound here, and Edit is still trying to bring it in; exporting and sharing wait until it's here or no clip uses it. Don't cut around it or import it again unasked: say so in a line where it matters. When the person asks you to fix it, take out every clip that uses it (its sound too), and either close the gap or cover it with other footage, whichever the story needs, keeping the narration in sync.", crate::missing_media::line(&names)));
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
    notes: bool,
) -> String {
    let Some(live) = app.store.get(id) else {
        return String::new();
    };
    let project = Arc::clone(&live.project);
    let reader = Arc::clone(app);
    let mut context = tokio::task::spawn_blocking(move || {
        let app = &reader;
        let id = &project.id;
        let home = app.store.home();
        let mut context = String::new();
        let mut problems = Vec::new();
        let gone = missing_for_agent(home, &project);
        if !gone.is_empty() {
            problems.push(gone);
        }
        if notes {
            problems.extend(crate::effects::render::untold_failures(app, id));
        }
        if !problems.is_empty() {
            context.push_str(&format!("\n\n(Edit, automatically) {}", problems.join(" ")));
        }
        if crate::archive::cleared_of(app, id).is_some() && !crate::archive::back_running(app, id) {
            context.push_str(&apart(CLEARED_NOTE.to_owned()));
        }
        if let Some(frame) = playhead {
            context.push_str(&playhead_context(&project, frame, |media| {
                let source =
                    crate::mcp::tools::footage::sound_source(&project, project.media(media)?);
                crate::captions_core::cached_transcript(app, source)
            }));
        }
        if project
            .channel
            .as_deref()
            .is_some_and(|channel| !channel.is_empty())
        {
            let draft = crate::teaching::read_draft(home, id);
            context.push_str(&apart(crate::teaching::draft_context(&draft)));
        }
        context
    })
    .await
    .unwrap_or_default();
    if notes {
        context.push_str(&apart(
            crate::feedback::queued_context(app, &live.project).await,
        ));
    }
    context
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio(media: &str, start: i64, duration: i64, source: f64, speed: f64) -> edit_core::Clip {
        serde_json::from_value(serde_json::json!({
            "type":"audio", "id":format!("{media}-{start}"), "track":"a1",
            "media":media, "start":start, "duration":duration, "source_in":source, "speed":speed
        }))
        .unwrap()
    }

    fn word(text: &str, start: f64) -> crate::transcribe::Word {
        crate::transcribe::Word {
            text: text.into(),
            start,
            end: start + 0.1,
            speaker: None,
            confidence: None,
        }
    }

    #[test]
    fn speech_follows_trimmed_and_sped_up_audio_in_timeline_order() {
        let mut project = Project::new("p1-1".into(), "One".into(), edit_core::Settings::default());
        project.clips = vec![
            audio("voice", 300, 180, 0.0, 1.0),
            audio("footage", 180, 90, 10.0, 2.0),
            audio("far", 600, 30, 0.0, 1.0),
        ];
        let said = playhead_context(&project, 300.0, |id| {
            Some(Transcript {
                words: match id {
                    "voice" => vec![word("now", 0.0), word("later", 4.0), word("outside", 4.1)],
                    "footage" => vec![
                        word("before", 9.9),
                        word("start", 10.0),
                        word("fast", 15.0),
                        word("cut", 15.95),
                    ],
                    _ => panic!("read distant audio"),
                },
                ..Default::default()
            })
        });
        assert!(said.contains("Said around it: \"start fast now later\"\nWithin 15 s:"));
    }

    #[test]
    fn repeated_audio_reads_once_and_limits_speech_to_sixty_words() {
        let mut project = Project::new("p1-1".into(), "One".into(), edit_core::Settings::default());
        project.clips = vec![
            audio("voice", 0, 90, 0.0, 1.0),
            audio("voice", 90, 90, 0.0, 1.0),
        ];
        let mut reads = 0;
        let said = playhead_context(&project, 90.0, |_| {
            reads += 1;
            Some(Transcript {
                words: (0..35)
                    .map(|n| word("hello", f64::from(n) / 20.0))
                    .collect(),
                ..Default::default()
            })
        });
        assert_eq!(reads, 1);
        assert_eq!(said.matches("hello").count(), 60);
    }

    #[test]
    fn times_read_as_minutes_and_tenths() {
        assert_eq!(clock(0.0), "0:00.0");
        assert_eq!(clock(62.54), "1:02.5");
        assert_eq!(clock(600.0), "10:00.0");
    }

    #[test]
    fn an_empty_edit_says_nothing_is_under_the_playhead() {
        let project = Project::new("p1-1".into(), "One".into(), edit_core::Settings::default());
        let said = playhead_context(&project, 30.0, |_| None);
        assert!(said.starts_with("\n\n(Edit, automatically) The playhead is at 0:01.0 (frame 30)"));
        assert!(said.ends_with("Under the playhead: nothing"));
    }
}
