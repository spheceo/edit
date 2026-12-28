//! Cuts that clip a word, and `extend_clip` putting the time back (edit_review.ts `cutMidWord`, `narrationCutOff`;
//! project.ts `insertTime`; edit_tools.ts `extendClip`).
//!
//! `cut_mid_word`: footage sound whose in or out point falls inside a word that goes on past it (unless the next clip
//! carries the same moment on). `narration_cut_off`: the narrator's words just outside a voice-over's in or out point
//! that no clip plays, running on into it without a pause. `extend_clip` (no arguments fixes every one) lengthens
//! each such cut until the word is whole, latest first, putting the time into every track so the rest of the
//! timeline moves on; given clips and `seconds`, it lengthens those anyway. Only transcripts already made are read:
//! nothing is transcribed here.

use crate::fields::{Fields as _, ObjectField as _};
use edit_formats::JoinText as _;
use std::collections::{BTreeMap, HashSet};

use edit_core::{Clip, MediaKind, Project};
use serde_json::{json, Map, Value};

use crate::checks::speech::Heard;
use crate::checks::view::{is_narration, two, View};
use crate::mcp::registry::{text, Answer, ToolCall};
use crate::mcp::tools::project::linked_with;
use crate::transcribe::Word;

/// Longer than this, a word's times are the transcriber's mistake.
const LONGEST_WORD: f64 = 2.0;
/// A gap between the narrator's words (s) that ends a phrase.
const PHRASE_PAUSE: f64 = 0.6;
/// The most a clipped word may add (s); a narration cut off a whole phrase may add more.
const MOST_ADDED: f64 = 1.0;
const MOST_NARRATION: f64 = 2.5;
const EXTEND: &str =
    "extend_clip (no arguments fixes every one: the word plays to its end and the rest of the timeline moves on)";

/// A cut is the same decision in the quality report and the repair. Borrow
/// the words so checking again after each extension needs no JSON or text copies.
#[derive(Clone, Copy)]
enum Lost<'a> {
    Word(&'a str, Option<f64>),
    Phrase(&'a [Word]),
}

#[derive(Clone, Copy)]
struct WordCut<'a> {
    clip: &'a Clip,
    side: Side,
    reach: f64,
    lost: Lost<'a>,
}

impl WordCut<'_> {
    fn report(self) -> Value {
        let (at, time) = match self.side {
            Side::In => (self.clip.start, "word_starts"),
            Side::Out => (self.clip.end(), "word_ends"),
        };
        let (kind, field, words, fix) = match self.lost {
            Lost::Word(text, trim) => {
                let fix = match trim {
                   None => EXTEND.to_owned(),
                   Some(to) => format!("trim its start to after the word (to {to} s in the source): it ends the sentence before, and an earlier start would run into the narration's room"),
                };
                ("cut_mid_word", "word", text.to_owned(), fix)
            }
            Lost::Phrase(phrase) => {
                let fix = match self.side {
                   Side::In => "extend_clip (no arguments) starts the voice-over before them, moving what follows",
                   Side::Out => "extend_clip (no arguments) plays the voice-over on through them, moving what follows",
                };
                (
                    "narration_cut_off",
                    "words",
                    phrase.iter().map(|word| word.text.trim()).join_text(" "),
                    fix.to_owned(),
                )
            }
        };
        json!({
            "kind": kind, "clip": self.clip.id, "at": at, "side": self.side.word(),
            (field): words, (time): self.reach, "fix": fix
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Side {
    In,
    Out,
}

impl Side {
    fn word(self) -> &'static str {
        match self {
            Side::In => "in",
            Side::Out => "out",
        }
    }
}

/// Footage cut inside a word that goes on past the cut, unless the next clip carries the same moment on.
fn cut_mid_word<'a>(view: &View<'a>, heard: &'a Heard) -> Vec<WordCut<'a>> {
    const MARGIN: f64 = 0.06;
    let sounds: Vec<&Clip> = view
        .footage_sound()
        .filter(|clip| clip.volume_db() > -40.0)
        .collect();
    let narrations: Vec<&Clip> = view.clips().filter(|clip| is_narration(clip)).collect();
    let second = view.frames(1.0);
    let mut issues = Vec::new();
    for clip in &sounds {
        let Some(transcript) = clip.media_id().and_then(|id| heard.get(id)) else {
            continue;
        };
        let own = view.source(clip).map(|media| &media.id);
        let (from, to, _) = view.played(clip);
        let carried = |at: f64, frame: i64, into: bool| {
            sounds.iter().any(|other| {
                let (starts, stops, _) = view.played(other);
                let (meets, picks) = if into {
                    (other.end(), stops)
                } else {
                    (other.start, starts)
                };
                other.id != clip.id
                    && view.source(other).map(|media| &media.id) == own
                    && (meets - frame).abs() <= 1
                    && (picks - at).abs() <= 0.1
            })
        };
        // Beside a cut-in, even the start of a word at the cut is heard in the narration's room.
        let out_margin = if narrations
            .iter()
            .any(|voice| (0..=second).contains(&(voice.start - clip.end())))
        {
            0.0
        } else {
            MARGIN
        };
        let in_margin = if narrations
            .iter()
            .any(|voice| (0..=second).contains(&(clip.start - voice.end())))
        {
            0.0
        } else {
            MARGIN
        };
        for word in &transcript.words {
            // Most of a long transcript belongs to other clips. Reject those
            // before measuring the letters of a squeezed word at a cut.
            if word.end <= from || word.start >= to || word.end - word.start > LONGEST_WORD {
                continue;
            }
            let over = word.spoken_end();
            let text = word.text.trim();
            if word.start < to - out_margin
                && over > to + MARGIN
                && word.end > from
                && !carried(to, clip.end(), false)
            {
                issues.push(WordCut {
                    clip,
                    side: Side::Out,
                    reach: two(over),
                    lost: Lost::Word(text, None),
                });
            }
            if word.start < from - MARGIN
                && word.end > from + in_margin
                && word.start < to
                && !carried(from, clip.start, true)
            {
                // Right after a narration, the end of the sentence before is trimmed away; any other word is the
                // line's own, extended over.
                let trim = (in_margin == 0.0
                    && text
                        .trim_end_matches(['"', '”', '’', '\'', ')', ']'])
                        .ends_with(['.', '?', '!', '…']))
                .then(|| two(word.end + 0.1));
                issues.push(WordCut {
                    clip,
                    side: Side::In,
                    reach: two(word.start),
                    lost: Lost::Word(text, trim),
                });
            }
        }
    }
    issues
}

/// Words of a narrator's recording just before a voice-over's in point or after its out point that no clip plays,
/// running on into it without a pause.
fn narration_cut_off<'a>(view: &View<'a>, heard: &'a Heard) -> Vec<WordCut<'a>> {
    struct Missing<'a> {
        phrase: (usize, usize),
        pause: f64,
        issue: WordCut<'a>,
    }
    let voices: Vec<&Clip> = view
        .clips()
        .filter(|clip| {
            view.media(clip)
                .is_some_and(|media| media.kind == MediaKind::Audio)
                && view.is_voiceover(clip)
        })
        .collect();
    let mut found: Vec<Missing> = Vec::new();
    for clip in &voices {
        let Some(transcript) = clip.media_id().and_then(|id| heard.get(id)) else {
            continue;
        };
        let words = &transcript.words;
        let (from, to, _) = view.played(clip);
        let played = |word: &Word| {
            voices.iter().any(|other| {
                let (a, b, _) = view.played(other);
                other.media_id() == clip.media_id()
                    && a <= word.start + 0.02
                    && b >= word.end - 0.02
            })
        };
        let (Some(first), Some(last)) = (
            words.iter().position(|word| word.start >= from - 0.02),
            words.iter().rposition(|word| word.end <= to + 0.02),
        ) else {
            continue;
        };
        if last < first {
            continue;
        }
        let gap = |before: usize, after: usize| match (words.get(before), words.get(after)) {
            (Some(before), Some(after)) => after.start - before.end,
            _ => f64::MAX,
        };
        let phrase = |begin: usize, end: usize, pause: f64, side: Side| {
            let missing = words.get(begin..=end)?;
            let reach = two(match side {
                Side::In => missing.first()?.start,
                Side::Out => missing.last()?.end,
            });
            Some(Missing {
                phrase: (begin, end),
                pause,
                issue: WordCut {
                    clip,
                    side,
                    reach,
                    lost: Lost::Phrase(missing),
                },
            })
        };
        let mut start = first;
        while start > 0
            && first - start < 12
            && gap(start - 1, start) < PHRASE_PAUSE
            && words
                .get(start - 1)
                .is_some_and(|word| !played(word) && word.end <= from + 0.02)
        {
            start -= 1;
        }
        if start < first {
            found.extend(phrase(start, first - 1, gap(first - 1, first), Side::In));
        }
        let mut end = last;
        while end - last < 12
            && gap(end, end + 1) < PHRASE_PAUSE
            && words
                .get(end + 1)
                .is_some_and(|word| !played(word) && word.start >= to - 0.02)
        {
            end += 1;
        }
        if end > last {
            found.extend(phrase(last + 1, end, gap(last, last + 1), Side::Out));
        }
    }
    // Word numbers are local to a recording. A phrase lost between two lines belongs to the one it runs into with the shorter pause, never both.
    let keeps = |lost: &Missing| {
        found
            .iter()
            .find(|other| {
                other.issue.clip.id != lost.issue.clip.id
                    && other.issue.clip.audio_id() == lost.issue.clip.audio_id()
                    && other.phrase.0 <= lost.phrase.1
                    && lost.phrase.0 <= other.phrase.1
            })
            .is_none_or(|rival| {
                lost.pause < rival.pause
                    || (lost.pause == rival.pause && lost.issue.side == Side::In)
            })
    };
    found
        .iter()
        .filter(|lost| keeps(lost))
        .map(|lost| lost.issue)
        .collect()
}

pub use crate::timeline_insert::{extend_edges as insert_time, Inserted};

fn word_cuts<'a>(view: &View<'a>, heard: &'a Heard) -> Vec<WordCut<'a>> {
    let mut all = cut_mid_word(view, heard);
    all.extend(narration_cut_off(view, heard));
    all
}

pub(crate) fn reports(view: &View, heard: &Heard) -> Vec<Value> {
    word_cuts(view, heard)
        .into_iter()
        .map(WordCut::report)
        .collect()
}

/// The agent's `extend_clip`.
pub async fn extend_clip(call: ToolCall) -> Answer {
    let found = call.live().await?;
    crate::blocking(move || extend(&call, &found)).await?
}

// Reading transcripts, scanning the timeline, and saving the edit all run
// on a blocking worker. A repair must still refer to the same cut at save time.
fn extend(call: &ToolCall, found: &crate::store::Live) -> Answer {
    let app = &call.app;
    let given: Option<Vec<String>> = match call.args.array("clips") {
        Some(list) => Some(
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        ),
        None => call.string("clip").map(|one| vec![one.to_owned()]),
    };
    let side = match call.string("side") {
        None => None,
        Some("in") => Some(Side::In),
        Some("out") => Some(Side::Out),
        Some(_) => return Err("side is in or out".into()),
    };
    let seconds = call.number("seconds");
    if seconds.is_some_and(|seconds| !(seconds > 0.0 && seconds <= MOST_ADDED)) {
        return Err(format!("seconds: more than 0, at most {MOST_ADDED}").into());
    }
    let heard = crate::checks::heard(app, &found.project);
    let flagged = word_cuts(&View::new(&found.project), &heard);
    let narration: HashSet<(String, Side)> = flagged
        .iter()
        .filter(|issue| matches!(issue.lost, Lost::Phrase(_)))
        .map(|issue| (issue.clip.id.clone(), issue.side))
        .collect();
    let mut wanted: BTreeMap<(String, Side), Option<f64>> = BTreeMap::new();
    for issue in &flagged {
        if let Some(given) = &given {
            let linked = given
                .iter()
                .any(|id| linked_with(&found.project, id).contains(&issue.clip.id));
            if !given.contains(&issue.clip.id) && !linked {
                continue;
            }
        }
        if side.is_some_and(|side| side != issue.side) {
            continue;
        }
        let key = (issue.clip.id.clone(), issue.side);
        let was = wanted.get(&key).copied().flatten();
        let reach = match (issue.side, was) {
            (Side::Out, Some(was)) => issue.reach.max(was),
            (Side::In, Some(was)) => issue.reach.min(was),
            (_, None) => issue.reach,
        };
        wanted.insert(key, Some(reach));
    }
    for id in given.iter().flatten() {
        let clip = found
            .project
            .clip(id)
            .ok_or_else(|| format!("no clip {id}"))?;
        let sound = if clip.is_audio() {
            Some(clip.id.clone())
        } else {
            linked_with(&found.project, id)
                .into_iter()
                .find(|other| found.project.clip(other).is_some_and(Clip::is_audio))
        };
        let own = side.unwrap_or(Side::Out);
        if let (Some(sound), Some(_)) = (sound, seconds) {
            wanted.entry((sound, own)).or_insert(None);
        }
    }
    if wanted.is_empty() {
        return Ok(text(if given.is_none() {
            "no cut clips a word"
        } else {
            "no cut of those clips clips a word (give seconds to lengthen one anyway)"
        }));
    }
    let (_, report) = app
        .store
        .update(&call.project, crate::mcp::ORIGIN, |project| {
            repair(
                project,
                &found.project,
                &heard,
                &wanted,
                &narration,
                seconds,
            )
        })?;
    let number = |one: &Map<String, Value>, key: &str| {
        one.string(key).and_then(|said| said.parse::<f64>().ok())
    };
    let made: Vec<(f64, f64)> = report
        .iter()
        .filter_map(|one| Some((number(one, "at")?, number(one, "added_seconds")?)))
        .collect();
    let added: f64 = made.iter().map(|(_, more)| more).sum();
    let mut spans: Vec<(f64, f64)> = made
        .iter()
        .map(|(at, more)| {
            let before: f64 = made
                .iter()
                .filter(|(other, _)| other < at)
                .map(|(_, longer)| longer)
                .sum();
            (at + before, *more)
        })
        .collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let spans: Vec<String> = spans
        .iter()
        .map(|(at, more)| format!("{:.2}–{:.2}s", (at - 3.0).max(0.0), at + more + 3.0))
        .collect();
    let mut out = json!({
        "cuts": report,
        "timeline_longer_by_seconds": format!("{added:.2}"),
    });
    if !spans.is_empty() {
        out.put_if_object(
            "then",
            json!(format!(
                "add_subtitles over each span ({}), then mute_house_words over the whole timeline",
                spans.join(", ")
            )),
        );
    }
    Ok(text(crate::mcp::stable_stringify(&out)))
}

fn repair(
    project: &mut Project,
    checked: &Project,
    heard: &Heard,
    wanted: &BTreeMap<(String, Side), Option<f64>>,
    narration: &HashSet<(String, Side)>,
    seconds: Option<f64>,
) -> Result<Vec<Map<String, Value>>, String> {
    if project != checked {
        return Err("the edit changed while checking its words, run extend_clip again".to_owned());
    }
    let fps = project.fps();
    let mut done: Vec<Map<String, Value>> = Vec::new();
    let mut cuts: Vec<(String, Side, Option<f64>, i64)> = wanted
        .iter()
        .filter_map(|((clip, side), reach)| {
            let own = project.clip(clip).filter(|own| own.is_audio())?;
            let at = if *side == Side::Out {
                own.end()
            } else {
                own.start
            };
            Some((clip.clone(), *side, *reach, at))
        })
        .collect();
    // Latest first: putting time in later never moves an earlier cut.
    cuts.sort_by_key(|one| std::cmp::Reverse(one.3));
    for (id, side, first_reach, _) in cuts {
        let Some(clip) = project.clip(&id) else {
            continue;
        };
        let at = if side == Side::Out {
            clip.end()
        } else {
            clip.start
        };
        let mut pair: HashSet<String> = linked_with(project, &id).into_iter().collect();
        pair.insert(id.clone());
        let (mut added, mut moved, mut lengthened) = (0.0, 0, 0);
        let mut skipped: Option<String> = None;
        let mut reach = first_reach;
        let most = if narration.contains(&(id.clone(), side)) {
            MOST_NARRATION
        } else {
            MOST_ADDED
        };
        for pass in 0..4 {
            let Some(now) = project.clip(&id) else {
                break;
            };
            let Some((media, source_in, speed)) = now.audio_source() else {
                break;
            };
            if speed <= 0.0 {
                skipped = Some("cannot extend a clip without forward playback".to_owned());
                break;
            }
            let duration = project
                .media(media)
                .map_or(f64::INFINITY, |media| media.duration);
            let source_end = source_in + (now.duration as f64 / fps) * speed;
            let needed = match (pass, seconds, reach) {
                (0, Some(seconds), _) => seconds,
                (_, _, None) => 0.0,
                (_, _, Some(reach)) if side == Side::Out => reach + 0.05 - source_end,
                (_, _, Some(reach)) => source_in - (reach - 0.05),
            };
            let room = if side == Side::Out {
                duration - source_end
            } else {
                source_in
            };
            if added + needed > most {
                skipped = (added == 0.0).then(|| {
                    format!(
                        "the word runs {needed:.2}s past the cut: its times are off, not the cut"
                    )
                });
                break;
            }
            let frames = ((needed.min(room) / speed) * fps).ceil() as i64;
            if frames <= 0 {
                if added == 0.0 {
                    skipped = Some("no source left past the cut".to_owned());
                }
                break;
            }
            let empty = HashSet::new();
            let result = if side == Side::Out {
                insert_time(project, now.end(), frames, &pair, &empty)
            } else {
                insert_time(project, now.start, frames, &empty, &pair)
            };
            added += frames as f64 / fps;
            moved = moved.max(result.moved);
            lengthened = lengthened.max(result.lengthened);
            let still: Vec<f64> = word_cuts(&View::new(project), heard)
                .into_iter()
                .filter(|issue| issue.clip.id == id && issue.side == side)
                .map(|issue| issue.reach)
                .collect();
            if still.is_empty() {
                break;
            }
            reach = if side == Side::Out {
                still.iter().copied().reduce(f64::max)
            } else {
                still.iter().copied().reduce(f64::min)
            };
        }
        let mut one = Map::new();
        one.insert("clip".into(), json!(id));
        one.insert("side".into(), json!(side.word()));
        if let Some(why) = skipped {
            one.insert("skipped".into(), json!(why));
            done.push(one);
        } else if added > 0.0 {
            one.insert("at".into(), json!(format!("{:.2}", at as f64 / fps)));
            one.insert("added_seconds".into(), json!(format!("{added:.2}")));
            one.insert("moved".into(), json!(moved));
            one.insert("lengthened".into(), json!(lengthened));
            done.push(one);
        }
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edit_while_checking_words_cannot_extend_the_wrong_moment() {
        let mut project = Project::new("p".into(), "clip".into(), edit_core::Settings::default());
        project.clips.push(
            serde_json::from_value(json!({
                "id":"a","type":"audio","track":"a1","media":"take","start":0,"duration":30
            }))
            .unwrap(),
        );
        let checked = project.clone();
        project.clips[0].start = 90;
        let expected = project.clone();
        let wanted = BTreeMap::from([(("a".to_owned(), Side::Out), Some(1.2))]);
        let result = repair(
            &mut project,
            &checked,
            &Heard::new(),
            &wanted,
            &HashSet::new(),
            None,
        );
        assert!(result.unwrap_err().contains("edit changed"));
        assert_eq!(project, expected);
    }

    #[test]
    fn inserted_time_moves_what_follows_and_lengthens_the_cut() {
        let mut project = Project::new("p".into(), "P".into(), edit_core::Settings::default());
        let clip = |id: &str, start: i64, source_in: f64| -> Clip {
            serde_json::from_value(json!({
                "id": id, "track": "a1", "start": start, "duration": 30,
                "type": "audio", "media": "m", "source_in": source_in,
            }))
            .expect("an audio clip")
        };
        project.clips = vec![clip("a", 0, 0.0), clip("b", 30, 5.0)];
        let lengthen: HashSet<String> = ["a".to_owned()].into();
        let done = insert_time(&mut project, 30, 6, &lengthen, &HashSet::new());
        assert_eq!(done.lengthened, 1);
        assert_eq!(done.moved, 1);
        assert_eq!(project.clip("a").map(|clip| clip.duration), Some(36));
        assert_eq!(project.clip("b").map(|clip| clip.start), Some(36));
    }
}
