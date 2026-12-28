//! `check_shots` (edit_tools.ts `checkShots`, commentary_audit.ts `shots`): does each picture show what the narration
//! over it names? Up to 120 timeline seconds at a time: the shot on top from cut to cut (a card over footage is the
//! card; a look, words or a label drawn over the picture beneath is no shot of its own), each at least four frames, the
//! first 24 drawn at their middles on one contact sheet, each listed with the voice-overs' words said over it (from
//! their transcripts) so the agent replaces any picture that doesn't show the person, event or thing the words name.

use std::collections::{BTreeSet, HashSet};

use crate::checks::view::View;
use edit_core::{ClipContent, Media, Project};
use edit_engine::sheet;

use super::common::{blocking, fixed};
use super::look::{caption_with, draw, picture, sheet_args};
use crate::mcp::registry::{Answer, ToolCall};

/// Looks and words over the picture beneath (house_effects.ts `HORROR_OVER`, `COMMENTARY_OVER`, less those styles'
/// own): drawn over a shot, never a shot of their own.
const OVER: [&str; 11] = [
    "analog-look",
    "cc-lens",
    "dip",
    "narration-look",
    "text",
    "chapter",
    "label",
    "location",
    "counter",
    "arrow",
    "light-leak",
];

/// Clip names V1 laid over a picture rather than as one.
const OVER_NAMES: &str = r"light leak|evidence marker|post highlight|Mark blur|^Dissolve";

/// Whether a clip shows one of V1's house graphics `names` as a library effect (house_effects.ts `shows`): brought in
/// as `v1-<name>`, or before Edit kept what from, a folder of that name or a copy of it (`v1-<name>-2`).
pub(crate) fn shows(media: &Media, names: &[&str]) -> bool {
    let Some(effect) = media.effect.as_deref() else {
        return false;
    };
    let Some(from) = media
        .effect_from
        .as_deref()
        .unwrap_or(effect)
        .strip_prefix("v1-")
    else {
        return false;
    };
    names.contains(&from)
        || (media.effect_from.is_none()
            && from.rsplit_once('-').is_some_and(|(name, suffix)| {
                names.contains(&name)
                    && !suffix.is_empty()
                    && suffix.bytes().all(|b| b.is_ascii_digit())
            }))
}

/// The picture on top from cut to cut (commentary_audit.ts `shots`): each run one shot as the viewer sees it.
pub fn shots(project: &Project) -> Vec<(String, i64, i64)> {
    let hidden: HashSet<&str> = project
        .tracks
        .iter()
        .filter(|track| track.hidden)
        .map(|track| track.id.as_str())
        .collect();
    // End events precede starts on the same frame. Within one layer the
    // later clip in project order wins, just as it does on a tied maximum.
    let view = View::new(project);
    let mut edges = Vec::new();
    let over = crate::re!(OVER_NAMES);
    for (index, clip) in project.clips.iter().enumerate() {
        if hidden.contains(clip.track.as_str()) || clip.duration <= 0 {
            continue;
        }
        match &clip.content {
            ClipContent::Solid { .. } => {}
            ClipContent::Video { .. }
                if !crate::patterns::matches(over, clip.name.as_deref().unwrap_or_default())
                    && !view.media(clip).is_some_and(|file| shows(file, &OVER)) => {}
            _ => continue,
        }
        let key = (view.level(clip).max(0), index);
        edges.push((clip.start, true, key));
        edges.push((clip.end(), false, key));
    }
    edges.sort_unstable();
    let mut active = BTreeSet::new();
    let mut runs: Vec<(String, i64, i64)> = Vec::new();
    for pair in edges.windows(2) {
        let &[(from, enter, key), (to, ..)] = pair else {
            continue;
        };
        if enter {
            active.insert(key);
        } else {
            active.remove(&key);
        }
        if from == to {
            continue;
        }
        let Some(top) = active
            .last()
            .and_then(|&(_, index)| project.clips.get(index))
        else {
            continue;
        };
        match runs.last_mut() {
            Some(last) if last.0 == top.id && last.2 == from => last.2 = to,
            _ => runs.push((top.id.clone(), from, to)),
        }
    }
    runs
}

/// Read the narration off the request thread. Adjacent cuts of one take
/// share the same transcript, with at most one recording retained.
fn narration(
    project: &Project,
    from: i64,
    to: i64,
    mut read: impl FnMut(&str) -> Option<crate::transcribe::Transcript>,
) -> Vec<(f64, String)> {
    let voices: HashSet<_> = crate::voiceover::narration_ids(project).collect();
    let fps = project.fps();
    let mut said = Vec::new();
    let mut last = None;
    let mut heard = None;
    for clip in &project.clips {
        if clip.start >= to
            || clip.end() <= from
            || !clip.is_audio()
            || !(voices.contains(clip.id.as_str())
                || clip
                    .name
                    .as_deref()
                    .is_some_and(|name| name.starts_with("Voice-over")))
        {
            continue;
        }
        let Some(media) = clip.audio_id().and_then(|id| project.media(id)) else {
            continue;
        };
        if heard.is_none() || last != Some(media.path.as_str()) {
            heard = read(&media.path);
            last = Some(media.path.as_str());
        }
        let (Some(heard), Some((start, speed))) = (&heard, clip.source_timing()) else {
            continue;
        };
        let end = start + (clip.duration as f64 / fps) * speed;
        for word in &heard.words {
            if word.end > start && word.start < end {
                said.push((
                    clip.start as f64 + ((word.start - start) / speed) * fps,
                    word.text.trim().to_owned(),
                ));
            }
        }
    }
    said
}

pub async fn check_shots(call: ToolCall) -> Answer {
    let found = call.live().await?;
    let project = &found.project;
    let fps = project.fps();
    let (Some(start), Some(end)) = (call.number("start"), call.number("end")) else {
        return Err("start and end are required (timeline seconds)".into());
    };
    if end <= start {
        return Err("start and end are required (timeline seconds)".into());
    }
    crate::reject_if(end - start > 120.0, "check at most 120 s at a time")?;
    let (from, to) = ((start * fps).floor() as i64, (end * fps).ceil() as i64);
    let app = call.app.clone();
    let source = project.clone();
    let (all, said) = blocking(move || {
        let all: Vec<_> = shots(&source)
            .into_iter()
            .filter(|(_, a, b)| *b > from && *a < to && b - a >= 4)
            .collect();
        crate::reject_if(all.is_empty(), "no pictures in that stretch")?;
        let said = narration(&source, from, to, |path| {
            crate::hearing::transcript_of(&app, path)
        });
        Ok((all, said))
    })
    .await?;
    let (picked, rest) = all.split_at(all.len().min(24));
    let middles: Vec<i64> = picked
        .iter()
        .map(|(_, one_from, one_to)| (one_from + one_to).div_euclid(2))
        .collect();
    let count = middles.len();
    let (budget, columns) = sheet_args(&call, count);
    let settings = &project.settings;
    let plan = sheet::plan(
        count,
        (settings.width, settings.height),
        budget,
        columns,
        true,
    );
    let side = plan.cell_width.max(plan.cell_height);
    let (images, shown) = draw(&call.app, &found, middles.clone(), side).await?;
    crate::reject_if(images.is_empty(), "nothing was rendered")?;
    let rows: Vec<String> = picked
        .iter()
        .enumerate()
        .map(|(at, (id, one_from, one_to))| {
            let clip = project.clip(id);
            let media = clip.and_then(|clip| project.media(clip.video_id()?));
            let kind = clip.map(|clip| {
                clip.name
                    .as_deref()
                    .unwrap_or_else(|| super::common::clip_type(clip))
            });
            let words: Vec<&str> = said
                .iter()
                .filter(|(when, _)| *when >= *one_from as f64 && *when < *one_to as f64)
                .map(|(_, word)| word.as_str())
                .collect();
            format!(
                "{}. {}–{}s {id} {}{}: {}",
                at + 1,
                fixed(*one_from as f64 / fps, 1),
                fixed(*one_to as f64 / fps, 1),
                kind.unwrap_or_default(),
                media
                    .map(|media| format!(" [{}]", media.name))
                    .unwrap_or_default(),
                edit_formats::list_note!(words, " ", "\"{}\"")
                    .unwrap_or_else(|| "(no narration: its own sound or a pause)".to_owned())
            )
        })
        .collect();
    let more = match picked.last() {
        Some((_, _, last_to)) if !rest.is_empty() => format!(
            " {} more shots after these: check from {}s.",
            rest.len(),
            fixed(*last_to as f64 / fps, 1)
        ),
        _ => String::new(),
    };
    let caption = caption_with(
        format!(
            "{count} shots, left to right then down, each with what's said over it. For each: does the picture show the person, event or thing the words name? Replace any that don't (an empty place, the wrong person, a mark or caption that contradicts the line).{more}\n{}",
            rows.join("\n")
        ),
        shown,
    );
    let times: Vec<f64> = middles.iter().map(|frame| *frame as f64 / fps).collect();
    Ok(blocking(move || {
        let labels: Vec<String> = (1..=images.len()).map(|n| n.to_string()).collect();
        let composed = sheet::compose(&images, &labels, Some(&times), &plan);
        picture(&composed, caption)
    })
    .await?)
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn project() -> Project {
        let mut value = serde_json::to_value(Project::new(
            "p".into(),
            "t".into(),
            edit_core::Settings::default(),
        ))
        .unwrap_or_default();
        value["tracks"] =
            serde_json::json!([{"id": "v1", "kind": "video"}, {"id": "v2", "kind": "video"}]);
        value["media"] = serde_json::json!([{"id": "m1", "name": "a.mp4", "path": "/a.mp4", "kind": "video", "duration": 60, "width": 1920, "height": 1080, "fps": 30, "has_audio": false}]);
        value["clips"] = serde_json::json!([
            {"id": "c1", "track": "v1", "start": 0, "duration": 90, "type": "video", "media": "m1"},
            {"id": "c2", "track": "v2", "start": 30, "duration": 30, "type": "solid"},
            {"id": "c3", "track": "v2", "start": 60, "duration": 10, "type": "video", "media": "m1", "name": "Bodycam"},
            {"id": "c4", "track": "v2", "start": 75, "duration": 5, "type": "video", "media": "m1", "name": "Mark blur"}
        ]);
        serde_json::from_value(value).unwrap_or_else(|_| {
            Project::new("p".into(), "t".into(), edit_core::Settings::default())
        })
    }

    #[test]
    fn the_shot_on_top_is_the_one_seen() {
        let project = project();
        assert_eq!(project.clips.len(), 4);
        assert_eq!(
            shots(&project),
            vec![
                ("c1".to_owned(), 0, 30),
                ("c2".to_owned(), 30, 60),
                ("c3".to_owned(), 60, 70),
                ("c1".to_owned(), 70, 90),
            ]
        );
    }

    #[test]
    fn clips_tied_on_one_layer_resume_in_order_and_hidden_tracks_never_win() {
        let mut p = project();
        let mut extra = p.clips[1].clone();
        extra.id = "last".into();
        extra.duration = 10;
        p.clips.push(extra);
        let visible = shots(&p);
        assert_eq!(visible[1], ("last".into(), 30, 40));
        assert_eq!(visible[2], ("c2".into(), 40, 60));
        p.tracks[1].hidden = true;
        assert_eq!(shots(&p), [("c1".into(), 0, 90)]);
    }

    #[test]
    fn only_legacy_effect_keys_accept_a_copy_number() {
        let mut m = project().media.remove(0);
        m.effect = Some("v1-cc-lens-2".into());
        assert!(shows(&m, &OVER));
        m.effect_from = m.effect.clone();
        assert!(!shows(&m, &OVER));
        m.effect_from = Some("v1-cc-lens".into());
        assert!(shows(&m, &OVER));
        m.effect_from = None;
        for bad in ["v1-cc-lens-", "v1-cc-lens-2x", "cc-lens", "v1-label-٣"] {
            m.effect = Some(bad.to_owned());
            assert!(!shows(&m, &OVER));
        }
    }

    #[test]
    fn narration_reuses_a_take_and_retains_each_cuts_own_clock() {
        use crate::transcribe::{Transcript, Word};
        let mut p = project();
        p.settings.fps = 30;
        p.settings.ntsc = false;
        p.clips=serde_json::from_value(serde_json::json!([
            {"type":"audio","media":"m1","id":"c5","name":"Voice-over","track":"a1","start":0,"duration":30},
            {"type":"audio","media":"m1","id":"c6","name":"Voice-over 2","track":"a1","start":30,"duration":15,"source_in":1,"speed":2},
            {"type":"audio","media":"m1","id":"c7","name":"Footage","track":"a2","start":30,"duration":30}
        ])).unwrap();
        let mut reads = 0;
        let mut read = |path: &str| {
            assert_eq!(path, "/a.mp4");
            reads += 1;
            Some(Transcript {
                words: vec![
                    Word::new(" first ", 0.5, 1.),
                    Word::new("second", 1.5, 2.),
                    Word::new("later", 2., 2.2),
                ],
                ..Default::default()
            })
        };
        assert_eq!(
            narration(&p, 0, 60, &mut read),
            [(15., "first".into()), (37.5, "second".into())]
        );
        assert_eq!(reads, 1);
        let mut tries = 0;
        let words = narration(&p, 0, 60, |_| {
            tries += 1;
            (tries > 1).then(|| Transcript {
                words: vec![Word::new("recovered", 1.5, 2.)],
                ..Default::default()
            })
        });
        assert_eq!(words, [(37.5, "recovered".into())]);
    }
}
