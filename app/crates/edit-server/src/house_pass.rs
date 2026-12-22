//! The house words, by themselves (house_words_pass.ts; Sphe, Nov 17): when an agent's turn that changed the edit ends
//! (turn_end.rs), and in `finish_edit`, the whole timeline is gone over as saved: the footage's and recordings' sound
//! muted at each house word, the narration's all but its first sound, every text on screen starred, a "not muted"
//! marker respected.
//!
//! It only adds: a mute already there is never taken away, and an edit already right is left alone (no new revision).
//! Only what's been heard already is read: a file not transcribed yet is never waited on here. The person reads one
//! line of it, and only when it did something.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use edit_core::{Clip, ClipContent, Media, MediaKind, Mute, Project};
use serde_json::{json, Value};

use crate::subtitles::{
    footage_sound, mute_of, muted_words, star_on_screen, starred_words, suggestions, timed_words,
    voiceover_sound, Kept, NOT_MUTED,
};
use crate::transcribe::Transcript;
use crate::App;

/// Who the pass's saves are from: Edit's own work, never the agent's or a person's.
const ORIGIN: &str = "house-words";
/// The most reworded lines listed; the rest are counted.
const LINES: usize = 30;

/// House words muted in the narration and in the rest of the sound, words starred on screen, and the lines reworded.
#[derive(Debug, Default, PartialEq)]
pub struct Passed {
    pub narration: usize,
    pub sound: usize,
    pub starred: usize,
    /// Clip, start, before, after.
    pub lines: Vec<(String, i64, String, String)>,
}

impl Passed {
    fn nothing(&self) -> bool {
        self.narration + self.sound + self.starred == 0
    }

    /// "Muted 3 house words in the narration, and starred 1 on screen."
    pub fn line(&self) -> String {
        let words =
            |count: usize| format!("{count} house word{}", if count == 1 { "" } else { "s" });
        let mut muted = Vec::new();
        if self.narration > 0 {
            muted.push(format!("{} in the narration", words(self.narration)));
        }
        if self.sound > 0 {
            let count = if muted.is_empty() {
                words(self.sound)
            } else {
                self.sound.to_string()
            };
            muted.push(format!("{count} in the footage's sound"));
        }
        let muted = muted.join(" and ");
        match (muted.is_empty(), self.starred) {
            (false, 0) => format!("Muted {muted}."),
            (false, count) => format!("Muted {muted}, and starred {count} on screen."),
            (true, count) => format!("Starred {} on screen.", words(count)),
        }
    }

    /// As `finish_edit` answers it.
    pub fn said(&self) -> Value {
        let lines: Vec<Value> = self
            .lines
            .iter()
            .take(LINES)
            .map(|(clip, start, before, after)| json!({ "clip": clip, "start": start, "before": before, "after": after }))
            .collect();
        let mut out = json!({ "narration": self.narration, "sound": self.sound, "starred": self.starred, "line": self.line() });
        if let Some(fields) = out.as_object_mut().filter(|_| !lines.is_empty()) {
            fields.insert(
                "lines_changed".into(),
                json!({ "count": self.lines.len(), "lines": lines }),
            );
        }
        out
    }
}

/// What's to be muted: by clip, the media it was heard in and the mutes.
type Adds = BTreeMap<String, (String, Vec<Mute>)>;

/// The sound the pass hears: footage's, narration's (true), and recordings' (a 911 call).
pub(crate) fn heard_sound(project: &Project, end: i64) -> Vec<(&Clip, bool)> {
    let narration = voiceover_sound(project, 0, end);
    let mut out: Vec<(&Clip, bool)> = footage_sound(project, 0, end)
        .into_iter()
        .map(|clip| (clip, false))
        .chain(narration.into_iter().map(|clip| (clip, true)))
        .collect();
    let known: HashSet<&str> = out.iter().map(|(clip, _)| clip.id.as_str()).collect();
    let recordings: Vec<(&Clip, bool)> = project
        .clips
        .iter()
        .filter(|clip| matches!(clip.content, ClipContent::Audio { .. }))
        .filter(|clip| !known.contains(clip.id.as_str()))
        .filter(|clip| project.track(&clip.track).is_some_and(|track| !track.muted))
        .filter(|clip| {
            clip.media_id()
                .and_then(|id| project.media(id))
                .is_some_and(|media| media.kind == MediaKind::Audio && crate::ears::speech(media))
        })
        .map(|clip| (clip, false))
        .collect();
    out.extend(recordings);
    out
}

/// The mutes for the house words in the transcripts already made, and the words kept unmuted. `words_of`: a media's
/// transcript, None when it hasn't been heard.
#[allow(clippy::cast_precision_loss)]
fn found(
    project: &Project,
    end: i64,
    words_of: impl Fn(&Media) -> Option<Arc<Transcript>>,
) -> (Adds, Vec<Kept>) {
    let (fps, extra) = (project.fps(), muted_words(project));
    let (mut adds, mut kept) = (Adds::new(), Vec::new());
    for (clip, narration) in heard_sound(project, end) {
        let ClipContent::Audio {
            media: id,
            source_in,
            speed,
            ..
        } = &clip.content
        else {
            continue;
        };
        let Some(played) = project.media(id) else {
            continue;
        };
        // Cleaned sound is its footage's: the words, and the ones kept unmuted, are the source's.
        let media = crate::captions_core::sound_source(project, played);
        let (from, to) = (*source_in, source_in + clip.duration as f64 / fps * speed);
        let on_timeline =
            |ms: f64| (clip.start as f64 / fps + (ms / 1000.0 - source_in) / speed) * 1000.0;
        let mut keep = |term: &str, at: f64, (start, end): (f64, f64)| {
            kept.push(Kept {
                term: term.to_owned(),
                at_ms: on_timeline(at),
                timeline_ms: (on_timeline(start), on_timeline(end)),
            });
        };
        let marked = media
            .markers
            .iter()
            .filter(|marker| marker.name == NOT_MUTED);
        let Some(transcript) = words_of(media) else {
            // Not heard yet: a word kept unmuted there is still known by its marker.
            for marker in marked.filter(|marker| (from..=to).contains(&marker.time)) {
                let at = marker.time * 1000.0;
                keep(&marker.note, at, (at - 250.0, at + 250.0));
            }
            continue;
        };
        let unmuted: Vec<f64> = marked.map(|marker| marker.time * 1000.0).collect();
        let words = timed_words(&transcript.words, from, to);
        let mut fresh = Vec::new();
        for said in suggestions(&words, false, from * 1000.0, to * 1000.0, &extra) {
            let near = (said.start_ms - 250.0)..=(said.end_ms + 250.0);
            if unmuted.iter().any(|at| near.contains(at)) {
                keep(&said.term, said.at_ms, (said.start_ms, said.end_ms));
            } else {
                fresh.push(mute_of(&said, &words, narration));
            }
        }
        if !fresh.is_empty() {
            adds.insert(clip.id.clone(), (id.clone(), fresh));
        }
    }
    (adds, kept)
}

fn text_of(clip: &Clip) -> Option<&str> {
    match &clip.content {
        ClipContent::Text { text, .. } => Some(text),
        _ => None,
    }
}

/// Adds the mutes and the stars to `project`; what it changed.
fn apply(project: &mut Project, adds: &Adds, kept: &[Kept], narration: &HashSet<String>) -> Passed {
    let mut out = Passed::default();
    for clip in &mut project.clips {
        let Some((heard_in, fresh)) = adds.get(&clip.id) else {
            continue;
        };
        let ClipContent::Audio { media, mutes, .. } = &mut clip.content else {
            continue;
        };
        // A clip changed since it was heard (another file in it) waits for the next turn's pass.
        if media != heard_in {
            continue;
        }
        let fresh: Vec<Mute> = fresh
            .iter()
            .filter(|new| {
                !mutes
                    .iter()
                    .any(|had| had.from < new.to && had.to > new.from)
            })
            .copied()
            .collect();
        let count = if narration.contains(&clip.id) {
            &mut out.narration
        } else {
            &mut out.sound
        };
        *count += fresh.len();
        mutes.extend(fresh);
        mutes.sort_by(|a, b| a.from.total_cmp(&b.from));
    }
    let before: BTreeMap<String, String> = project
        .clips
        .iter()
        .filter_map(|clip| Some((clip.id.clone(), text_of(clip)?.to_owned())))
        .collect();
    let (end, extra) = (project.duration().max(1), starred_words(project));
    star_on_screen(project, 0, end, false, &extra, kept);
    for clip in &project.clips {
        let (Some(was), Some(now)) = (before.get(&clip.id), text_of(clip)) else {
            continue;
        };
        if was != now {
            let words = was.split_whitespace().zip(now.split_whitespace());
            out.starred += words.filter(|(was, now)| was != now).count();
            out.lines
                .push((clip.id.clone(), clip.start, was.clone(), now.to_owned()));
        }
    }
    out.lines.sort_by(|a, b| (a.1, &a.0).cmp(&(b.1, &b.0)));
    out
}

/// Mutes and stars the house words over the whole timeline: what it did, or None when the edit was already right
/// (nothing saved).
pub async fn pass(app: &Arc<App>, id: &str) -> Result<Option<Passed>, String> {
    let Some(live) = app.store.get(id) else {
        return Ok(None);
    };
    let (own, project) = (Arc::clone(app), Arc::clone(&live.project));
    let found = crate::mcp::tools::common::blocking(move || {
        let end = project.duration().max(1);
        let heard = crate::checks::heard(&own, &project);
        let (adds, kept) = found(&project, end, |media| heard.get(&media.id).map(Arc::clone));
        let narration: HashSet<String> = voiceover_sound(&project, 0, end)
            .into_iter()
            .map(|clip| clip.id.clone())
            .collect();
        // Tried on a copy first: an edit already right is never saved again.
        let tried = apply(&mut (*project).clone(), &adds, &kept, &narration);
        Ok((!tried.nothing()).then_some((adds, kept, narration)))
    })
    .await?;
    let Some((adds, kept, narration)) = found else {
        return Ok(None);
    };
    let (_, passed) = app.store.update(id, ORIGIN, |edited| {
        Ok(apply(edited, &adds, &kept, &narration))
    })?;
    Ok((!passed.nothing()).then_some(passed))
}

/// An effect's source is controlled by the agent. Report visible house words
/// without rewriting its JavaScript or touching non-visible implementation text.
pub fn effect_line(project: &Project, code: &str) -> String {
    let mut found = std::collections::BTreeSet::new();
    let extra = starred_words(project);
    for piece in crate::checks::content::shown_words(code) {
        if crate::subtitles::is_video_title(&project.name, &piece) {
            continue;
        }
        let words: Vec<_> = piece
            .split_whitespace()
            .enumerate()
            .map(|(i, w)| crate::subtitles::TimedWord {
                text: w.into(),
                start_ms: i as f64 * 100.,
                end_ms: i as f64 * 100. + 50.,
                speaker: None,
            })
            .collect();
        for hit in suggestions(&words, false, f64::MIN, f64::MAX, &extra) {
            found.insert(hit.term);
        }
    }
    if found.is_empty() {
        String::new()
    } else {
        format!(
            "Star these visible house words in the effect: {}",
            found.into_iter().collect::<Vec<_>>().join(", ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effect_house_words_are_reported_and_titles_spared() {
        let mut project = edit();
        assert!(!effect_line(&project, "<div>Drug deal gone wrong</div>").is_empty());
        project.name = "Drug deal gone wrong".into();
        assert!(effect_line(&project, "<div>Drug deal gone wrong</div>").is_empty());
    }

    /// Footage saying "fucking", a narration take saying "kill", a caption saying "Drug" (house_words_pass.test.ts).
    fn edit() -> Project {
        serde_json::from_value(json!({
            "version": 1, "id": "p", "name": "The Walmart standoff case", "next_id": 10,
            "settings": { "width": 1920, "height": 1080, "fps": 30 },
            "tracks": [{ "id": "v1", "kind": "video" }, { "id": "a1", "kind": "audio" }, { "id": "a2", "kind": "audio" }],
            "media": [
                { "id": "m", "name": "bodycam", "path": "/b.mp4", "kind": "video", "duration": 60.0, "has_audio": true },
                { "id": "t", "name": "take", "path": "/t.mp3", "kind": "audio", "duration": 2.0, "has_audio": true },
            ],
            "clips": [
                { "id": "a", "type": "audio", "track": "a1", "start": 0, "duration": 300, "media": "m", "source_in": 0.0 },
                { "id": "vo", "type": "audio", "track": "a2", "start": 300, "duration": 60, "media": "t", "source_in": 0.0, "name": "Voice-over" },
                { "id": "c", "type": "text", "track": "v1", "start": 300, "duration": 60, "text": "Drug deal gone wrong" },
            ],
        }))
        .unwrap()
    }

    fn words(media: &Media) -> Option<Arc<Transcript>> {
        let said = match media.id.as_str() {
            "m" => vec![
                ("Stop", 1.0, 1.3),
                ("fucking", 1.35, 1.7),
                ("moving.", 1.75, 2.0),
            ],
            _ => vec![
                ("tried", 0.25, 0.5),
                ("to", 0.55, 0.65),
                ("kill", 0.7, 1.1),
                ("her.", 1.15, 1.4),
            ],
        };
        let words: Vec<Value> = said.iter().map(|(text, start, end)| json!({ "text": text, "start": start, "end": end, "speaker": "s" })).collect();
        Transcript::from_json(&json!({ "model": "test", "language": null, "words": words, "speakers": {}, "roles": {}, "colors": {} })).map(Arc::new)
    }

    fn run(project: &mut Project, words: impl Fn(&Media) -> Option<Arc<Transcript>>) -> Passed {
        let end = project.duration();
        let (adds, kept) = found(project, end, words);
        apply(project, &adds, &kept, &HashSet::from(["vo".to_owned()]))
    }

    fn mutes(project: &Project, id: &str) -> Vec<(f64, f64)> {
        match &project.clip(id).unwrap().content {
            ClipContent::Audio { mutes, .. } => {
                mutes.iter().map(|mute| (mute.from, mute.to)).collect()
            }
            _ => Vec::new(),
        }
    }

    #[test]
    fn house_words_are_muted_and_starred_once() {
        let mut project = edit();
        let passed = run(&mut project, words);
        assert_eq!((passed.narration, passed.sound, passed.starred), (1, 1, 1));
        assert_eq!(
            passed.said()["lines_changed"]["lines"][0]["after"],
            "D*** deal gone wrong"
        );
        // "kill" said 0.7–1.1 s: its first sound is heard, the rest muted.
        let narration = mutes(&project, "vo");
        assert!(
            narration.len() == 1 && narration[0].0 > 0.7 && narration[0].1 >= 1.1,
            "{narration:?}"
        );
        assert!(run(&mut project, words).nothing());
    }

    #[test]
    fn a_word_kept_unmuted_stays_and_so_does_the_agents_own_mute() {
        let mut value = serde_json::to_value(edit()).unwrap();
        value["media"][0]["markers"] =
            json!([{ "time": 1.35, "name": NOT_MUTED, "note": "fucking" }]);
        value["clips"][0]["mutes"] = json!([{ "from": 1.75, "to": 2.0 }]);
        let mut project: Project = serde_json::from_value(value).unwrap();
        assert_eq!(run(&mut project, words).sound, 0);
        assert_eq!(mutes(&project, "a"), [(1.75, 2.0)]);
    }

    #[test]
    fn a_file_not_heard_yet_is_left_and_the_videos_title_is_never_starred() {
        let mut project = edit();
        project.name = "Drug deal gone wrong".to_owned();
        assert!(run(&mut project, |_| None).nothing());
    }

    #[test]
    fn the_line_says_what_was_done() {
        let line = |narration, sound, starred| {
            Passed {
                narration,
                sound,
                starred,
                lines: Vec::new(),
            }
            .line()
        };
        assert_eq!(line(1, 1, 1), "Muted 1 house word in the narration and 1 in the footage's sound, and starred 1 on screen.");
        assert_eq!(line(3, 0, 0), "Muted 3 house words in the narration.");
        assert_eq!(line(0, 2, 0), "Muted 2 house words in the footage's sound.");
        assert_eq!(line(0, 0, 2), "Starred 2 house words on screen.");
    }
}
