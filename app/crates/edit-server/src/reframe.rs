//! A Short's camera (reframe.ts): 16:9 footage in a 9:16 frame, filled (cropped to the frame's height) and moved so
//! whoever matters stays in the middle. The subject is the face the detector finds (two samples a second of source,
//! kept per file): the biggest one at first, then the same person while they're there. The camera holds still while
//! they stay in the middle of the frame and moves only when they'd leave it, eased, like an operator, never jittering
//! after every step. Where no face is seen (a redaction blur, a car, someone with their back turned) the agent says
//! where to look instead (`centres`, from looking at the frames).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use edit_core::{Clip, ClipContent, Ease, Keyframe, MediaKind, Project};
use serde_json::Value;

use crate::mcp::registry::{text, Answer, ToolCall};
use crate::speaker_captions::{faces_in, smooth, Face, Found, RATE};
use crate::App;

/// How far the subject may drift from the middle before the camera follows: a share of the frame's width each side.
const DEAD: f64 = 0.15;
/// The camera's pace (frame widths a second) and how long a move takes at least and at most (seconds).
const PACE: f64 = 0.9;
const SHORTEST_MOVE: f64 = 0.35;
const LONGEST_MOVE: f64 = 1.0;
/// A face this much smaller than the biggest one there is someone in the background.
const BACKGROUND: f32 = 0.6;

/// How much bigger than fitting a picture of `media` size is drawn to fill `frame`.
pub fn fill_scale(media: (u32, u32), frame: (u32, u32)) -> f64 {
    let (mw, mh) = (f64::from(media.0.max(1)), f64::from(media.1.max(1)));
    let (fw, fh) = (f64::from(frame.0), f64::from(frame.1));
    let fit = (fw / mw).min(fh / mh);
    let cover = (fw / mw).max(fh / mh);
    cover / fit
}

fn centre_of(face: &Face) -> f32 {
    (face[0] + face[2]) / 2.0
}

fn height_of(face: &Face) -> f32 {
    face[3] - face[1]
}

/// The subject's centre (share of the picture's width) at each of `indexes`, None where no face is seen.
pub fn subject_path(found: &Found, indexes: &[i64]) -> Vec<Option<f32>> {
    let mut last: Option<f32> = None;
    indexes
        .iter()
        .map(|index| {
            let faces = found.get(index).map_or(&[][..], Vec::as_slice);
            let biggest = faces.iter().map(height_of).fold(f32::MIN, f32::max);
            let near = faces
                .iter()
                .filter(|face| height_of(face) >= biggest * BACKGROUND);
            let chosen = match last {
                // The first of equals, as reframe.ts's `reduce` keeps it.
                None => near.reduce(|a, b| if height_of(b) > height_of(a) { b } else { a }),
                Some(was) => near.reduce(|a, b| {
                    if (centre_of(b) - was).abs() < (centre_of(a) - was).abs() {
                        b
                    } else {
                        a
                    }
                }),
            }?;
            last = Some(centre_of(chosen));
            last
        })
        .collect()
}

/// The camera for one clip.
pub struct Camera {
    pub x: f64,
    pub keys: Option<Vec<Keyframe>>,
    pub moves: usize,
}

fn key(frame: i64, value: f64, ease: Ease) -> Keyframe {
    Keyframe {
        frame: frame as f32,
        value: value as f32,
        ease,
        handle_in: None,
        handle_out: None,
    }
}

/// The camera's x keyframes (frames from the clip's start) keeping the subject in the middle: `path` is the subject's
/// centre at `at` (clip frames); `picture` the filled picture's width and `frame` the frame's.
pub fn camera_keys(path: &[Option<f32>], at: &[f64], picture: f64, frame: f64, fps: f64) -> Camera {
    let limit = ((picture - frame) / 2.0).max(0.0);
    let Some(mut carry) = path.iter().flatten().next().copied() else {
        return Camera {
            x: 0.0,
            keys: None,
            moves: 0,
        };
    };
    let filled: Vec<(f64, f64)> = path
        .iter()
        .zip(at)
        .map(|(share, frame_at)| {
            carry = share.unwrap_or(carry);
            (
                *frame_at,
                ((0.5 - f64::from(carry)) * picture).clamp(-limit, limit),
            )
        })
        .collect();
    let wanted: Vec<f64> = smooth(&filled)
        .into_iter()
        .map(|(_, x)| x.round())
        .collect();
    let Some(&first) = wanted.first() else {
        return Camera {
            x: 0.0,
            keys: None,
            moves: 0,
        };
    };
    let mut held = first;
    let mut keys = vec![key(0, held, Ease::Hold)];
    let mut busy_until = f64::NEG_INFINITY;
    let mut moves = 0;
    let last_index = wanted.len().saturating_sub(1);
    let off = |value: f64, held: f64| (value - held).abs() > DEAD * frame;
    for index in 1..wanted.len() {
        let (Some(&now), Some(&here)) = (at.get(index), wanted.get(index)) else {
            continue;
        };
        if now <= busy_until {
            continue;
        }
        let next = wanted
            .get((index + 1).min(last_index))
            .copied()
            .unwrap_or(here);
        if !off(here, held) || !off(next, held) {
            continue;
        }
        let target = wanted
            .get((index + 2).min(last_index))
            .copied()
            .unwrap_or(here);
        let seconds = ((target - held).abs() / (PACE * frame)).clamp(SHORTEST_MOVE, LONGEST_MOVE);
        let previous = keys.last().map_or(0, |one| one.frame as i64);
        let start = (previous + 1).max((now - fps / 4.0).round() as i64);
        let end = start + (seconds * fps).round() as i64;
        keys.push(key(start, held, Ease::InOut));
        keys.push(key(end, target, Ease::Hold));
        held = target;
        busy_until = end as f64;
        moves += 1;
    }
    if moves == 0 {
        Camera {
            x: held,
            keys: None,
            moves: 0,
        }
    } else {
        Camera {
            x: first,
            keys: Some(keys),
            moves,
        }
    }
}

/// Where the agent says to look: timeline seconds and a share of the source picture's width.
#[derive(Clone, Copy, Debug)]
pub struct Centre {
    pub time: f64,
    pub x: f64,
}

/// What one clip got.
pub struct Framed {
    pub clip: String,
    pub scale: f64,
    pub moves: usize,
    pub by: String,
}

fn video(clip: &Clip) -> Option<(&str, f64, f64)> {
    match &clip.content {
        ClipContent::Video {
            media,
            source_in,
            speed,
            ..
        } => Some((media, *source_in, *speed)),
        _ => None,
    }
}

/// The landscape footage clips a Short shows.
fn footage_of<'a>(project: &'a Project, ids: Option<&[String]>) -> Vec<&'a Clip> {
    let frame = &project.settings;
    let ratio = f64::from(frame.width) / f64::from(frame.height.max(1));
    project
        .clips
        .iter()
        .filter(|clip| {
            let Some((media, ..)) = video(clip) else {
                return false;
            };
            match ids {
                Some(ids) if !ids.contains(&clip.id) => return false,
                None if project.track(&clip.track).is_some_and(|track| track.hidden) => {
                    return false
                }
                _ => {}
            }
            project.media(media).is_some_and(|media| {
                media.kind == MediaKind::Video
                    && f64::from(media.width) / f64::from(media.height.max(1)) > ratio + 0.01
            })
        })
        .collect()
}

/// Sample indexes (source seconds × RATE) under a clip.
fn indexes_of(clip: &Clip, fps: f64) -> Vec<i64> {
    let (_, source_in, speed) = video(clip).unwrap_or(("", 0.0, 1.0));
    let from = (source_in * RATE).floor() as i64;
    let to = ((source_in + (clip.duration as f64 / fps) * speed) * RATE).ceil() as i64;
    (from..=to).collect()
}

fn in_clip(clip: &Clip, centre: &Centre, fps: f64) -> bool {
    let frame = centre.time * fps;
    frame >= clip.start as f64 && frame < clip.end() as f64
}

/// Fills a 9:16 project's footage and keyframes its x to follow the subject.
pub async fn reframe(
    app: &Arc<App>,
    id: &str,
    ids: Option<Vec<String>>,
    centres: &[Centre],
) -> Result<Vec<Framed>, String> {
    let project = app.store.get(id).ok_or("no such project")?.project;
    let (width, height) = (project.settings.width, project.settings.height);
    if height <= width {
        return Err("reframe is for a 9:16 project (a Short): this one is landscape".to_owned());
    }
    let fps = project.fps();
    let clips = footage_of(&project, ids.as_deref());
    if clips.is_empty() {
        return Err(if ids.is_none() {
            "no landscape footage to reframe".to_owned()
        } else {
            "none of those clips is landscape footage".to_owned()
        });
    }
    let mut wanted: BTreeMap<String, ((u32, u32), BTreeSet<i64>)> = BTreeMap::new();
    for clip in &clips {
        if centres.iter().any(|centre| in_clip(clip, centre, fps)) {
            continue;
        }
        // Where a sparse cleaned copy isn't clean, its original holds the picture (edit-core cleaned.rs).
        let Some(media) = project.clip_picture(clip) else {
            continue;
        };
        wanted
            .entry(media.path.clone())
            .or_insert_with(|| ((media.width, media.height), BTreeSet::new()))
            .1
            .extend(indexes_of(clip, fps));
    }
    let found = faces_in(wanted).await;
    let empty = Found::new();
    let mut plans: Vec<(String, f64, Camera, String)> = Vec::new();
    for clip in &clips {
        let Some((_, source_in, speed)) = video(clip) else {
            continue;
        };
        let Some(media) = project.clip_picture(clip) else {
            continue;
        };
        let scale = fill_scale((media.width, media.height), (width, height));
        let fit = (f64::from(width) / f64::from(media.width.max(1)))
            .min(f64::from(height) / f64::from(media.height.max(1)));
        let picture = f64::from(media.width) * fit * scale;
        let mut own: Vec<Centre> = centres
            .iter()
            .copied()
            .filter(|centre| in_clip(clip, centre, fps))
            .collect();
        own.sort_by(|a, b| a.time.total_cmp(&b.time));
        let indexes = indexes_of(clip, fps);
        let at: Vec<f64> = indexes
            .iter()
            .map(|index| ((*index as f64 / RATE - source_in) / speed) * fps)
            .collect();
        let (path, by) = if let Some(first) = own.first() {
            let path = at
                .iter()
                .map(|frame| {
                    let mut chosen = first.x;
                    for centre in &own {
                        if centre.time * fps - clip.start as f64 <= *frame {
                            chosen = centre.x;
                        }
                    }
                    Some(chosen as f32)
                })
                .collect();
            let count = own.len();
            (
                path,
                format!("your {count} centre{}", if count == 1 { "" } else { "s" }),
            )
        } else {
            let path = subject_path(found.get(&media.path).unwrap_or(&empty), &indexes);
            let share = path.iter().flatten().count() as f64 / path.len().max(1) as f64;
            let by = if share == 0.0 {
                "no face seen: centred (give centres where the subject is)".to_owned()
            } else {
                format!("faces in {}% of it", (share * 100.0).round())
            };
            (path, by)
        };
        let mut camera = camera_keys(&path, &at, picture, f64::from(width), fps);
        if let Some(keys) = camera.keys.as_mut() {
            keys.retain(|key| (key.frame as i64) < clip.duration);
        }
        plans.push((clip.id.clone(), scale, camera, by));
    }
    app.store.update(id, crate::mcp::ORIGIN, |edited| {
        for (clip_id, scale, camera, _) in &plans {
            let Some(clip) = edited.clips.iter_mut().find(|clip| clip.id == *clip_id) else {
                continue;
            };
            let ClipContent::Video { transform, .. } = &mut clip.content else {
                continue;
            };
            transform.x = camera.x as f32;
            transform.y = 0.0;
            transform.scale = *scale as f32;
            clip.keyframes.remove("x");
            clip.keyframes.remove("y");
            clip.keyframes.remove("scale");
            if let Some(keys) = camera.keys.as_ref().filter(|keys| keys.len() > 1) {
                clip.keyframes.insert("x".to_owned(), keys.clone());
            }
        }
        Ok(())
    })?;
    Ok(plans
        .into_iter()
        .map(|(clip, scale, camera, by)| Framed {
            clip,
            scale: (scale * 1000.0).round() / 1000.0,
            moves: camera.moves,
            by,
        })
        .collect())
}

/// The agent's `reframe`.
pub async fn reframe_tool(call: ToolCall) -> Answer {
    let ids = call
        .args
        .get("clip_ids")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        });
    let mut centres = Vec::new();
    for one in call
        .args
        .get("centres")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let time = one.get("time").and_then(Value::as_f64);
        let x = one.get("x").and_then(Value::as_f64);
        match (time, x) {
            (Some(time), Some(x)) if (0.0..=1.0).contains(&x) => centres.push(Centre { time, x }),
            _ => {
                return Err(
                    "each of centres is {time: timeline seconds, x: 0–1 across the source picture}"
                        .into(),
                )
            }
        }
    }
    let framed = reframe(&call.app, &call.project, ids, &centres).await?;
    let lines: Vec<String> = framed
        .iter()
        .map(|one| {
            format!(
                "{}: filled ×{}, {} move{}, {}",
                one.clip,
                crate::transcribe::js_json_number(one.scale),
                one.moves,
                if one.moves == 1 { "" } else { "s" },
                one.by
            )
        })
        .collect();
    Ok(text(lines.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_camera_holds_then_follows_the_subject() {
        assert!(
            (fill_scale((1920, 1080), (1080, 1920)) - (1920.0 / 1080.0) * (1920.0 / 1080.0)).abs()
                < 1e-9
        );
        let mut found = Found::new();
        for index in 0..12 {
            let x = if index < 6 { 0.5 } else { 0.8 };
            found.insert(
                index,
                vec![[x - 0.05, 0.2, x + 0.05, 0.4], [0.1, 0.3, 0.12, 0.33]],
            );
        }
        let indexes: Vec<i64> = (0..12).collect();
        let path = subject_path(&found, &indexes);
        assert_eq!(path.first().copied().flatten(), Some(0.5));
        let at: Vec<f64> = indexes.iter().map(|index| *index as f64 * 15.0).collect();
        let camera = camera_keys(&path, &at, 3413.0, 1080.0, 30.0);
        assert_eq!(camera.moves, 1);
        let keys = camera.keys.unwrap_or_default();
        assert_eq!(keys.len(), 3);
        assert!(keys.last().is_some_and(|last| last.value < -500.0));
        let still = camera_keys(
            &[Some(0.5), Some(0.52), None],
            &[0.0, 15.0, 30.0],
            3413.0,
            1080.0,
            30.0,
        );
        assert_eq!(still.moves, 0);
        assert!(still.keys.is_none());
    }
}
