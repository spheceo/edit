//! Inserting time for script blocks and for repairing a clipped word uses the
//! same rules for linked timing, captions, keyframes and timeline annotations.
//! A plain insertion treats short audio clips as marks. A word repair checks
//! the original recording so cleaned dialogue still behaves like footage.

use edit_core::{Clip, ClipContent, Keyframe, MediaKind, Project};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Puts `count` more frames into the timeline at `at` on every track (a plain insertion, the reverse of remove_time):
/// what starts at or after it moves right, what plays across it plays on longer (its keyframes and words past `at`
/// moving with the rest); a short mark across it, or a shot whose source runs out, stays as it was.
pub fn insert_time(project: &mut Project, at: i64, count: i64) {
    insert(project, at, count, None);
}

struct Edges<'a> {
    lengthen: &'a HashSet<String>,
    early: &'a HashSet<String>,
}

/// What `insert_time` did.
#[derive(Clone, Copy, Debug, Default)]
pub struct Inserted {
    pub moved: usize,
    pub lengthened: usize,
}

/// Puts `frames` more frames into the timeline at `at` on every track (project.ts `insertTime`): what starts at or
/// after it moves right, what plays across it plays on longer. The clips in `lengthen` end at `at` and play on (the
/// cut moves to `at + frames`, with the subtitles, captions and cut marks ending on it); the clips in `early` start
/// at `at` and start that much sooner in their source (the cut stays). A bed or shot whose source runs out ends
/// where it did.
pub fn extend_edges(
    project: &mut Project,
    at: i64,
    frames: i64,
    lengthen: &HashSet<String>,
    early: &HashSet<String>,
) -> Inserted {
    insert(project, at, frames, Some(Edges { lengthen, early }))
}

fn insert(project: &mut Project, at: i64, frames: i64, edges: Option<Edges<'_>>) -> Inserted {
    let mut done = Inserted::default();
    if frames <= 0 {
        return done;
    }
    let plain = edges.is_none();
    let fps = if plain {
        project.fps().max(1.0)
    } else {
        project.fps()
    };
    let cut_moves = edges.as_ref().is_some_and(|ends| !ends.lengthen.is_empty());
    let cut_stays = edges.as_ref().is_some_and(|ends| !ends.early.is_empty());
    let subtitles: HashSet<_> = project
        .tracks
        .iter()
        .filter(|track| track.subtitles)
        .map(|track| track.id.as_str())
        .collect();
    let short = (2.0 * fps).round() as i64;
    let shift = |keys: &mut BTreeMap<String, Vec<Keyframe>>, from: f32| {
        for key in keys.values_mut().flatten() {
            if key.frame >= from {
                key.frame += frames as f32;
            }
        }
    };
    let shift_words = |clip: &mut Clip, from: f32| {
        if let ClipContent::Text { word_times, .. } = &mut clip.content {
            for time in word_times.iter_mut() {
                if *time >= from {
                    *time += frames as f32;
                }
            }
        }
    };
    // Read the immutable media once before changing clips. An audio copy can
    // have a different duration and kind from the picture it was cleaned from.
    let mut media_info = HashMap::with_capacity(project.media.len());
    let mut original_kind = HashMap::new();
    for media in &project.media {
        let id = media.id.as_str();
        if plain {
            media_info.entry(id).or_insert(media);
        } else {
            media_info.insert(id, media);
            original_kind
                .entry(id)
                .or_insert_with(|| crate::captions_core::sound_source(project, media).kind);
        }
    }
    let source_left = |clip: &Clip| {
        let Some((source_in, speed)) = clip.source_timing() else {
            return f64::INFINITY;
        };
        match clip.media_id().and_then(|id| media_info.get(id)) {
            Some(item) if item.kind != MediaKind::Image && item.duration > 0.0 => {
                item.duration - (source_in + (clip.duration as f64 / fps) * speed)
            }
            _ => f64::INFINITY,
        }
    };
    let mark = |clip: &Clip| -> bool {
        if subtitles.contains(clip.track.as_str()) || clip.duration > short {
            return false;
        }
        match &clip.content {
            ClipContent::Solid { .. } | ClipContent::Adjustment { .. } => true,
            ClipContent::Video { media, .. } => media_info
                .get(media.as_str())
                .is_some_and(|item| item.effect.is_some()),
            ClipContent::Audio { media, .. } => {
                if plain {
                    media_info
                        .get(media.as_str())
                        .is_some_and(|item| item.kind == MediaKind::Audio)
                } else {
                    original_kind.get(media.as_str()) == Some(&MediaKind::Audio)
                }
            }
            _ => false,
        }
    };
    let leads_in = |clip: &Clip| -> bool {
        if !mark(clip) {
            return false;
        }
        match &clip.content {
            ClipContent::Audio { media, .. } => media_info
                .get(media.as_str())
                .is_some_and(|item| item.is_sound_effect()),
            _ => true,
        }
    };
    for clip in &mut project.clips {
        let end = clip.end();
        let speed = clip.source_timing().map_or(1.0, |(_, speed)| speed);
        let is_text = clip.is_text();
        let on_subtitles = subtitles.contains(clip.track.as_str());
        if edges
            .as_ref()
            .is_some_and(|ends| ends.lengthen.contains(&clip.id))
            && end == at
        {
            clip.duration += frames;
            done.lengthened += 1;
        } else if edges
            .as_ref()
            .is_some_and(|ends| ends.early.contains(&clip.id))
            && clip.start == at
        {
            if let ClipContent::Video { source_in, .. } | ClipContent::Audio { source_in, .. } =
                &mut clip.content
            {
                *source_in = (*source_in - (frames as f64 / fps) * speed).max(0.0);
            }
            clip.duration += frames;
            shift(&mut clip.keyframes, 0.0);
            done.lengthened += 1;
        } else if (on_subtitles || is_text) && cut_moves && clip.start < at && (end - at).abs() <= 1
        {
            clip.duration += frames;
            done.lengthened += 1;
        } else if cut_moves && clip.start < at && (end - at).abs() <= 1 && leads_in(clip) {
            clip.start += frames;
            done.moved += 1;
        } else if (on_subtitles || (cut_stays && is_text))
            && !cut_moves
            && (clip.start - at).abs() <= 1
        {
            clip.start = clip.start.min(at);
            clip.duration += frames;
            shift_words(clip, 1.0);
            done.lengthened += 1;
        } else if cut_stays && !cut_moves && (clip.start - at).abs() <= 1 && mark(clip) {
            // A flash or whoosh on an in point that stays: it stays with it.
        } else if clip.start >= at {
            clip.start += frames;
            done.moved += 1;
        } else if end > at {
            let own = (at - clip.start) as f32;
            let short_text =
                is_text && !on_subtitles && clip.duration <= short && !cut_moves && !cut_stays;
            if mark(clip) || short_text {
                if cut_moves {
                    clip.start += frames;
                    done.moved += 1;
                }
            } else if source_left(clip) >= (frames as f64 / fps) * speed {
                clip.duration += frames;
                shift(&mut clip.keyframes, own);
                shift_words(clip, own);
                done.lengthened += 1;
            }
        }
    }
    for mark in [&mut project.mark_in, &mut project.mark_out]
        .into_iter()
        .flatten()
    {
        if *mark >= at {
            *mark += frames;
        }
    }
    for segment in &mut project.segments {
        if segment.start >= at {
            segment.start += frames;
        }
        if segment.end > at {
            segment.end += frames;
        }
    }
    for marker in &mut project.markers {
        if marker.frame >= at {
            marker.frame += frames;
        }
    }
    for range in &mut project.ranges {
        if range.start >= at {
            range.start += frames;
        }
        if range.end > at {
            range.end += frames;
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{from_value, json};

    #[test]
    fn cleaned_dialogue_follows_its_recording_during_word_repair() {
        let mut edit = Project::new("p".into(), "case".into(), edit_core::Settings::default());
        edit.media=from_value(json!([
            {"id":"movie","kind":"video","name":"f","path":"/p","duration":60},
            {"id":"clean","kind":"audio","name":"s","path":"/s","duration":60,"markers":[{
                "time":0,"name":crate::house_rules::MUSIC_REMOVED,"note":json!({"of":"movie","stretches":[[0,1]]}).to_string()
            }]}
        ])).expect("recording and cleaned copy");
        edit.clips = from_value(json!([
            {"type":"audio","id":"sound","media":"clean","track":"a1","start":0,"duration":24},
            {"type":"video","id":"picture","media":"movie","track":"v1","start":0,"duration":12},
            {"type":"text","id":"words","track":"v1","text":"Hello","start":0,"duration":120,
             "keyframes":{"x":[{"frame":12,"value":1}]},"word_times":[0,11,12,30]}
        ]))
        .expect("dialogue, picture and words");
        edit.mark_in = Some(11);
        edit.mark_out = Some(12);
        edit.ranges = vec![
            edit_core::Range {
                start: 2,
                end: 12,
                name: String::new(),
            },
            edit_core::Range {
                start: 12,
                end: 32,
                name: String::new(),
            },
        ];
        let mut repaired = edit.clone();
        insert_time(&mut edit, 12, 6);
        extend_edges(
            &mut repaired,
            12,
            6,
            &["picture".to_owned()].into(),
            &HashSet::new(),
        );
        assert_eq!(edit.clip("sound").map(|clip| clip.duration), Some(24));
        assert_eq!(repaired.clip("sound").map(|clip| clip.duration), Some(30));
        for project in [edit, repaired] {
            assert_eq!((project.mark_in, project.mark_out), (Some(11), Some(18)));
            assert_eq!(
                project
                    .ranges
                    .iter()
                    .map(|r| (r.start, r.end))
                    .collect::<Vec<_>>(),
                [(2, 12), (18, 38)]
            );
            let text = project.clip("words").expect("caption");
            assert_eq!(
                text.keyframes
                    .get("x")
                    .and_then(|keys| keys.first())
                    .map(|key| key.frame),
                Some(18.0)
            );
            assert!(
                matches!(&text.content, ClipContent::Text{word_times,..} if word_times==&[0.,11.,18.,36.])
            );
        }
    }
}
