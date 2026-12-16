//! `check_shots` (edit_tools.ts `checkShots`, commentary_audit.ts `shots`): does each picture show what the narration
//! over it names? Up to 120 timeline seconds at a time: the shot on top from cut to cut (a card over footage is the
//! card; a look, words or a label drawn over the picture beneath is no shot of its own), each at least four frames, the
//! first 24 drawn at their middles on one contact sheet, each listed with the voice-overs' words said over it (from
//! their transcripts) so the agent replaces any picture that doesn't show the person, event or thing the words name.

use std::collections::{HashMap, HashSet};

use edit_core::{Clip, ClipContent, Project, ScriptBlock};
use edit_engine::sheet;

use super::common::{blocking, fixed, live};
use super::look::{caption_with, draw, picture, sheet_args};
use crate::mcp::registry::{Answer, ToolCall};

/// Horror's looks and words over the picture beneath, and commentary's (house_effects.ts `HORROR_OVER`,
/// `COMMENTARY_OVER`): drawn over a shot, never a shot of their own.
const OVER: [&str; 20] = [
    "analog-look",
    "cc-lens",
    "dip",
    "horror-title",
    "horror-chapter",
    "horror-date",
    "horror-place",
    "horror-name-tag",
    "horror-quote",
    "horror-words",
    "narration-look",
    "text",
    "chapter",
    "label",
    "location",
    "counter",
    "arrow",
    "commentary-leak",
    "light-leak",
    "dip",
];

/// Clip names V1 laid over a picture rather than as one.
const OVER_NAMES: &str = r"light leak|evidence marker|post highlight|Mark blur|^Dissolve|^Janitor · (YouTube|post|bumper|profile|source card|channel|icon)|^(Cut-in \d+ · )?Horror · (screenshot|picture|marker|icon)";

/// Whether a clip shows one of V1's house graphics `names` as a library effect (house_effects.ts `shows`): brought in
/// as `v1-<name>`, or before Edit kept what from, a folder of that name or a copy of it (`v1-<name>-2`).
pub fn shows(project: &Project, clip: &Clip, names: &[&str]) -> bool {
    let ClipContent::Video { media, .. } = &clip.content else {
        return false;
    };
    let Some(media) = project.media(media) else {
        return false;
    };
    let Some(effect) = media.effect.as_deref() else {
        return false;
    };
    let from = media.effect_from.as_deref().unwrap_or(effect);
    let kept = media.effect_from.is_some();
    names.iter().any(|name| {
        from == format!("v1-{name}")
            || (!kept
                && from
                    .strip_prefix(&format!("v1-{name}-"))
                    .is_some_and(|rest| {
                        !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit())
                    }))
    })
}

/// The picture on top from cut to cut (commentary_audit.ts `shots`): each run one shot as the viewer sees it.
pub fn shots(project: &Project) -> Vec<(String, i64, i64)> {
    let hidden: HashSet<&str> = project
        .tracks
        .iter()
        .filter(|track| track.hidden)
        .map(|track| track.id.as_str())
        .collect();
    let index: HashMap<&str, usize> = project
        .tracks
        .iter()
        .enumerate()
        .map(|(at, track)| (track.id.as_str(), at))
        .collect();
    let over = regex::Regex::new(OVER_NAMES).ok();
    let pictures: Vec<&Clip> = project
        .clips
        .iter()
        .filter(|clip| !hidden.contains(clip.track.as_str()))
        .filter(|clip| match &clip.content {
            ClipContent::Video { .. } => {
                let name = clip.name.as_deref().unwrap_or_default();
                !over.as_ref().is_some_and(|over| over.is_match(name))
                    && !shows(project, clip, &OVER)
            }
            ClipContent::Solid { .. } => true,
            _ => false,
        })
        .collect();
    let mut cuts: Vec<i64> = pictures
        .iter()
        .flat_map(|clip| [clip.start, clip.end()])
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    let mut runs: Vec<(String, i64, i64)> = Vec::new();
    for pair in cuts.windows(2) {
        let [from, to] = pair else { continue };
        let top = pictures
            .iter()
            .filter(|clip| clip.start <= *from && clip.end() >= *to)
            .max_by_key(|clip| index.get(clip.track.as_str()).copied().unwrap_or(0));
        let Some(top) = top else { continue };
        match runs.last_mut() {
            Some(last) if last.0 == top.id && last.2 == *from => last.2 = *to,
            _ => runs.push((top.id.clone(), *from, *to)),
        }
    }
    runs
}

fn is_voiceover(clip: &Clip, voices: &HashSet<&str>) -> bool {
    voices.contains(clip.id.as_str())
        || clip
            .name
            .as_deref()
            .is_some_and(|name| name.starts_with("Voice-over"))
}

pub async fn check_shots(call: ToolCall) -> Answer {
    let found = live(&call.app, &call.project)?;
    let project = &found.project;
    let fps = project.fps();
    let (Some(start), Some(end)) = (call.number("start"), call.number("end")) else {
        return Err("start and end are required (timeline seconds)".into());
    };
    if end <= start {
        return Err("start and end are required (timeline seconds)".into());
    }
    if end - start > 120.0 {
        return Err("check at most 120 s at a time".into());
    }
    let (from, to) = ((start * fps).floor() as i64, (end * fps).ceil() as i64);
    let all: Vec<(String, i64, i64)> = shots(project)
        .into_iter()
        .filter(|(_, one_from, one_to)| *one_to > from && *one_from < to && one_to - one_from >= 4)
        .collect();
    if all.is_empty() {
        return Err("no pictures in that stretch".into());
    }
    let picked: Vec<(String, i64, i64)> = all.iter().take(24).cloned().collect();
    // The narration's words on the timeline, from the voice-overs' transcripts.
    let voices: HashSet<&str> = project
        .script
        .as_ref()
        .map(|script| {
            script
                .blocks
                .iter()
                .filter_map(|block| match block {
                    ScriptBlock::Narration { voiceover, .. } => voiceover.as_deref(),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    let mut said: Vec<(f64, String)> = Vec::new();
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
        if clip.start >= to || clip.end() <= from || !is_voiceover(clip, &voices) {
            continue;
        }
        let Some(media) = project.media(media) else {
            continue;
        };
        let Some(heard) = crate::hearing::transcript_of(&call.app, &media.path) else {
            continue;
        };
        let out = source_in + (clip.duration as f64 / fps) * speed;
        for word in &heard.words {
            if word.end > *source_in && word.start < out {
                said.push((
                    clip.start as f64 + ((word.start - source_in) / speed) * fps,
                    word.text.trim().to_owned(),
                ));
            }
        }
    }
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
    if images.is_empty() {
        return Err("nothing was rendered".into());
    }
    let rows: Vec<String> = picked
        .iter()
        .enumerate()
        .map(|(at, (id, one_from, one_to))| {
            let clip = project.clip(id);
            let media = clip.and_then(|clip| match &clip.content {
                ClipContent::Video { media, .. } => project.media(media),
                _ => None,
            });
            let kind = clip.map(|clip| {
                clip.name.clone().unwrap_or_else(|| {
                    serde_json::to_value(&clip.content)
                        .ok()
                        .and_then(|value| {
                            value
                                .get("type")
                                .and_then(|kind| kind.as_str())
                                .map(str::to_owned)
                        })
                        .unwrap_or_default()
                })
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
                if words.is_empty() {
                    "(no narration: its own sound or a pause)".to_owned()
                } else {
                    format!("\"{}\"", words.join(" "))
                }
            )
        })
        .collect();
    let more = match picked.last() {
        Some((_, _, last_to)) if all.len() > picked.len() => format!(
            " {} more shots after these: check from {}s.",
            all.len() - picked.len(),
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
            {"id": "c4", "track": "v2", "start": 75, "duration": 5, "type": "video", "media": "m1", "name": "Janitor · post card"}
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
}
