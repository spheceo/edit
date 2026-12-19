//! Faces in the footage, for anything that has to stay off them or sit by them (faces.ts): the detector is
//! `edit_engine::faces` (two frames a second, kept per file in its cache folder, so footage looked at once is read
//! back for free); this is where a face is on the project's frame, one face followed through the samples, and the
//! clear place for a subtitle.
//!
//! What another module asks for:
//! - `cached` / `faces_in`: the faces found so far in a file (a check, which never looks at anything new), or found now;
//! - `picture_at`, `in_frame`: the footage under a frame, and a face of it in project pixels from the frame's centre;
//! - `overlap`, `grown`, `subtitle_size`, `rect`: what a subtitle covers, against a face with its hair and chin;
//! - `speaker_face`: the one face on screen at a frame, or why it can't be told;
//! - `seats::seats` and `moving_seats::find`: which face is whose.
//!
//! `place_subtitles`: each of a subtitled video's labelled subtitles keeps the house place (bottom middle) unless a
//! face seen while it's up would be under it; it then goes to the first of bottom left, bottom right, top middle, top
//! left, top right that's clear (the least covered when none is), staying where the line just before it moved to while
//! the face is still close, so a conversation's lines don't jump about. One moved by hand stays put.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use edit_core::{Clip, ClipContent, MediaKind, Project, TextStyle, TrackKind, Transform};
use serde_json::{json, Value};

use crate::{diag, App};

/// A box: [x0, y0, x1, y1] (shares of the picture, or project pixels from the frame's centre).
pub type Face = [f32; 4];
/// The faces found at each sample index of a file.
pub type Found = BTreeMap<i64, Vec<Face>>;

/// Samples a second of the face detector.
pub const RATE: f64 = edit_engine::faces::RATE;
/// A face at least this tall (share of the picture) is clearly visible: smaller ones are people across the room.
const CLEAR: f32 = 0.07;
/// Room for the speaker's name above a subtitle's box, at 1080p.
const LABEL: f32 = 44.0;

/// The faces found in `source` so far, nothing new looked at; None when it hasn't been.
pub fn cached(source: &str) -> Option<Found> {
    edit_engine::faces::cached(Path::new(source))
}

pub fn overlap(a: &Face, b: &Face) -> f32 {
    let w = (a[2].min(b[2]) - a[0].max(b[0])).max(0.0);
    let h = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    w * h
}

/// A face grown to take in the hair, chin and a margin around it.
pub fn grown(face: &Face) -> Face {
    let w = face[2] - face[0];
    let h = face[3] - face[1];
    [
        face[0] - 0.25 * w,
        face[1] - 0.35 * h,
        face[2] + 0.25 * w,
        face[3] + 0.2 * h,
    ]
}

fn centre(face: &Face) -> (f32, f32) {
    ((face[0] + face[2]) / 2.0, (face[1] + face[3]) / 2.0)
}

fn iou(a: &Face, b: &Face) -> f32 {
    let both = overlap(a, b);
    let area = |r: &Face| (r[2] - r[0]).max(0.0) * (r[3] - r[1]).max(0.0);
    both / (area(a) + area(b) - both).max(1e-9)
}

fn distance(a: (f32, f32), b: (f32, f32)) -> f32 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

/// The sample indexes seen between source seconds `a` and `b`.
pub fn indexes_between(a: f64, b: f64) -> Vec<i64> {
    let (low, high) = (a.min(b), a.max(b));
    ((low * RATE).floor() as i64..=(high * RATE).ceil() as i64).collect()
}

/// A face (shares of the picture) in project pixels from the frame's centre, through the clip's fit and transform.
pub fn in_frame(media: (u32, u32), transform: &Transform, frame: (f64, f64), face: &Face) -> Face {
    let (mw, mh) = (f64::from(media.0.max(1)), f64::from(media.1.max(1)));
    let fit = (frame.0 / mw).min(frame.1 / mh) * f64::from(transform.scale);
    let x = |share: f32| ((f64::from(share) - 0.5) * mw * fit + f64::from(transform.x)) as f32;
    let y = |share: f32| ((f64::from(share) - 0.5) * mh * fit + f64::from(transform.y)) as f32;
    [x(face[0]), y(face[1]), x(face[2]), y(face[3])]
}

/// The face in `faces` that `target` means: the one it overlaps most, else the nearest within a face's size.
pub fn pick(faces: &[Face], target: &Face) -> Option<Face> {
    let mut overlapping: Option<(f32, Face)> = None;
    for face in faces {
        let share = iou(face, target);
        if share > 0.0 && overlapping.is_none_or(|(best, _)| share >= best) {
            overlapping = Some((share, *face));
        }
    }
    if let Some((_, face)) = overlapping {
        return Some(face);
    }
    let aim = centre(target);
    let mut nearest: Option<(f32, Face)> = None;
    for face in faces {
        let away = distance(centre(face), aim);
        let size = (face[2] - face[0]).max(face[3] - face[1]);
        if away <= size && nearest.is_none_or(|(best, _)| away < best) {
            nearest = Some((away, *face));
        }
    }
    nearest.map(|(_, face)| face)
}

/// One face followed through `indexes` (sorted) from sample `at`, where it is `start`.
pub fn follow(found: &Found, indexes: &[i64], at: i64, start: Face) -> Vec<(i64, Face)> {
    let step = |from: &Face, index: i64| -> Option<Face> {
        let here = centre(from);
        let size = (from[3] - from[1]).max(1e-3);
        let mut best: Option<(f32, Face)> = None;
        for face in found.get(&index).into_iter().flatten() {
            let ratio = (face[3] - face[1]) / size;
            if !(0.6..=1.6).contains(&ratio) {
                continue;
            }
            let away = distance(centre(face), here);
            if away > 0.9 * size {
                continue;
            }
            if best.is_none_or(|(least, _)| away < least) {
                best = Some((away, *face));
            }
        }
        best.map(|(_, face)| face)
    };
    let walk = |order: &mut dyn Iterator<Item = i64>| {
        let mut last = start;
        let mut misses = 0;
        let mut got = Vec::new();
        for index in order {
            match step(&last, index) {
                Some(face) => {
                    last = face;
                    misses = 0;
                    got.push((index, face));
                }
                None => {
                    misses += 1;
                    if misses > 2 {
                        break;
                    }
                }
            }
        }
        got
    };
    let split = indexes.iter().take_while(|index| **index < at).count();
    let (before, after) = indexes.split_at(split);
    let mut out = walk(&mut before.iter().rev().copied());
    out.extend(walk(&mut after.iter().copied()));
    out.sort_by_key(|(index, _)| *index);
    out
}

/// Whether a followed face is clearly visible through `samples` samples: found in three in four, and big enough.
pub fn clearly_visible(track: &[(i64, Face)], samples: usize) -> bool {
    if track.is_empty() || samples == 0 {
        return false;
    }
    let mut heights: Vec<f32> = track.iter().map(|(_, face)| face[3] - face[1]).collect();
    heights.sort_by(f32::total_cmp);
    let middle = heights.get(heights.len() / 2).copied();
    track.len() * 4 >= samples * 3 && middle.is_some_and(|middle| middle >= CLEAR)
}

/// Points smoothed (twice 1-2-1), so text pinned to a face glides rather than jitters.
pub fn smooth(points: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut out = points.to_vec();
    for _ in 0..2 {
        let was = out.clone();
        out = was
            .iter()
            .enumerate()
            .map(|(index, here)| {
                let before = index
                    .checked_sub(1)
                    .and_then(|at| was.get(at))
                    .unwrap_or(here);
                let after = was.get(index + 1).unwrap_or(here);
                (
                    (before.0 + 2.0 * here.0 + after.0) / 4.0,
                    (before.1 + 2.0 * here.1 + after.1) / 4.0,
                )
            })
            .collect();
    }
    out
}

/// The faces at `wanted` (per file: its picture size and sample indexes), one file at a time; a file that can't be
/// read is logged and left out (its captions go bottom middle).
pub async fn faces_in(
    wanted: BTreeMap<String, ((u32, u32), BTreeSet<i64>)>,
) -> HashMap<String, Found> {
    let mut seen = HashMap::new();
    for (path, (size, indexes)) in wanted {
        let source = PathBuf::from(&path);
        let found = tokio::task::spawn_blocking(move || {
            edit_engine::faces::detect(&source, size, &indexes)
        })
        .await;
        match found {
            Ok(Ok(found)) => {
                seen.insert(path, found);
            }
            Ok(Err(error)) => diag::warn("captions", &format!("faces in {path}: {error}")),
            Err(error) => diag::warn("captions", &format!("faces in {path}: {error}")),
        }
    }
    seen
}

/// A still of `media` at `time` seconds into `out`, `wide` pixels across.
pub(crate) async fn still(media: &str, time: f64, wide: u32, out: &Path) -> Result<(), String> {
    let mut command = tokio::process::Command::from(edit_engine::util::ffmpeg_command());
    command.args(["-hide_banner", "-loglevel", "error", "-y"]);
    if time > 0.0 {
        command.args(["-ss", &format!("{time:.3}")]);
    }
    let status = command
        .arg("-i")
        .arg(media)
        .args(["-frames:v", "1", "-vf", &format!("scale={wide}:-2")])
        .args(["-q:v", "4"])
        .arg(out)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .status()
        .await
        .map_err(|error| format!("ffmpeg: {error}"))?;
    if status.success() && out.is_file() {
        Ok(())
    } else {
        Err("couldn't take a still".to_owned())
    }
}

/// A box the model drew, [ymin, xmin, ymax, xmax] in 0–1000, as shares [x0, y0, x1, y1]; None unless it has size.
pub(crate) fn box_shares(b: &[f64]) -> Option<Face> {
    let [ymin, xmin, ymax, xmax] = b else {
        return None;
    };
    (ymax > ymin && xmax > xmin).then(|| {
        [
            (xmin / 1000.0) as f32,
            (ymin / 1000.0) as f32,
            (xmax / 1000.0) as f32,
            (ymax / 1000.0) as f32,
        ]
    })
}

/// The footage at a timeline frame: the topmost visible video clip of footage (not a graphic) playing there.
pub fn picture_at(project: &Project, at: i64) -> Option<&Clip> {
    let order: Vec<&str> = project
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video && !track.hidden && !track.subtitles)
        .map(|track| track.id.as_str())
        .collect();
    project
        .clips
        .iter()
        .filter(|clip| clip.contains(at))
        .filter(|clip| {
            picture_media(clip)
                .and_then(|media| project.media(media))
                .is_some_and(|media| media.kind == MediaKind::Video && media.effect.is_none())
        })
        .filter_map(|clip| {
            order
                .iter()
                .position(|track| *track == clip.track)
                .map(|rank| (rank, clip))
        })
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, clip)| clip)
}

// ── Where a subtitle goes ──

/// A subtitle's centre, project pixels from the frame's centre.
pub type Spot = (f32, f32);

/// How big a subtitle is: its box (wrapped at its style's width) with its label above.
pub fn subtitle_size(text: &str, style: &TextStyle, height: u32) -> (f32, f32) {
    let k = height as f32 / 1080.0;
    let wrap = style.max_width.unwrap_or(1512.0 * k);
    let scale = style.size / (48.0 * k);
    let (w, h) = crate::subtitles::box_size(text, wrap / scale.max(0.1), k);
    (w * scale, h * scale + label_room(style, height))
}

/// The room `style`'s label takes above its box.
pub fn label_room(style: &TextStyle, height: u32) -> f32 {
    if style.label.is_some() {
        LABEL * height as f32 / 1080.0
    } else {
        0.0
    }
}

/// The places a subtitle may sit, in the order they're tried: bottom middle (the house place, its centre at `bottom`),
/// bottom left and right, then top middle, left and right, below the band at the top where bodycam stamps sit.
fn spots((w, h): (f32, f32), label: f32, frame: (f64, f64), bottom: f32) -> [Spot; 6] {
    let (fw, fh) = (frame.0 as f32, frame.1 as f32);
    let side = ((fw / 2.0 - 0.04 * fh) - w / 2.0).max(0.0);
    let top = -fh / 2.0 + 0.12 * fh + label + (h - label) / 2.0;
    [
        (0.0, bottom),
        (-side, bottom),
        (side, bottom),
        (0.0, top),
        (-side, top),
        (side, top),
    ]
}

/// What a subtitle of `size` at `spot` covers, its label (riding above the box the spot is the centre of) included.
pub fn rect((x, y): Spot, (w, h): (f32, f32), label: f32) -> Face {
    let tall = h - label;
    [
        x - w / 2.0,
        y - tall / 2.0 - label,
        x + w / 2.0,
        y + tall / 2.0,
    ]
}

/// Where a subtitle of `size` goes, with `faces` (project pixels from the frame's centre) seen while it's up and
/// `previous` where the line just before it sat (none after a pause); `bottom` is the house place's centre.
pub fn place(
    size: (f32, f32),
    frame: (f64, f64),
    label: f32,
    faces: &[Face],
    previous: Option<Spot>,
    bottom: f32,
) -> Spot {
    let spots = spots(size, label, frame, bottom);
    let [house, ..] = spots;
    let grown_faces: Vec<Face> = faces.iter().map(grown).collect();
    let covered = |spot: Spot, slack: f32| -> f32 {
        let [x0, y0, x1, y1] = rect(spot, size, label);
        let area = [x0 - slack, y0 - slack, x1 + slack, y1 + slack];
        grown_faces.iter().map(|face| overlap(&area, face)).sum()
    };
    let before = previous
        .filter(|spot| *spot != house && spots.contains(spot) && covered(*spot, 0.0) <= 0.0);
    if covered(house, 0.0) <= 0.0 {
        // Clear; but a line that follows one moved off a face stays with it while the face is still close by.
        return before
            .filter(|_| covered(house, 0.06 * frame.1 as f32) > 0.0)
            .unwrap_or(house);
    }
    before
        .or_else(|| spots.into_iter().find(|spot| covered(*spot, 0.0) <= 0.0))
        .or_else(|| {
            spots
                .into_iter()
                .min_by(|a, b| covered(*a, 0.0).total_cmp(&covered(*b, 0.0)))
        })
        .unwrap_or(house)
}

/// Where a caption of `size` goes with no line before it and no label (`place`).
pub fn place_from(size: (f32, f32), frame: (f64, f64), faces: &[Face], bottom: f32) -> (f32, f32) {
    place(size, frame, 0.0, faces, None, bottom)
}

/// Whether a subtitle sits where Edit put it (one of its places), not moved by hand.
pub fn placed_by_edit(
    text: &str,
    style: &TextStyle,
    transform: &Transform,
    (width, height): (u32, u32),
) -> bool {
    let frame = (f64::from(width), f64::from(height));
    let bottom = crate::captions_core::subtitle_row((width as f32, height as f32));
    let size = subtitle_size(text, style, height);
    transform.scale == 1.0
        && transform.rotation == 0.0
        && spots(size, label_room(style, height), frame, bottom)
            .iter()
            .any(|(x, y)| (x - transform.x).abs() < 1.0 && (y - transform.y).abs() < 1.0)
}

/// The one person on screen at `frame`: a point on their head (project pixels from the frame's centre), from the
/// faces already found in the footage there; else why not (none found, or several of a size, listed to choose from).
pub fn speaker_face(project: &Project, frame: i64) -> Result<(i64, i64), String> {
    let nothing = || "no footage under it to find their face in".to_owned();
    let clip = picture_at(project, frame).ok_or_else(nothing)?;
    let under = Under::of(project, clip, frame, frame + 1).ok_or_else(nothing)?;
    let found = cached(&under.path).unwrap_or_default();
    let index = (under.source(frame) * RATE).round() as i64;
    let faces = [0, 1, -1, 2, -2]
        .into_iter()
        .find_map(|near| found.get(&(index + near)).filter(|faces| !faces.is_empty()));
    let (w, h) = (
        project.settings.width as f32 / 2.0,
        project.settings.height as f32 / 2.0,
    );
    let area = |face: &Face| (face[2] - face[0]).max(0.0) * (face[3] - face[1]).max(0.0);
    let mut placed: Vec<Face> = faces
        .into_iter()
        .flatten()
        .map(|face| under.on_frame(project, face))
        .filter(|face| face[2] > -w && face[0] < w && face[3] > -h && face[1] < h)
        .collect();
    placed.sort_by(|a, b| area(b).total_cmp(&area(a)));
    let head = |face: &Face| {
        (
            f64::from((face[0] + face[2]) / 2.0).round() as i64,
            f64::from(face[1] + (face[3] - face[1]) * 0.35).round() as i64,
        )
    };
    match placed.as_slice() {
        [] => Err("no face found in the footage there".into()),
        [first, second, ..] if area(second) > 0.5 * area(first) => {
            let listed: Vec<String> = placed
                .iter()
                .take(3)
                .map(head)
                .map(|(x, y)| format!("[{x}, {y}]"))
                .collect();
            Err(format!(
                "faces there at {}: give the speaker's",
                listed.join(" and ")
            ))
        }
        [first, ..] => Ok(head(first)),
    }
}

/// The media a picture clip shows.
fn picture_media(clip: &Clip) -> Option<&str> {
    match &clip.content {
        ClipContent::Video { media, .. } => Some(media),
        _ => None,
    }
}

/// The footage under a line: its file, picture size, framing, and how its frames map to the source.
struct Under {
    path: String,
    size: (u32, u32),
    transform: Transform,
    /// The timeline frame it starts on, its source second there, and source seconds a frame.
    start: i64,
    source_in: f64,
    a_frame: f64,
    /// The sample indexes seen while the line is up.
    indexes: Vec<i64>,
}

impl Under {
    fn of(project: &Project, clip: &Clip, from: i64, to: i64) -> Option<Self> {
        let ClipContent::Video {
            media,
            source_in,
            speed,
            transform,
            ..
        } = &clip.content
        else {
            return None;
        };
        let media = project.media(media)?;
        let mut under = Self {
            path: media.path.clone(),
            size: (media.width, media.height),
            transform: crate::speaker_captions::footage_framing(clip, transform, (from + to) / 2),
            start: clip.start,
            source_in: *source_in,
            a_frame: speed / project.fps(),
            indexes: Vec::new(),
        };
        let first = from.max(clip.start);
        let last = to.min(clip.end()).max(first + 1);
        under.indexes = indexes_between(under.source(first), under.source(last));
        Some(under)
    }

    /// The source second shown at timeline `frame`.
    fn source(&self, frame: i64) -> f64 {
        self.source_in + (frame - self.start) as f64 * self.a_frame
    }

    fn on_frame(&self, project: &Project, face: &Face) -> Face {
        let frame = (
            f64::from(project.settings.width),
            f64::from(project.settings.height),
        );
        in_frame(self.size, &self.transform, frame, face)
    }
}

/// One subtitle to place.
struct Line {
    id: String,
    start: i64,
    end: i64,
    size: (f32, f32),
    label: f32,
    at: Transform,
    under: Option<Under>,
}

fn is_subtitle(clip: &Clip, from: i64, to: i64) -> bool {
    clip.start < to
        && clip.end() > from
        && clip
            .name
            .as_deref()
            .is_some_and(|name| name.starts_with("Subtitle"))
        && matches!(&clip.content, ClipContent::Text { style, .. } if style.label.is_some())
}

/// Moves the labelled subtitles between frames `from` and `to` off the faces under them (see the header).
pub async fn place_subtitles(app: &App, id: &str, from: i64, to: i64) -> Result<Value, String> {
    let project = app.store.get(id).ok_or("no such project")?.project;
    let (width, height) = (project.settings.width, project.settings.height);
    let frame = (f64::from(width), f64::from(height));
    let house = crate::captions_core::subtitle_row((width as f32, height as f32));
    let mut lines: Vec<Line> = Vec::new();
    let mut by_hand = 0;
    for clip in project
        .clips
        .iter()
        .filter(|clip| is_subtitle(clip, from, to))
    {
        let ClipContent::Text {
            text,
            style,
            transform,
            ..
        } = &clip.content
        else {
            continue;
        };
        if !clip.keyframes.is_empty() || !placed_by_edit(text, style, transform, (width, height)) {
            by_hand += 1;
            continue;
        }
        lines.push(Line {
            id: clip.id.clone(),
            start: clip.start,
            end: clip.end(),
            size: subtitle_size(text, style, height),
            label: label_room(style, height),
            at: *transform,
            under: picture_at(&project, clip.start + clip.duration / 2)
                .and_then(|picture| Under::of(&project, picture, clip.start, clip.end())),
        });
    }
    lines.sort_by_key(|line| line.start);
    let mut wanted: BTreeMap<String, ((u32, u32), BTreeSet<i64>)> = BTreeMap::new();
    for under in lines.iter().filter_map(|line| line.under.as_ref()) {
        wanted
            .entry(under.path.clone())
            .or_insert((under.size, BTreeSet::new()))
            .1
            .extend(&under.indexes);
    }
    let files: Vec<String> = wanted.keys().cloned().collect();
    let seen = faces_in(wanted).await;
    let unread: Vec<String> = files
        .into_iter()
        .filter(|path| !seen.contains_key(path))
        .collect();
    // Where each goes, in order, each after the one before (when that ended within a second of it).
    let mut moves: Vec<(String, Transform, Spot)> = Vec::new();
    let mut previous: Option<(i64, Spot)> = None;
    let mut with_faces = 0;
    for line in &lines {
        let faces: Vec<Face> = line
            .under
            .iter()
            .filter_map(|under| Some((under, seen.get(&under.path)?)))
            .flat_map(|(under, found)| {
                under
                    .indexes
                    .iter()
                    .filter_map(|index| found.get(index))
                    .flatten()
                    .map(|face| under.on_frame(&project, face))
            })
            .collect();
        with_faces += usize::from(!faces.is_empty());
        let before = previous
            .filter(|(ended, _)| line.start - ended <= project.fps().round() as i64)
            .map(|(_, spot)| spot);
        let spot = place(line.size, frame, line.label, &faces, before, house);
        previous = Some((line.end, spot));
        if (spot.0 - line.at.x).abs() >= 1.0 || (spot.1 - line.at.y).abs() >= 1.0 {
            moves.push((line.id.clone(), line.at, spot));
        }
    }
    let (live, moved) = app.store.update(id, "agent", |project| {
        let mut moved = 0;
        for (id, was, spot) in &moves {
            let clip = project.clips.iter_mut().find(|clip| clip.id == *id);
            if let Some(ClipContent::Text { transform, .. }) = clip.map(|clip| &mut clip.content) {
                // Moved meanwhile (by hand): theirs stands.
                if transform == was {
                    (transform.x, transform.y) = *spot;
                    moved += 1;
                }
            }
        }
        Ok(moved)
    })?;
    let off = live
        .project
        .clips
        .iter()
        .filter(|clip| is_subtitle(clip, from, to))
        .filter(|clip| {
            matches!(&clip.content, ClipContent::Text { transform, .. }
                if transform.x.abs() >= 1.0 || (transform.y - house).abs() >= 1.0)
        })
        .count();
    Ok(json!({
        "rev": live.rev,
        "subtitles": lines.len(),
        "with_a_face_under_them": with_faces,
        "moved": moved,
        "off_bottom_middle_now": off,
        "moved_by_hand_left_alone": by_hand,
        "footage_not_analysed": unread,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: (f64, f64) = (1920.0, 1080.0);
    const ROW: f32 = 432.0;

    fn style(label: bool) -> TextStyle {
        let mut style = crate::captions::subtitle_style(1920, 1080, None);
        style.max_width = Some(1512.0);
        style.label = label.then(|| edit_core::TextLabel {
            text: "Sister:".into(),
            color: edit_core::Rgba::WHITE,
            size: 26.0,
        });
        style
    }

    fn put(faces: &[Face], previous: Option<Spot>) -> Spot {
        let size = subtitle_size("her to stop.", &style(true), 1080);
        place(size, FRAME, LABEL, faces, previous, ROW)
    }

    #[test]
    fn a_low_face_moves_the_subtitle_off_it_and_no_other() {
        assert_eq!(put(&[], None), (0.0, ROW));
        // A face high in the frame is no matter.
        assert_eq!(put(&[[-100.0, -300.0, 100.0, -100.0]], None), (0.0, ROW));
        // The camera looks down at someone: still at the bottom, to the side, clear of hair and chin.
        let face = [-90.0, 300.0, 90.0, 480.0];
        let spot = put(&[face], None);
        assert!(spot.0 != 0.0 && spot.1 == ROW, "{spot:?}");
        let size = subtitle_size("her to stop.", &style(true), 1080);
        assert_eq!(overlap(&rect(spot, size, LABEL), &grown(&face)), 0.0);
        // Faces across the whole bottom: to the top, under the stamp.
        let row = [
            [-900.0, 300.0, -500.0, 520.0],
            [-200.0, 300.0, 200.0, 520.0],
            [500.0, 300.0, 900.0, 520.0],
        ];
        let spot = put(&row, None);
        assert!(spot.1 < 0.0 && rect(spot, size, LABEL)[1] >= -540.0 + 0.11 * 1080.0);
    }

    #[test]
    fn a_conversation_does_not_jump_about() {
        let first = put(&[[-90.0, 300.0, 90.0, 480.0]], None);
        // The face drifts up a little: the next line stays beside it while it's that close, then comes back.
        assert_eq!(put(&[[-90.0, 220.0, 90.0, 330.0]], Some(first)), first);
        assert_eq!(put(&[], Some(first)), (0.0, ROW));
    }

    #[test]
    fn edits_places_are_known_from_hand_moves() {
        let at = |x: f32, y: f32| {
            let transform = Transform {
                x,
                y,
                ..Transform::default()
            };
            placed_by_edit("her to stop.", &style(false), &transform, (1920, 1080))
        };
        let size = subtitle_size("her to stop.", &style(false), 1080);
        let corner = spots(size, 0.0, FRAME, ROW)[4];
        assert!(at(0.0, ROW) && at(corner.0, corner.1) && !at(0.0, -300.0));
    }
}
