//! The person's own fixes to the subtitles, kept when a run makes them again (subtitles.ts `handFixes`): a line they
//! deleted stays out, a hold they lengthened stays long, and words they corrected stay corrected, whichever of
//! `repack_subtitles` and `add_subtitles` runs.
//!
//! Each fix is noted the moment the person saves it (`note`, from `changes.rs`) in
//! `projects/subtitle-fixes/<id>.json`, so it outlives the change log's last few hundred changes; ones the log holds
//! from a build that didn't note them are read in first (`Kept::of`, by revision). An undo takes the fix back with the
//! edit. A line is known again by its words (each word's first letter and
//! length, so a starred word is the same word) at the same moment, and a correction by the sound it was made over
//! (the file and its seconds), so it follows the speech through a re-cut or a new transcript and never lands on other
//! words.
//!
//! Here too: which lines a cleanup pass reworded or deleted (`changed_lines`, the tools' `lines_changed`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use edit_core::{Clip, ClipContent, Project};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::changes::{Changes, HandEdit};

/// Names the subtitle clips, whichever tool made them.
const NAME: &str = "Subtitle";
/// Most changed lines listed, so a tool's answer stays small.
const LISTED: usize = 30;

// ── The lines a pass changed ──

/// A text clip as a cleanup pass saw it.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub clip: String,
    pub name: String,
    pub start: i64,
    pub end: i64,
    pub text: String,
}

/// The text clips up between frames `from` and `to`, in timeline order.
pub fn snapshots(project: &Project, from: i64, to: i64) -> Vec<Snapshot> {
    let mut out: Vec<Snapshot> = project
        .clips
        .iter()
        .filter(|clip| clip.start < to && clip.end() > from)
        .filter_map(|clip| match &clip.content {
            ClipContent::Text { text, .. } => Some(Snapshot {
                clip: clip.id.clone(),
                name: clip.name.clone().unwrap_or_default(),
                start: clip.start,
                end: clip.end(),
                text: text.clone(),
            }),
            _ => None,
        })
        .collect();
    out.sort_by(|a, b| a.start.cmp(&b.start).then_with(|| a.clip.cmp(&b.clip)));
    out
}

fn overlap_ratio(one: &Snapshot, other: &Snapshot) -> f64 {
    let overlap = one.end.min(other.end) - one.start.max(other.start);
    let shorter = (one.end - one.start).min(other.end - other.start).max(1);
    overlap as f64 / shorter as f64
}

/// Which text lines a pass reworded or deleted, `{count, lines: [{clip, start, before, after}]}`; None when none. A
/// clip kept in place is compared with itself. A removed subtitle (`rebuilt`: the pass made them again) is compared
/// with the one that took its place, an exact text first, so a line only retimed isn't a change; with none, it was
/// deleted (`after` null).
pub fn changed_lines(before: &[Snapshot], after: &[Snapshot], rebuilt: bool) -> Option<Value> {
    let mut taken: HashSet<usize> = HashSet::new();
    let mut by_id: HashMap<&str, usize> = HashMap::new();
    for (index, one) in after.iter().enumerate() {
        by_id.entry(&one.clip).or_insert(index);
    }
    let mut lines: Vec<(&Snapshot, Option<&str>)> = Vec::new();
    for old in before {
        if let Some((index, now)) = by_id
            .get(old.clip.as_str())
            .filter(|index| !taken.contains(index))
            .and_then(|index| after.get(*index).map(|now| (*index, now)))
        {
            taken.insert(index);
            if now.text != old.text {
                lines.push((old, Some(&now.text)));
            }
            continue;
        }
        if !rebuilt || !old.name.starts_with(NAME) {
            continue;
        }
        let nearest = |exact: bool| {
            after
                .iter()
                .enumerate()
                .filter(|(index, one)| !taken.contains(index) && one.name.starts_with(NAME))
                .filter(|(_, one)| {
                    if exact {
                        one.text == old.text
                    } else {
                        overlap_ratio(old, one) >= 0.2
                    }
                })
                .min_by(|(_, a), (_, b)| {
                    let off = |one: &Snapshot| (one.start + one.end - old.start - old.end).abs();
                    overlap_ratio(old, b)
                        .total_cmp(&overlap_ratio(old, a))
                        .then_with(|| off(a).cmp(&off(b)))
                })
        };
        match nearest(true).or_else(|| nearest(false)) {
            None => lines.push((old, None)),
            Some((index, now)) => {
                taken.insert(index);
                if now.text != old.text {
                    lines.push((old, Some(&now.text)));
                }
            }
        }
    }
    if lines.is_empty() {
        return None;
    }
    lines.sort_by(|a, b| {
        a.0.start
            .cmp(&b.0.start)
            .then_with(|| a.0.clip.cmp(&b.0.clip))
    });
    let listed: Vec<Value> = lines
        .iter()
        .take(LISTED)
        .map(|(old, now)| json!({"clip": old.clip, "start": old.start, "before": old.text, "after": now}))
        .collect();
    Some(json!({"count": lines.len(), "lines": listed}))
}

// ── The person's fixes ──

/// A line the person fixed: its words (`words_key`) and its frames.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Span {
    words: String,
    start: i64,
    end: i64,
}

/// A line whose words they corrected, and the sound it was said in.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Correction {
    #[serde(flatten)]
    span: Span,
    corrected: String,
    #[serde(flatten)]
    said: Said,
}

/// The speech under a line: the file it's in and its seconds of it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
struct Said {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    media: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_start: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_end: Option<f64>,
}

impl Said {
    /// Whether the speech is `media`'s at `start`–`end` (seconds), by half the shorter of the two.
    fn same(&self, media: &str, start: f64, end: f64) -> bool {
        let (Some(own), Some(from), Some(to)) =
            (self.media.as_deref(), self.source_start, self.source_end)
        else {
            return false;
        };
        own == media && to.min(end) - from.max(start) >= 0.5 * (to - from).min(end - start)
    }
}

/// What's kept for a project (the sidecar's shape).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
struct Kept {
    /// The revision the person's changes are noted up to.
    rev: u64,
    deleted: Vec<Span>,
    lengthened: Vec<Span>,
    corrected: Vec<Correction>,
}

/// A line's words as a re-run knows them again: each word's first letter and length.
fn words_key(text: &str) -> String {
    text.to_lowercase()
        .split_whitespace()
        .filter_map(|word| {
            let bare: String = word
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '*')
                .collect();
            let first = bare.chars().next()?;
            Some(format!("{first}{}", bare.encode_utf16().count()))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

impl Span {
    fn of(clip: &Clip) -> Self {
        Self {
            words: words_key(text_of(clip)),
            start: clip.start,
            end: clip.end(),
        }
    }

    /// Whether this is the line of `words` at `start`–`end`: overlapping it by half the shorter of the two.
    fn is(&self, words: &str, start: i64, end: i64) -> bool {
        self.words == words
            && 2 * (self.end.min(end) - self.start.max(start))
                >= (self.end - self.start).min(end - start)
    }

    fn same(&self, other: &Self) -> bool {
        self.is(&other.words, other.start, other.end)
    }
}

fn is_subtitle(clip: &Clip) -> bool {
    matches!(clip.content, ClipContent::Text { .. })
        && clip
            .name
            .as_deref()
            .is_some_and(|name| name.starts_with(NAME))
}

fn text_of(clip: &Clip) -> &str {
    match &clip.content {
        ClipContent::Text { text, .. } => text,
        _ => "",
    }
}

fn file(home: &Path, id: &str) -> PathBuf {
    home.join("projects")
        .join("subtitle-fixes")
        .join(format!("{id}.json"))
}

impl Kept {
    /// What's kept in the sidecar; an entry that doesn't read is passed over.
    fn read(home: &Path, id: &str) -> Self {
        fn list<T: serde::de::DeserializeOwned>(value: &Value, key: &str) -> Vec<T> {
            value
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|one| T::deserialize(one).ok())
                .collect()
        }
        let value = std::fs::read(file(home, id))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .unwrap_or_default();
        Self {
            rev: value.get("rev").and_then(Value::as_u64).unwrap_or(0),
            deleted: list(&value, "deleted"),
            lengthened: list(&value, "lengthened"),
            corrected: list(&value, "corrected"),
        }
    }

    /// What's kept, with the person's changes the log holds that weren't noted (`project`: as it is now).
    fn of(changes: &Changes, id: &str, project: &Project) -> Self {
        let mut kept = Self::read(&changes.home, id);
        let (rev, edits) = changes.by_hand(id, project, kept.rev, is_subtitle);
        for edit in &edits {
            kept.take(edit, &|_, _| Said::default());
        }
        kept.rev = kept.rev.max(rev);
        kept
    }

    /// One of the person's changes to a subtitle: a line deleted, put back, held longer or shorter, or reworded.
    /// `said` says what was said under the frames given, before the change.
    fn take(&mut self, edit: &HandEdit, said: &dyn Fn(i64, i64) -> Said) {
        let (old, new) = match (&edit.before, &edit.after) {
            (None, None) => return,
            (None, Some(new)) => {
                let span = Span::of(new);
                self.deleted.retain(|one| !one.same(&span));
                return;
            }
            (Some(old), None) => {
                let span = Span::of(old);
                self.lengthened.retain(|one| !one.same(&span));
                if !edit.undone {
                    self.delete(span);
                }
                return;
            }
            (Some(old), Some(new)) => (old, new),
        };
        let span = Span::of(old);
        if text_of(new) != text_of(old) {
            // Reworded again: what they wrote last is the correction, of the words it was first made to.
            let known = self
                .corrected
                .iter()
                .position(|one| {
                    one.corrected == text_of(old)
                        && one.span.is(&one.span.words, old.start, old.end())
                })
                .or_else(|| self.corrected.iter().position(|one| one.span.same(&span)))
                .map(|at| self.corrected.remove(at));
            if !edit.undone {
                let (span, heard) = match known {
                    Some(one) if one.said.media.is_some() => (one.span, one.said),
                    Some(one) => (one.span, said(old.start, old.end())),
                    None => (span, said(old.start, old.end())),
                };
                self.corrected.push(Correction {
                    span,
                    corrected: text_of(new).to_owned(),
                    said: heard,
                });
            }
        }
        // Only its own length: a line moved along by an edit before it isn't held longer.
        let words = words_key(text_of(new));
        if new.duration < old.duration && new.end() < old.end() {
            self.lengthened
                .retain(|one| !one.is(&words, new.start, old.end()));
        } else if new.duration > old.duration && new.end() > old.end() && !edit.undone {
            self.lengthen(Span::of(new));
        }
    }

    /// Keeps it, when `before` isn't it already. A home that can't be written is logged, never in the save's way.
    fn write(&self, before: &Self, home: &Path, id: &str) {
        let same = Self {
            rev: before.rev,
            ..self.clone()
        } == *before;
        if same {
            return;
        }
        let target = file(home, id);
        let written = target
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| {
                crate::files::write_atomic(
                    &target,
                    &serde_json::to_vec(self).map_err(std::io::Error::other)?,
                )
            });
        if let Err(error) = written {
            crate::diag::warn("subtitles", &format!("{id}: keeping a hand fix: {error}"));
        }
    }

    fn delete(&mut self, span: Span) {
        if !self.deleted.iter().any(|one| one.same(&span)) {
            self.deleted.push(span);
        }
    }

    fn lengthen(&mut self, span: Span) {
        match self.lengthened.iter_mut().find(|one| one.same(&span)) {
            Some(one) => one.end = one.end.max(span.end),
            None => self.lengthened.push(span),
        }
    }
}

/// The footage's sound under frames `start`–`end`: whose, and its seconds.
fn said_under(project: &Project, start: i64, end: i64) -> Said {
    let sound = crate::subtitles::footage_sound(project, start, end);
    let Some(clip) = sound
        .into_iter()
        .max_by_key(|clip| clip.end().min(end) - clip.start.max(start))
    else {
        return Said::default();
    };
    let ClipContent::Audio {
        media,
        source_in,
        speed,
        ..
    } = &clip.content
    else {
        return Said::default();
    };
    let at = |frame: i64| {
        let seconds = source_in + (frame - clip.start) as f64 / project.fps() * speed;
        Some((seconds * 1000.0).round() / 1000.0)
    };
    Said {
        media: Some(crate::captions_core::sound_source_id(project, media)),
        source_start: at(start),
        source_end: at(end),
    }
}

/// Notes what the person's own save (revision `rev`, from `before` to `after`) did to the subtitles; `undone` when it's
/// an undo or a redo, which only takes their fixes back.
pub fn note(
    changes: &Changes,
    id: &str,
    rev: u64,
    (before, after): (&Project, &Project),
    undone: bool,
) {
    let subtitles = |project: &'_ Project| -> BTreeMap<String, Clip> {
        project
            .clips
            .iter()
            .filter(|clip| is_subtitle(clip))
            .map(|clip| (clip.id.clone(), clip.clone()))
            .collect()
    };
    let (mut was, mut now) = (subtitles(before), subtitles(after));
    was.retain(|id, old| match now.get(id) {
        Some(new) if Span::of(new) == Span::of(old) && text_of(new) == text_of(old) => {
            now.remove(id);
            false
        }
        _ => true,
    });
    if was.is_empty() && now.is_empty() {
        return;
    }
    let read = Kept::read(&changes.home, id);
    let mut kept = Kept::of(changes, id, before);
    let said = |start: i64, end: i64| said_under(before, start, end);
    for (clip, old) in was {
        let edit = HandEdit {
            after: now.remove(&clip),
            before: Some(old),
            undone,
        };
        kept.take(&edit, &said);
    }
    // Put back last: a line cut out and pasted in the same place isn't deleted.
    for new in now.into_values() {
        let edit = HandEdit {
            before: None,
            after: Some(new),
            undone,
        };
        kept.take(&edit, &said);
    }
    kept.rev = kept.rev.max(rev);
    kept.write(&read, &changes.home, id);
}

/// What a subtitle run keeps of the person's fixes to the subtitles it replaces.
pub struct HandFixes(Kept);

impl HandFixes {
    /// The person's fixes to `project`'s subtitles.
    pub fn of(changes: &Changes, id: &str, project: &Project) -> Self {
        let mut kept = Kept::of(changes, id, project);
        // Lines put back since, however it was done, are no longer deleted.
        let here: Vec<Span> = project
            .clips
            .iter()
            .filter(|clip| is_subtitle(clip))
            .map(Span::of)
            .collect();
        kept.deleted
            .retain(|one| !here.iter().any(|clip| clip.same(one)));
        kept.write(&Kept::read(&changes.home, id), &changes.home, id);
        Self(kept)
    }

    /// Whether the person deleted the line `text` at `start`–`end` (frames) and hasn't put it back.
    pub fn deleted(&self, text: &str, start: i64, end: i64) -> bool {
        let words = words_key(text);
        self.0.deleted.iter().any(|one| one.is(&words, start, end))
    }

    /// Where the line `text` said from `start` to `said` ends: as long as the person held it, never past `limit`.
    pub fn held_to(&self, text: &str, start: i64, said: i64, limit: i64) -> i64 {
        let words = words_key(text);
        self.0
            .lengthened
            .iter()
            .find(|one| one.is(&words, start, said))
            .filter(|one| one.end > said)
            .map_or(said, |one| one.end.min(limit).max(said))
    }

    /// The person's corrected words for the line `text` at `start`–`end` (frames), said in `media` at `seconds`.
    /// Frames alone never prove it's the same speech: without the sound or the words, the correction stays unused.
    pub fn corrected(
        &self,
        text: &str,
        (start, end): (i64, i64),
        media: &str,
        seconds: (f64, f64),
    ) -> Option<&str> {
        let words = words_key(text);
        let list = &self.0.corrected;
        list.iter()
            .find(|one| one.said.same(media, seconds.0, seconds.1))
            .or_else(|| list.iter().find(|one| one.span.is(&words, start, end)))
            .map(|one| one.corrected.as_str())
            .filter(|corrected| *corrected != text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(clip: &str, start: i64, end: i64, text: &str) -> Snapshot {
        Snapshot {
            clip: clip.into(),
            name: "Subtitle · Officer".into(),
            start,
            end,
            text: text.into(),
        }
    }

    #[test]
    fn a_pass_lists_at_most_thirty_changed_lines_and_counts_them_all() {
        let before: Vec<Snapshot> = (0..35)
            .map(|i| line(&format!("c{i}"), i * 10, i * 10 + 5, &format!("line {i}")))
            .collect();
        let diff = changed_lines(&before, &[], true).unwrap();
        assert_eq!(diff["count"], 35);
        assert_eq!(diff["lines"].as_array().unwrap().len(), 30);
        assert_eq!(
            diff["lines"][0],
            json!({"clip": "c0", "start": 0, "before": "line 0", "after": null})
        );
        // Another text on screen saying the same thing isn't the deleted subtitle's replacement.
        let caption = Snapshot {
            name: "Charge".into(),
            ..line("caption", 0, 20, "line 0")
        };
        let diff = changed_lines(&before[..1], &[caption], true).unwrap();
        assert_eq!(diff["lines"][0]["after"], Value::Null);
        // A line only made again a little later isn't changed.
        assert!(changed_lines(&before[..1], &[line("new", 2, 9, "line 0")], true).is_none());
    }

    fn clip(start: i64, duration: i64, text: &str) -> Clip {
        serde_json::from_value(json!({"id": "s", "track": "v2", "start": start, "duration": duration, "type": "text", "name": "Subtitle · Officer", "text": text})).unwrap()
    }

    fn edit(before: Option<Clip>, after: Option<Clip>) -> HandEdit {
        HandEdit {
            before,
            after,
            undone: false,
        }
    }

    #[test]
    fn fixes_are_known_again_by_words_and_moment_and_go_when_taken_back() {
        let nothing = |_: i64, _: i64| Said::default();
        let mut kept = Kept::default();
        // Deleted: a starred word is the same word, another moment isn't the same line.
        kept.take(
            &edit(Some(clip(30, 60, "Stop fucking moving.")), None),
            &nothing,
        );
        let fixes = HandFixes(kept.clone());
        assert!(fixes.deleted("Stop f****** moving.", 35, 90));
        assert!(!fixes.deleted("Stop f****** moving.", 300, 360));
        assert!(!fixes.deleted("Get down now.", 30, 90));
        kept.take(
            &edit(None, Some(clip(30, 60, "Stop f****** moving."))),
            &nothing,
        );
        assert!(kept.deleted.is_empty());
        // Held longer, up to what's next; a line only moved along isn't held longer.
        kept.take(
            &edit(Some(clip(30, 60, "Okay.")), Some(clip(90, 60, "Okay."))),
            &nothing,
        );
        assert!(kept.lengthened.is_empty());
        kept.take(
            &edit(Some(clip(30, 60, "Okay.")), Some(clip(30, 90, "Okay."))),
            &nothing,
        );
        let fixes = HandFixes(kept.clone());
        assert_eq!(fixes.held_to("Okay.", 30, 90, 500), 120);
        assert_eq!(fixes.held_to("Okay.", 30, 90, 100), 100);
        assert_eq!(fixes.held_to("No one.", 30, 90, 500), 90);
        kept.take(
            &edit(Some(clip(30, 90, "Okay.")), Some(clip(30, 60, "Okay."))),
            &nothing,
        );
        assert!(kept.lengthened.is_empty());
    }

    #[test]
    fn a_correction_follows_its_sound_and_the_last_wording_wins() {
        let heard = |_: i64, _: i64| Said {
            media: Some("m".into()),
            source_start: Some(1.0),
            source_end: Some(3.0),
        };
        let mut kept = Kept::default();
        // The same shape of word is still a correction (a name misheard).
        kept.take(
            &edit(
                Some(clip(30, 60, "Mr Hayes.")),
                Some(clip(30, 60, "Mr Hales.")),
            ),
            &heard,
        );
        kept.take(
            &edit(
                Some(clip(30, 60, "Mr Hales.")),
                Some(clip(30, 60, "Mr Haley.")),
            ),
            &heard,
        );
        assert_eq!(kept.corrected.len(), 1);
        let fixes = HandFixes(kept.clone());
        // Re-cut elsewhere, the same sound; other speech at the old frames is left as said.
        assert_eq!(
            fixes.corrected("Mr Hayes.", (900, 960), "m", (1.1, 3.0)),
            Some("Mr Haley.")
        );
        assert_eq!(
            fixes.corrected("Hello there.", (30, 90), "n", (1.1, 3.0)),
            None
        );
        let undone = HandEdit {
            undone: true,
            ..edit(
                Some(clip(30, 60, "Mr Haley.")),
                Some(clip(30, 60, "Mr Hayes.")),
            )
        };
        kept.take(&undone, &heard);
        assert!(kept.corrected.is_empty());
    }
}
