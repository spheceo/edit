//! Faces in the footage, for anything that has to stay off them or sit by them (faces.ts): the detector is
//! `edit_engine::faces` (two frames a second, kept per file in its cache folder, so footage looked at once is read
//! back for free); this is where a face is on the project's frame, one face followed through the samples, and the
//! clear place for a subtitle.
//!
//! What another module asks for:
//! - `cached` / `faces_in`: the faces found so far in a file (a check, which never looks at anything new), or found now;
//! - `picture_at`, `in_frame`: the footage under a frame, and a face of it in project pixels from the frame's centre;
//! - `overlap`, `grown`, `subtitle_size`, `rect`: what a subtitle covers, against a face with its hair and chin;
//! - `seats::seats` and `moving_seats::find`: which face is whose.
//!
//! `place_subtitles`: each of a subtitled video's labelled subtitles keeps the house place (bottom middle) unless a
//! face seen while it's up would be under it; it then goes to the first of bottom left, bottom right, top middle, top
//! left, top right that's clear (the least covered when none is), staying where the line just before it moved to while
//! the face is still close, so a conversation's lines don't jump about. One moved by hand stays put.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use edit_core::{Clip, ClipContent, Media, MediaKind, Project, TextStyle, TrackKind, Transform};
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

type Requests = BTreeMap<String, ((u32, u32), BTreeSet<i64>)>;

/// Captions and subtitles often sample the same frames. Read each frame once
/// per source and preserve the first size seen for a shared file.
pub(crate) fn requested<'a>(samples: impl IntoIterator<Item = (&'a Media, &'a [i64])>) -> Requests {
    let mut wanted = Requests::new();
    for (media, indexes) in samples {
        wanted
            .entry(media.path.clone())
            .or_insert_with(|| ((media.width, media.height), BTreeSet::new()))
            .1
            .extend(indexes);
    }
    wanted
}

/// The faces at `wanted` (per file: its picture size and sample indexes), one file at a time; a file that can't be
/// read is logged and left out (its captions go bottom middle).
pub async fn faces_in(wanted: Requests) -> HashMap<String, Found> {
    let mut seen = HashMap::new();
    for (path, (size, indexes)) in wanted {
        let source = PathBuf::from(&path);
        let found =
            crate::spawn_blocking(move || edit_engine::faces::detect(&source, size, &indexes))
                .await;
        match found {
            Ok(Ok(found)) => {
                seen.insert(path, found);
            }
            Ok(Err(error)) => diag::warn!("captions", "faces in {path}: {error}"),
            Err(error) => diag::warn!("captions", "faces in {path}: {error}"),
        }
    }
    seen
}

/// A still of `media` at `time` seconds into `out`, `wide` pixels across.
pub(crate) async fn still(media: &str, time: f64, wide: u32, out: &Path) -> Result<(), String> {
    let mut command = tokio::process::Command::from(edit_engine::util::quiet_ffmpeg());
    command.args(["-y"]);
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
    video_at(project, at, Picture::Caption)
}

#[derive(Clone, Copy)]
pub(crate) enum Picture<'a> {
    Caption,
    Effect,
    Under(&'a Clip),
}

/// A batch of captions may need thousands of independent playhead lookups.
/// Order by start and track the latest end reached so far, so a long clip
/// beneath short overlays remains a candidate. Keep the project order for ties.
pub(crate) struct Pictures<'a> {
    project: &'a Project,
    shots: Vec<(usize, &'a Clip, i64)>,
    files: HashMap<&'a str, &'a Media>,
}

impl<'a> Pictures<'a> {
    pub fn new(project: &'a Project) -> Self {
        let mut shots: Vec<_> = project
            .clips
            .iter()
            .enumerate()
            .filter(|(_, c)| c.is_video())
            .map(|(order, c)| (order, c, c.end()))
            .collect();
        shots.sort_unstable_by_key(|(_, c, _)| c.start);
        let mut until = i64::MIN;
        for (_, _, end) in &mut shots {
            until = until.max(*end);
            *end = until;
        }
        Self {
            project,
            shots,
            files: crate::media::by_id(&project.media),
        }
    }

    pub fn covering(&self, at: i64, latest: i64) -> impl Iterator<Item = (usize, &'a Clip)> + '_ {
        let first = self.shots.partition_point(|(_, _, until)| *until <= at);
        self.shots
            .iter()
            .skip(first)
            .take_while(move |(_, clip, _)| clip.start <= latest)
            .filter(move |(_, clip, _)| clip.end() > at)
            .map(|&(i, clip, _)| (i, clip))
    }

    fn media(&self, clip: &Clip) -> Option<&'a Media> {
        self.files.get(clip.video_id()?).copied()
    }

    pub fn caption(&self, at: i64) -> Option<(&'a Clip, &'a Media)> {
        let clip = top(self.project, self.covering(at, at), Picture::Caption, |c| {
            self.media(c)
        })?;
        Some((clip, self.media(clip)?))
    }

    /// Prefer the recording heard (including its cleaned copy), then
    /// the first real footage in project order. A cut may round one frame up.
    pub fn speaker(&self, at: f64, source: &str, heard: &str) -> Option<(&'a Clip, &'a Media)> {
        if !at.is_finite() {
            return None;
        }
        let (_, _, clip) = self
            .covering(at.floor() as i64, (at + 1.).floor() as i64)
            .filter_map(|(order, clip)| {
                let id = clip.video_id()?;
                layer(self.project, &clip.track)?;
                let fallback = id != source && id != heard;
                if fallback && !self.media(clip).is_some_and(footage) {
                    return None;
                }
                Some((fallback, order, clip))
            })
            .min_by_key(|&(fallback, order, _)| (fallback, order))?;
        Some((clip, self.media(clip)?))
    }
}

fn footage(media: &Media) -> bool {
    media.kind == MediaKind::Video && media.effect.is_none()
}

fn layer(project: &Project, id: &str) -> Option<usize> {
    project
        .tracks
        .iter()
        .position(|t| t.id == id && t.kind == TrackKind::Video && !t.hidden)
}

pub(crate) fn video_at<'p>(
    project: &'p Project,
    at: i64,
    purpose: Picture<'_>,
) -> Option<&'p Clip> {
    let playing = project
        .clips
        .iter()
        .enumerate()
        .filter(|(_, c)| c.contains(at) && c.is_video());
    top(project, playing, purpose, |c| project.media(c.video_id()?))
}

/// Followers may track a graphic underneath them. Captions and effects
/// need real footage. At equal layer, the last clip in project order wins.
fn top<'p>(
    project: &'p Project,
    playing: impl Iterator<Item = (usize, &'p Clip)>,
    purpose: Picture<'_>,
    media: impl Fn(&Clip) -> Option<&'p Media>,
) -> Option<&'p Clip> {
    let ceiling = match purpose {
        Picture::Under(target) => layer(project, &target.track),
        _ => None,
    };
    playing
        .filter_map(|(order, clip)| {
            let rank = layer(project, &clip.track)?;
            let take = match purpose {
                Picture::Under(target) => {
                    target.id != clip.id && ceiling.is_none_or(|max| rank <= max)
                }
                Picture::Caption => {
                    !project.tracks.get(rank)?.subtitles && media(clip).is_some_and(footage)
                }
                Picture::Effect => media(clip).is_some_and(footage),
            };
            take.then_some((rank, order, clip))
        })
        .max_by_key(|&(rank, order, _)| (rank, order))
        .map(|(_, _, clip)| clip)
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

/// The framing and face samples for the footage behind one subtitle.
struct Under<'a> {
    media: &'a Media,
    transform: Transform,
    indexes: Vec<i64>,
}

impl<'a> Under<'a> {
    fn of(
        project: &Project,
        (clip, media): (&Clip, &'a Media),
        from: i64,
        to: i64,
    ) -> Option<Self> {
        let (source_in, speed) = clip.source_timing()?;
        let a_frame = speed / project.fps();
        let source = |frame: i64| source_in + (frame - clip.start) as f64 * a_frame;
        let first = from.max(clip.start);
        let last = to.min(clip.end()).max(first + 1);
        Some(Self {
            media,
            transform: crate::tracking::footage_framing(clip, clip.transform()?, (from + to) / 2),
            indexes: indexes_between(source(first), source(last)),
        })
    }
}

/// One subtitle to place.
struct Line<'a> {
    clip: &'a Clip,
    size: (f32, f32),
    label: f32,
    at: Transform,
    under: Option<Under<'a>>,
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
    let pictures = Pictures::new(&project);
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
            clip,
            size: subtitle_size(text, style, height),
            label: label_room(style, height),
            at: *transform,
            under: pictures
                .caption(clip.start + clip.duration / 2)
                .and_then(|picture| Under::of(&project, picture, clip.start, clip.end())),
        });
    }
    lines.sort_by_key(|line| line.clip.start);
    let wanted = requested(lines.iter().filter_map(|line| {
        let under = line.under.as_ref()?;
        Some((under.media, under.indexes.as_slice()))
    }));
    let files: Vec<String> = wanted.keys().cloned().collect();
    let seen = faces_in(wanted).await;
    let unread: Vec<String> = files
        .into_iter()
        .filter(|path| !seen.contains_key(path))
        .collect();
    // Where each goes, in order, each after the one before (when that ended within a second of it).
    let mut moves: Vec<(&Clip, Spot)> = Vec::new();
    let mut previous: Option<(i64, Spot)> = None;
    let mut with_faces = 0;
    for line in &lines {
        let faces: Vec<Face> = line
            .under
            .iter()
            .filter_map(|under| Some((under, seen.get(&under.media.path)?)))
            .flat_map(|(under, found)| {
                under
                    .indexes
                    .iter()
                    .filter_map(|index| found.get(index))
                    .flatten()
                    .map(|face| {
                        in_frame(
                            (under.media.width, under.media.height),
                            &under.transform,
                            frame,
                            face,
                        )
                    })
            })
            .collect();
        with_faces += usize::from(!faces.is_empty());
        let before = previous
            .filter(|(ended, _)| line.clip.start - ended <= project.fps().round() as i64)
            .map(|(_, spot)| spot);
        let spot = place(line.size, frame, line.label, &faces, before, house);
        previous = Some((line.clip.end(), spot));
        if (spot.0 - line.at.x).abs() >= 1.0 || (spot.1 - line.at.y).abs() >= 1.0 {
            moves.push((line.clip, spot));
        }
    }
    let (live, moved) = app.store.update(id, "agent", |project| {
        Ok(crate::captions_core::apply_layout(
            project,
            moves,
            |clip, spot| {
                if let ClipContent::Text { transform, .. } = &mut clip.content {
                    (transform.x, transform.y) = spot;
                }
            },
        ))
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
    fn repeated_sources_use_one_sorted_set_of_samples_and_the_first_dimensions() {
        let movie = |path: &str, width: u32| -> Media {
            serde_json::from_value(json!({
            "id":path,"kind":"video","name":"shot","path":path,"duration":60,"width":width,"height":720
        })).expect("footage")
        };
        let a = movie("a", 1280);
        let other = movie("a", 1920);
        let b = movie("b", 640);
        let wanted = requested([(&a, &[3, 1, 3][..]), (&b, &[1, 0]), (&other, &[2, 1])]);
        assert_eq!(wanted.len(), 2);
        assert_eq!(
            wanted.get("a"),
            Some(&((1280, 720), BTreeSet::from([1, 2, 3])))
        );
        assert_eq!(wanted.get("b"), Some(&((640, 720), BTreeSet::from([0, 1]))));
    }

    #[test]
    fn a_picture_lookup_keeps_overlaps_cut_rounding_and_each_tie_breaker() {
        let mut p = Project::new("p".into(), "test".into(), Default::default());
        p.media = serde_json::from_value(json!([
            {"id":"a","name":"a","path":"a","kind":"video","duration":30},
            {"id":"b","name":"b","path":"b","kind":"video","duration":30}
        ]))
        .expect("movies");
        p.clips = serde_json::from_value(json!([
            {"type":"video","track":"v2","id":"later","media":"b","start":6,"duration":2},
            {"type":"video","track":"v1","id":"base","media":"a","start":0,"duration":60},
            {"type":"video","track":"v2","id":"earlier","media":"b","start":4,"duration":6},
            {"type":"video","track":"v3","id":"hidden","media":"a","start":8,"duration":70},
            {"type":"video","track":"gone","id":"lost","media":"a","start":5,"duration":60}
        ]))
        .expect("clips");
        for track in &mut p.tracks {
            track.hidden = track.id == "v3";
        }
        let pics = Pictures::new(&p);
        for at in -2..80 {
            assert_eq!(
                pics.caption(at).map(|(c, _)| c),
                picture_at(&p, at),
                "frame {at}"
            );
        }
        let speaker = |at, source| {
            pics.speaker(at, source, "clean")
                .map(|(c, _)| c.id.as_str())
        };
        assert_eq!(speaker(2.9, "b"), Some("base"));
        assert_eq!(speaker(3.0, "b"), Some("earlier"));
        assert_eq!(speaker(5.25, "b"), Some("later"));
        assert_eq!(speaker(6.5, "a"), Some("base"));
        assert_eq!(speaker(8.0, "b"), Some("earlier"));
        assert_eq!(speaker(11.0, "b"), Some("base"));
        assert_eq!(speaker(60.0, "a"), None);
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
