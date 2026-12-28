//! A project script laid out on the timeline (script.ts `layOut`, `clearLayout`, `addCutIn`, `cutInStyle` and
//! project.ts `insertTime` for a plain insertion): every block not placed yet goes on after what's there, in script
//! order. A footage range plays its media's stretch on the lower video track (its sound linked on the audio track),
//! its file's colour shared by every range of it; a range whose file the import went on without holds its place as a
//! black card of the Doc's length; a sound-only file is a black card over its sound. A cut-in is a 3 s purple black
//! card with its narration over it as text (sized so long narration still fits); a cut-in whose voice-over is placed
//! already is left as it is.
//!
//! A footage clip fills the frame (framing.ts `fill`, without the letterbox borders the framing pass finds later).

use std::collections::{HashMap, HashSet};

use edit_core::{Clip, ClipContent, MediaKind, Project, ScriptBlock, TextStyle, TrackKind};
use serde_json::{json, Value};

use crate::script::preview;

/// A cut-in card's length before its voice-over is placed (seconds).
pub const CUT_IN_SECONDS: f64 = 3.0;

const FILE_COLORS: [&str; 6] = ["blue", "cyan", "green", "orange", "pink", "yellow"];

/// The note a cut-in added by `add_cut_in` carries.
pub const ADDED_CUT_IN: &str = "Added cut-in";

/// Rust's round as JavaScript's `Math.round` (half up).
fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

pub(crate) fn frames(value: f64) -> i64 {
    #[allow(clippy::cast_possible_truncation)]
    {
        js_round(value) as i64
    }
}

/// A clip from its JSON (every field the layout gives is one serde reads; only a bug makes one it can't, said).
pub fn clip(value: Value) -> Option<Clip> {
    serde_json::from_value(value)
        .map_err(|error| crate::diag::error!("script", "a laid-out clip didn't read: {error}"))
        .ok()
}

/// A text clip of `text` styled as a cut-in's words.
fn cut_in_words(value: Value, width: u32, height: u32, text: &str) -> Option<Clip> {
    let mut over = clip(value)?;
    if let ClipContent::Text { style, .. } = &mut over.content {
        *style = cut_in_style(width, height, text);
    }
    Some(over)
}

/// The video (or audio) tracks, in order.
pub fn tracks_of(project: &Project, kind: TrackKind) -> Vec<String> {
    project
        .tracks
        .iter()
        .filter(|track| track.kind == kind)
        .map(|track| track.id.clone())
        .collect()
}

/// `1h02m03s`.
pub fn clock(seconds: f64) -> String {
    let whole = js_round(seconds).max(0.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let whole = whole as u64;
    format!(
        "{}h{:02}m{:02}s",
        whole / 3600,
        (whole / 60) % 60,
        whole % 60
    )
}

/// The cut-in card's text: sized so long narration still fits on screen.
pub fn cut_in_style(width: u32, height: u32, text: &str) -> TextStyle {
    #[allow(clippy::cast_precision_loss)]
    let (width, height) = (width as f32, height as f32);
    let k = height / 1080.0;
    let max_width = width * 0.62;
    #[allow(clippy::cast_precision_loss)]
    let chars = text.chars().count().max(1) as f32;
    let fit = ((0.75 * height * max_width) / chars).sqrt();
    let size = js_round(f64::from(fit.max(22.0 * k).min(46.0 * k)));
    serde_json::from_value(json!({
        "font": "Geist",
        "weight": 500,
        "size": size,
        "color": [1, 1, 1, 1],
        "tracking": 0,
        "line_height": 1.4,
        "glow": {"enabled": false, "color": null, "radius": 46, "strength": 0.5},
        "max_width": js_round(f64::from(max_width)),
        "align": "center",
    }))
    .unwrap_or_default()
}

/// A footage picture filling the frame: scaled over so no black bars show (a 4:3 tape in a 16:9 edit).
pub fn fill(project: &Project, media: &edit_core::Media) -> Value {
    let (big_w, big_h) = (
        f64::from(project.settings.width),
        f64::from(project.settings.height),
    );
    let w = if media.width > 0 {
        f64::from(media.width)
    } else {
        big_w
    }
    .max(1.0);
    let h = if media.height > 0 {
        f64::from(media.height)
    } else {
        big_h
    }
    .max(1.0);
    let fit = (big_w / w).min(big_h / h);
    let scale = (big_w / (w * fit)).max(big_h / (h * fit)) * 1.004;
    let mut y = 0.0;
    if media.kind == MediaKind::Image {
        // A photo taller than the frame keeps its top, where the faces are.
        let shown = h * fit * scale;
        y += (shown * (0.5 - 0.35)).min(((shown - big_h) / 2.0).max(0.0));
    }
    json!({"x": 0, "y": js_round(y * 10.0) / 10.0, "scale": js_round(scale * 10000.0) / 10000.0, "rotation": 0})
}

/// Collect the download spans and word-timed cuts in a single pass. An inserted
/// case shares its sources with the original edit, but only its new cuts need timing.
#[derive(Default)]
pub(crate) struct SourceRanges {
    pub download: Vec<(f64, f64)>,
    pub timed: Vec<(f64, f64)>,
}

pub(crate) fn source_ranges<'a>(
    project: &Project,
    files: impl IntoIterator<Item = &'a str>,
) -> HashMap<&'a str, SourceRanges> {
    let mut sources: HashMap<_, _> = files
        .into_iter()
        .map(|file| (file, SourceRanges::default()))
        .collect();
    if sources.is_empty() {
        return sources;
    }
    let inserting = pending_case(project);
    for block in project.script_blocks() {
        let ScriptBlock::Footage {
            file,
            start,
            end,
            label,
            words,
            notes,
            ..
        } = block
        else {
            continue;
        };
        let Some(source) = sources.get_mut(file.as_str()) else {
            continue;
        };
        let case = preview::reuse_case_of(label).is_some();
        let whole = preview::reused_label(label) || label == preview::WHOLE_SOURCE;
        source.download.push((
            if case { 0.0 } else { *start },
            if whole { f64::from(u32::MAX) } else { *end },
        ));
        if needs_footage(block, inserting)
            && (words.is_some() || case || preview::cue_words(notes).is_some())
        {
            source.timed.push((*start, *end));
        }
    }
    sources
}

/// Ranges to cut from a replacement recording.
pub fn file_ranges(project: &Project, file: &str) -> Vec<(f64, f64)> {
    source_ranges(project, [file])
        .remove(file)
        .unwrap_or_default()
        .download
}

/// An existing footage clip stays in place during an insertion, even if it was later removed.
pub(crate) fn needs_footage(block: &ScriptBlock, inserting: bool) -> bool {
    matches!(block, ScriptBlock::Footage{clip,..} if !inserting || clip.is_none())
}

/// The script's narration as a voice-over's lines: its words and `Cut-in N`.
pub fn narration_lines(project: &Project) -> Vec<(String, Option<String>)> {
    project
        .script_blocks()
        .iter()
        .filter_map(|block| match block {
            ScriptBlock::Narration { text, .. } if !text.trim().is_empty() => {
                Some(text.trim().to_owned())
            }
            _ => None,
        })
        .enumerate()
        .map(|(index, text)| (text, Some(format!("Cut-in {}", index + 1))))
        .collect()
}

/// Takes the layout off: every clip a block placed (and what's linked to it) goes, the blocks forget them.
pub fn clear_layout(project: &mut Project) {
    let Some(script) = project.script.as_mut() else {
        return;
    };
    let mut placed: HashSet<String> = HashSet::new();
    for block in &mut script.blocks {
        match block {
            ScriptBlock::Narration {
                clip, voiceover, ..
            } => {
                if let Some(id) = voiceover.take() {
                    placed.insert(id);
                }
                if let Some(id) = clip.take() {
                    placed.insert(id);
                }
            }
            ScriptBlock::Footage { clip, .. } => {
                if let Some(id) = clip.take() {
                    placed.insert(id);
                }
            }
        }
    }
    let links: HashSet<String> = project
        .clips
        .iter()
        .filter(|clip| placed.contains(&clip.id))
        .filter_map(|clip| clip.link.clone())
        .collect();
    project.clips.retain(|clip| {
        !placed.contains(&clip.id) && !clip.link.as_ref().is_some_and(|link| links.contains(link))
    });
}

fn color_of(colors: &mut HashMap<String, &'static str>, file: &str) -> &'static str {
    let next = FILE_COLORS
        .get(colors.len() % FILE_COLORS.len())
        .copied()
        .unwrap_or("blue");
    colors.entry(file.to_owned()).or_insert(next)
}

/// The name of the footage a gone-without range stood for.
fn gone_name(notes: &[String]) -> Option<String> {
    notes.iter().find_map(|note| {
        note.strip_prefix(crate::project_script::GONE_WITHOUT_NOTE)
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
    })
}

/// Places every block not on the timeline yet, in script order, after what's there.
pub fn lay_out(project: &mut Project) {
    if project.script.is_none() {
        return;
    }
    while tracks_of(project, TrackKind::Video).len() < 2 {
        project.add_track(TrackKind::Video);
    }
    if tracks_of(project, TrackKind::Audio).is_empty() {
        project.add_track(TrackKind::Audio);
    }
    let videos = tracks_of(project, TrackKind::Video);
    let (Some(lower), Some(upper)) = (videos.first().cloned(), videos.get(1).cloned()) else {
        return;
    };
    let Some(audio) = tracks_of(project, TrackKind::Audio).first().cloned() else {
        return;
    };
    let fps = project.fps();
    let (width, height) = (project.settings.width, project.settings.height);
    let mut colors: HashMap<String, &'static str> = HashMap::new();
    let mut cursor = project.duration();
    let mut cut_ins = 0usize;
    // Cut-ins (numbered from 1) whose voice-over is on the timeline: placed.
    let voiced: HashSet<usize> = project
        .script_blocks()
        .iter()
        .filter(|block| matches!(block, ScriptBlock::Narration { .. }))
        .enumerate()
        .filter_map(|(index, block)| match block {
            ScriptBlock::Narration {
                voiceover: Some(id),
                ..
            } if project.clip(id).is_some() => Some(index + 1),
            _ => None,
        })
        .collect();
    let mut blocks = project
        .script
        .as_ref()
        .map(|script| script.blocks.clone())
        .unwrap_or_default();
    let mut added: Vec<Clip> = Vec::new();
    for block in &mut blocks {
        match block {
            ScriptBlock::Footage {
                file,
                start,
                end,
                media,
                media_start,
                cut,
                clip: placed,
                notes,
                ..
            } => {
                // Placed once already: gone means removed on purpose, so it isn't put back. A re-cut clears these.
                if placed.is_some() {
                    continue;
                }
                let offset = media_start.unwrap_or(0.0);
                let (from_doc, to_doc) = cut.map_or((*start, *end), |[a, b]| (a, b));
                let found = media.as_ref().and_then(|id| project.media(id)).cloned();
                let Some(found) = found else {
                    let gone = notes
                        .iter()
                        .any(|note| note.starts_with(crate::project_script::GONE_WITHOUT_NOTE));
                    if !gone {
                        continue;
                    }
                    let length = frames((to_doc - from_doc) * fps).max(0);
                    if length <= 0 {
                        continue;
                    }
                    let shade = color_of(&mut colors, file);
                    let id = project.fresh_id("c");
                    let name = format!(
                        "{} · didn't come in",
                        gone_name(notes).unwrap_or_else(|| "Footage".to_owned())
                    );
                    added.extend(clip(json!({"id": id, "track": lower, "start": cursor, "duration": length, "color": shade, "name": name, "type": "solid", "fill": [0, 0, 0, 1], "opacity": 1})));
                    *placed = Some(id);
                    cursor += length;
                    continue;
                };
                let from = (from_doc - offset).max(0.0).min(found.duration);
                let to = (to_doc - offset).min(found.duration);
                if to <= from {
                    continue;
                }
                let color = color_of(&mut colors, file);
                let length = frames((to - from) * fps).max(1);
                let link = found.has_audio.then(|| project.fresh_id("l"));
                let id = project.fresh_id("c");
                if found.kind == MediaKind::Audio {
                    // A sound-only file (a police call) has no picture: a black card holds its place.
                    added.extend(clip(json!({"id": id, "track": lower, "start": cursor, "duration": length, "color": color, "link": link, "name": format!("{} · sound only", found.name), "type": "solid", "fill": [0, 0, 0, 1], "opacity": 1})));
                } else {
                    added.extend(clip(json!({"id": id, "track": lower, "start": cursor, "duration": length, "color": color, "link": link, "type": "video", "media": found.id, "source_in": from, "speed": 1, "transform": fill(project, &found)})));
                }
                if found.has_audio {
                    let sound = project.fresh_id("c");
                    added.extend(clip(json!({"id": sound, "track": audio, "start": cursor, "duration": length, "color": color, "link": link, "type": "audio", "media": found.id, "source_in": from, "speed": 1})));
                }
                *placed = Some(id);
                cursor += length;
            }
            ScriptBlock::Narration {
                text, clip: placed, ..
            } => {
                cut_ins += 1;
                if placed.is_some() || voiced.contains(&cut_ins) {
                    continue;
                }
                let length = frames(CUT_IN_SECONDS * fps).max(1);
                let link = project.fresh_id("l");
                let card = project.fresh_id("c");
                added.extend(clip(json!({"id": card, "track": lower, "start": cursor, "duration": length, "color": "purple", "name": format!("Cut-in {cut_ins}"), "link": link, "type": "solid", "fill": [0, 0, 0, 1], "opacity": 1})));
                let words = project.fresh_id("c");
                added.extend(cut_in_words(json!({"id": words, "track": upper, "start": cursor, "duration": length, "color": "purple", "link": link, "type": "text", "text": text}), width, height, text));
                *placed = Some(card);
                cursor += length;
            }
        }
    }
    project.clips.extend(added);
    if let Some(script) = project.script.as_mut() {
        script.blocks = blocks;
    }
}

/// Whether laying out now would put a range after blocks that follow it in the script.
pub fn out_of_order(project: &Project) -> bool {
    let mut waiting = false;
    for block in project.script_blocks() {
        match block {
            ScriptBlock::Footage {
                clip: None,
                media: Some(media),
                ..
            } if project.media(media).is_some() => waiting = true,
            ScriptBlock::Footage { clip: Some(_), .. } if waiting => return true,
            ScriptBlock::Narration {
                clip, voiceover, ..
            } if waiting && (clip.is_some() || voiceover.is_some()) => return true,
            _ => {}
        }
    }
    false
}

/// A dip or flash ending at a cut, or centred over it, follows the cut.
pub(crate) fn marks_cut(clip: &Clip, frame: i64) -> bool {
    matches!(
        clip.content,
        ClipContent::Adjustment { .. } | ClipContent::Solid { .. }
    ) && (clip.end() == frame
        || (clip.start < frame && clip.start.saturating_add(clip.duration / 2) == frame))
}

/// Whether a clip is a short mark at a cut (a flash, a dip, a whoosh): it moves with the cut, never stretched.
fn is_mark(project: &Project, clip: &Clip, subtitles: &HashSet<String>, short: i64) -> bool {
    if subtitles.contains(&clip.track) || clip.duration > short {
        return false;
    }
    match &clip.content {
        ClipContent::Solid { .. } | ClipContent::Adjustment { .. } => true,
        ClipContent::Video { media, .. } => project
            .media(media)
            .is_some_and(|media| media.effect.is_some()),
        ClipContent::Audio { media, .. } => project
            .media(media)
            .is_some_and(|media| media.kind == MediaKind::Audio),
        _ => false,
    }
}

/// Seconds of source left after a clip's end (none to speak of for graphics: plenty).
fn source_left(project: &Project, clip: &Clip, fps: f64) -> f64 {
    let (media, source_in, speed) = match &clip.content {
        ClipContent::Video {
            media,
            source_in,
            speed,
            ..
        }
        | ClipContent::Audio {
            media,
            source_in,
            speed,
            ..
        } => (media, *source_in, *speed),
        _ => return f64::INFINITY,
    };
    match project.media(media) {
        Some(found) if found.kind != MediaKind::Image && found.duration > 0.0 => {
            #[allow(clippy::cast_precision_loss)]
            let played = clip.duration as f64 / fps * speed;
            found.duration - (source_in + played)
        }
        _ => f64::INFINITY,
    }
}

/// Puts `count` more frames into the timeline at `at` on every track (a plain insertion, the reverse of remove_time):
/// what starts at or after it moves right, what plays across it plays on longer (its keyframes and words past `at`
/// moving with the rest); a short mark across it, or a shot whose source runs out, stays as it was.
pub fn insert_time(project: &mut Project, at: i64, count: i64) {
    if count <= 0 {
        return;
    }
    let fps = project.fps().max(1.0);
    let subtitles: HashSet<String> = project
        .tracks
        .iter()
        .filter(|track| track.subtitles)
        .map(|track| track.id.clone())
        .collect();
    let short = frames(2.0 * fps);
    let decisions: Vec<(usize, u8)> = project
        .clips
        .iter()
        .enumerate()
        .map(|(index, clip)| {
            let end = clip.end();
            let speed = match &clip.content {
                ClipContent::Video { speed, .. } | ClipContent::Audio { speed, .. } => *speed,
                _ => 1.0,
            };
            let kind = if subtitles.contains(&clip.track) && (clip.start - at).abs() <= 1 {
                1 // lengthened from the cut
            } else if clip.start >= at {
                2 // moved
            } else if end > at {
                let short_text =
                    clip.is_text() && !subtitles.contains(&clip.track) && clip.duration <= short;
                #[allow(clippy::cast_precision_loss)]
                let wanted = count as f64 / fps * speed;
                if is_mark(project, clip, &subtitles, short) || short_text {
                    0
                } else if source_left(project, clip, fps) >= wanted {
                    3 // plays on across it
                } else {
                    0
                }
            } else {
                0
            };
            (index, kind)
        })
        .collect();
    for (index, kind) in decisions {
        let Some(clip) = project.clips.get_mut(index) else {
            continue;
        };
        match kind {
            1 => {
                clip.start = clip.start.min(at);
                clip.duration += count;
                shift_words(clip, 1, count);
            }
            2 => clip.start += count,
            3 => {
                let own = at - clip.start;
                clip.duration += count;
                for keys in clip.keyframes.values_mut() {
                    for key in keys.iter_mut() {
                        #[allow(clippy::cast_precision_loss)]
                        if key.frame >= own as f32 {
                            key.frame += count as f32;
                        }
                    }
                }
                shift_words(clip, own, count);
            }
            _ => {}
        }
    }
    if let Some(mark) = project.mark_in.as_mut().filter(|mark| **mark >= at) {
        *mark += count;
    }
    if let Some(mark) = project.mark_out.as_mut().filter(|mark| **mark >= at) {
        *mark += count;
    }
    for segment in &mut project.segments {
        if segment.start >= at {
            segment.start += count;
        }
        if segment.end > at {
            segment.end += count;
        }
    }
    for marker in &mut project.markers {
        if marker.frame >= at {
            marker.frame += count;
        }
    }
    for range in &mut project.ranges {
        if range.start >= at {
            range.start += count;
        }
        if range.end > at {
            range.end += count;
        }
    }
}

fn shift_words(clip: &mut Clip, from: i64, count: i64) {
    if let ClipContent::Text { word_times, .. } = &mut clip.content {
        #[allow(clippy::cast_precision_loss)]
        let (from, count) = (from as f32, count as f32);
        for time in word_times.iter_mut() {
            if *time >= from {
                *time += count;
            }
        }
    }
}

/// Where a block plays on the timeline (its voice-over's start for voiced narration), if it's placed.
fn start_of(project: &Project, block: &ScriptBlock) -> Option<i64> {
    let id = match block {
        ScriptBlock::Narration {
            voiceover, clip, ..
        } => voiceover.as_ref().or(clip.as_ref()),
        ScriptBlock::Footage { clip, .. } => clip.as_ref(),
    }?;
    project.clip(id).map(|clip| clip.start)
}

/// A cut-in the script didn't have, added at the cut at frame `at`: the time opened there, the black card with its
/// words placed in it, and a narration block for it before the first block placed after the cut, so
/// generate_voiceover voices it like the others. The card's id.
pub fn add_cut_in(project: &mut Project, text: &str, at: i64) -> Result<String, String> {
    if project.script.is_none() {
        return Err("this project has no script to add a cut-in to".to_owned());
    }
    let words = text.trim().to_owned();
    crate::reject_if(
        words.is_empty(),
        "text is the cut-in's narration, word for word",
    )?;
    let lower = tracks_of(project, TrackKind::Video).first().cloned();
    let on_cut = project.clips.iter().any(|clip| {
        clip.is_video()
            && Some(&clip.track) == lower.as_ref()
            && (clip.end() == at || clip.start == at)
    });
    if at != 0 && !on_cut {
        return Err(
            "at must be a cut on the footage track (a frame where one clip ends or starts)"
                .to_owned(),
        );
    }
    let length = frames(CUT_IN_SECONDS * project.fps()).max(1);
    insert_time(project, at, length);
    let (width, height) = (project.settings.width, project.settings.height);
    let link = project.fresh_id("l");
    let card = project.fresh_id("c");
    let track = crate::mcp::tools::project::free_track(project, TrackKind::Video, at, at + length);
    project.clips.extend(clip(json!({"id": card, "track": track, "start": at, "duration": length, "color": "purple", "name": "Cut-in (added)", "link": link, "type": "solid", "fill": [0, 0, 0, 1], "opacity": 1})));
    let over_track =
        crate::mcp::tools::project::free_track(project, TrackKind::Video, at, at + length);
    let over_id = project.fresh_id("c");
    project.clips.extend(cut_in_words(json!({"id": over_id, "track": over_track, "start": at, "duration": length, "color": "purple", "link": link, "type": "text", "text": words}), width, height, &words));
    let blocks = project
        .script
        .as_ref()
        .map(|script| script.blocks.clone())
        .unwrap_or_default();
    let index = blocks
        .iter()
        .position(|block| start_of(project, block).is_some_and(|start| start >= at + length));
    let block = ScriptBlock::Narration {
        text: words,
        notes: vec![ADDED_CUT_IN.to_owned()],
        comments: Vec::new(),
        clip: Some(card.clone()),
        voiceover: None,
        origin: None,
    };
    if let Some(script) = project.script.as_mut() {
        match index {
            Some(index) => script.blocks.insert(index, block),
            None => script.blocks.push(block),
        }
    }
    Ok(card)
}

// ---------------------------------------------------------------------------------------------- a case inserted
// (case_insertion.ts): a compilation's new case is queued after the script with a receipt on its first block, laid
// out after everything there by the import, then moved to its boundary in the same save (`finish_case`).

const PENDING: &str = "edit:pending-case:v1 ";
/// The note every block of an inserted case carries.
pub const CASE: &str = "Added compilation case: ";

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
struct Insertion {
    id: String,
    at: i64,
    before: usize,
    count: usize,
    number: i64,
    title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    anchor: Option<String>,
}

fn pending_receipt(project: &Project) -> Option<&str> {
    project
        .script_blocks()
        .iter()
        .flat_map(ScriptBlock::notes)
        .find_map(|note| note.strip_prefix(PENDING))
}

/// Even a damaged receipt is pending. Validate it before mutating the timeline.
pub fn pending_case(project: &Project) -> bool {
    pending_receipt(project).is_some()
}

fn pending(project: &Project) -> Result<Option<Insertion>, String> {
    let Some(receipt) = pending_receipt(project) else {
        return Ok(None);
    };
    let value: Insertion = serde_json::from_str(receipt)
        .map_err(|_| "The pending case insertion receipt is invalid.".to_owned())?;
    if !valid_request(&value.id) || value.at < 0 || value.count < 1 || value.number < 1 {
        return Err("The pending case insertion receipt is invalid.".to_owned());
    }
    Ok(Some(value))
}

pub(crate) fn pending_case_id(project: &Project) -> Result<Option<String>, String> {
    Ok(pending(project)?.map(|case| case.id))
}

fn valid_request(id: &str) -> bool {
    (1..=80).contains(&id.len())
        && id
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || char == '_' || char == '-')
}

/// Whether case `id` is in the script already.
pub fn has_case(project: &Project, id: &str) -> bool {
    let tag = format!("{CASE}{id}");
    project
        .script_blocks()
        .iter()
        .any(|block| block.notes().contains(&tag))
}

fn boundary(project: &Project, at: i64) -> Result<(), String> {
    if at < 0 || at > project.duration() {
        return Err("Choose a case boundary inside this timeline (frames).".to_owned());
    }
    let crossing: Vec<&str> = project
        .clips
        .iter()
        .filter(|clip| {
            clip.start < at
                && clip.end() > at
                && match &clip.content {
                    ClipContent::Video { .. } => true,
                    ClipContent::Audio { media, .. } => project
                        .media(media)
                        .is_none_or(|media| media.kind != MediaKind::Audio),
                    _ => false,
                }
        })
        .map(|clip| clip.id.as_str())
        .collect();
    if !crossing.is_empty() {
        return Err(format!(
            "The insertion crosses footage or its sound ({}). Split at a clean case boundary first.",
            crossing.join(", ")
        ));
    }
    Ok(())
}

/// What a case insertion is asked with.
pub struct CaseAsk {
    pub id: String,
    pub at: i64,
    pub number: i64,
    pub title: Option<String>,
    pub intro: Option<String>,
    pub before: Option<usize>,
}

/// Queues case `parsed` after the script, to be laid out at frame `ask.at`: false when it's there already.
pub fn queue_case(
    project: &mut Project,
    parsed: &preview::Parsed,
    ask: &CaseAsk,
) -> Result<bool, String> {
    if !valid_request(&ask.id) {
        return Err(
            "request_id must contain 1–80 letters, digits, underscores or hyphens.".to_owned(),
        );
    }
    if has_case(project, &ask.id) {
        return Ok(false);
    }
    if pending(project)?.is_some() {
        return Err("Finish or retry the case already importing before adding another.".to_owned());
    }
    if project.script.is_none() || project.clips.is_empty() {
        return Err("Import and lay out the original script first.".to_owned());
    }
    if ask.number < 1 {
        return Err("at and case_number must be whole numbers (at is timeline frames).".to_owned());
    }
    boundary(project, ask.at)?;
    let count = project
        .script
        .as_ref()
        .map_or(0, |script| script.blocks.len());
    let before = match ask.before {
        Some(before) => before,
        None => project
            .script_blocks()
            .iter()
            .position(|block| {
                block
                    .clip_id()
                    .and_then(|id| project.clip(id))
                    .is_some_and(|clip| clip.start >= ask.at)
            })
            .unwrap_or(count),
    };
    if before > count {
        return Err("before_block is outside the existing script (zero-based).".to_owned());
    }
    let mut blocks = parsed.blocks.clone();
    if !blocks
        .iter()
        .any(|block| matches!(block, ScriptBlock::Footage { .. }))
    {
        return Err("The case has no footage ranges.".to_owned());
    }
    if let Some(intro) = ask
        .intro
        .as_deref()
        .map(str::trim)
        .filter(|intro| !intro.is_empty())
    {
        blocks.insert(
            0,
            ScriptBlock::Narration {
                text: intro.to_owned(),
                notes: Vec::new(),
                comments: Vec::new(),
                clip: None,
                voiceover: None,
                origin: None,
            },
        );
    }
    let title = ask.title.clone().unwrap_or_else(|| parsed.title.clone());
    for block in &mut blocks {
        match block {
            ScriptBlock::Narration {
                clip, voiceover, ..
            } => {
                *clip = None;
                *voiceover = None;
            }
            ScriptBlock::Footage {
                clip,
                media,
                media_start,
                ..
            } => {
                *clip = None;
                *media = None;
                *media_start = None;
            }
        }
        let notes = block.notes_mut();
        notes.push(format!("{CASE}{}", ask.id));
        notes.push(format!("Compilation case {}: {title}", ask.number));
    }
    let anchor = project
        .clips
        .iter()
        .find(|clip| {
            clip.start == ask.at
                && matches!(
                    clip.content,
                    ClipContent::Video { .. } | ClipContent::Solid { .. }
                )
        })
        .map(|clip| clip.id.clone());
    let receipt = Insertion {
        id: ask.id.clone(),
        at: ask.at,
        before,
        count: blocks.len(),
        number: ask.number,
        title,
        anchor,
    };
    let receipt = serde_json::to_string(&receipt).map_err(|error| error.to_string())?;
    if let Some(first) = blocks.first_mut() {
        first.notes_mut().push(format!("{PENDING}{receipt}"));
    }
    if let Some(script) = project.script.as_mut() {
        script.blocks.extend(blocks);
    }
    Ok(true)
}

/// Moves the case laid out after everything (clips not in `previous`) to its boundary, in the same save as the layout.
pub fn finish_case(project: &mut Project, previous: &HashSet<String>) -> Result<(), String> {
    let Some(receipt) = pending(project)? else {
        return Ok(());
    };
    let tag = format!("{CASE}{}", receipt.id);
    let blocks = project
        .script
        .as_ref()
        .map(|script| script.blocks.clone())
        .unwrap_or_default();
    let first = blocks.iter().position(|block| block.notes().contains(&tag));
    let first=first.filter(|first| receipt.before <= *first).ok_or("The script changed while the case was importing; retry after restoring its insertion boundary.")?;
    let added: Vec<ScriptBlock> = blocks
        .get(first..)
        .map(<[ScriptBlock]>::to_vec)
        .unwrap_or_default();
    if added.len() != receipt.count || added.iter().any(|block| !block.notes().contains(&tag)) {
        return Err("The script changed while the case was importing; retry after restoring its insertion boundary.".to_owned());
    }
    if added
        .iter()
        .any(|block| block.clip_id().and_then(|id| project.clip(id)).is_none())
    {
        return Err("Some of the new case's footage is not ready; retry its import.".to_owned());
    }
    let created: Vec<Clip> = project
        .clips
        .iter()
        .filter(|clip| !previous.contains(&clip.id))
        .cloned()
        .collect();
    let (Some(from), Some(end)) = (
        created.iter().map(|clip| clip.start).min(),
        created.iter().map(Clip::end).max(),
    ) else {
        return Err("The new case has no timeline clips to insert.".to_owned());
    };
    let at = match &receipt.anchor {
        Some(anchor) => project.clip(anchor).map(|clip| clip.start).ok_or(
            "The case insertion anchor was deleted while importing; restore it before retrying.",
        )?,
        None => receipt.at,
    };
    project.clips.retain(|clip| previous.contains(&clip.id));
    boundary(project, at)?;
    let segments = project.segments.clone();
    let length = end - from;
    insert_time(project, at, length);
    project.segments = segments
        .into_iter()
        .flat_map(|segment| {
            if segment.end <= at {
                vec![segment]
            } else if segment.start >= at {
                vec![edit_core::Segment {
                    start: segment.start + length,
                    end: segment.end + length,
                    ..segment
                }]
            } else {
                vec![
                    edit_core::Segment {
                        end: at,
                        ..segment.clone()
                    },
                    edit_core::Segment {
                        start: at + length,
                        end: segment.end + length,
                        ..segment
                    },
                ]
            }
        })
        .collect();
    for mut clip in created {
        clip.start += at - from;
        project.clips.push(clip);
    }
    project.markers.push(edit_core::TimelineMarker {
        frame: at,
        name: format!("Case {} · {}", receipt.number, receipt.title),
        note: tag.clone(),
    });
    if !project.segments.is_empty() {
        for block in &added {
            let Some(clip) = block.clip_id().and_then(|id| project.clip(id)).cloned() else {
                continue;
            };
            project.segments.push(edit_core::Segment {
                start: clip.start,
                end: clip.end(),
                kind: if matches!(block, ScriptBlock::Footage { .. }) {
                    edit_core::SegmentKind::Footage
                } else {
                    edit_core::SegmentKind::Narration
                },
                note: tag.clone(),
            });
        }
        project.segments.sort_by_key(|segment| segment.start);
    }
    let mut added = added;
    for block in &mut added {
        block.notes_mut().retain(|note| !note.starts_with(PENDING));
    }
    if let Some(script) = project.script.as_mut() {
        script.blocks.truncate(first);
        let at = receipt.before.min(script.blocks.len());
        let tail = script.blocks.split_off(at);
        script.blocks.extend(added);
        script.blocks.extend(tail);
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use edit_core::{ClipColor, Settings};

    #[test]
    fn an_end_or_midpoint_marks_a_cut() {
        let flash =
            clip(json!({"type":"solid","id":"a","track":"v2","start":10,"duration":7})).unwrap();
        assert!(marks_cut(&flash, 13));
        assert!(marks_cut(&flash, 17));
        assert!(!marks_cut(&flash, 10));
        assert!(!marks_cut(&flash, 14));
    }

    fn project() -> Project {
        let settings: Settings = serde_json::from_value(
            json!({"width": 1920, "height": 1080, "fps": 30, "ntsc": false}),
        )
        .unwrap();
        let mut project = Project::new("p1".to_owned(), "Case".to_owned(), settings);
        project.media.push(
            serde_json::from_value(json!({"id": "m1", "name": "Bodycam.mp4", "path": "/tmp/b.mp4", "kind": "video", "duration": 120.0, "width": 1440, "height": 1080, "fps": 30, "has_audio": true}))
                .unwrap(),
        );
        project.script = Some(edit_core::Script {
            source: Some("script:s1".to_owned()),
            blocks: serde_json::from_value(json!([
                {"kind": "footage", "url": "u", "file": "f1", "start": 10.0, "end": 14.0, "label": "00:10 - 00:14", "media": "m1"},
                {"kind": "narration", "text": "Two weeks later, the detectives came back."},
                {"kind": "footage", "url": "u", "file": "f1", "start": 30.0, "end": 32.0, "label": "00:30 - 00:32", "media": "m1"},
                {"kind": "footage", "url": "u", "file": "f2", "start": 0.0, "end": 2.0, "label": "00:00 - 00:02", "notes": ["Gone without (it couldn't be downloaded): Interview"]},
            ]))
            .unwrap(),
        });
        project
    }

    #[test]
    fn an_insertion_only_times_new_ranges_and_keeps_missing_files_in_script_order() {
        let mut project = project();
        let script = project.script.as_mut().unwrap();
        script.blocks = serde_json::from_value(json!([
            {"kind":"footage", "url":"", "file":"b", "start":0, "end":9, "label":"", "clip":"removed", "words":["an","end"]},
            {"kind":"narration", "text":"New case", "notes":[format!("{PENDING}broken")]},
            {"kind":"footage", "url":"", "file":"a", "start":4, "end":7, "label":"Reuse (case 3)", "media":"lost"},
            {"kind":"footage", "url":"", "file":"b", "start":12, "end":16, "label":"", "words":["a","cut"]},
            {"kind":"footage", "url":"", "file":"c", "start":1, "end":3, "label":"", "media":"m1"},
            {"kind":"footage", "url":"", "file":"d", "start":0, "end":5, "label":"", "notes":["Gone without (it couldn't be downloaded): D"]}
        ])).unwrap();
        assert!(pending_case_id(&project).is_err());
        assert!(crate::project_script::unfinished(&project));
        let files = crate::project_script::missing_files(&project);
        assert_eq!(files, ["b", "a"]);
        let ranges = source_ranges(&project, files.iter().map(String::as_str));
        assert_eq!(ranges.len(), 2);
        assert_eq!(ranges["b"].download, [(0., 9.), (12., 16.)]);
        assert_eq!(ranges["b"].timed, [(12., 16.)]);
        assert_eq!(ranges["a"].download, [(0., f64::from(u32::MAX))]);
        assert_eq!(ranges["a"].timed, [(4., 7.)]);
        project.script_blocks_mut()[1].notes_mut().clear();
        assert!(!crate::project_script::unfinished(&project));
        assert_eq!(
            source_ranges(&project, ["b"])["b"].timed,
            [(0., 9.), (12., 16.)]
        );
    }

    #[test]
    fn a_script_lays_out_in_order_with_cards_and_linked_sound() {
        let mut project = project();
        lay_out(&mut project);
        let durations: Vec<i64> = project.clips.iter().map(|clip| clip.duration).collect();
        // Footage 4 s (picture + sound), cut-in 3 s (card + words), footage 2 s (picture + sound), black card 2 s.
        assert_eq!(durations, vec![120, 120, 90, 90, 60, 60, 60]);
        let starts: Vec<i64> = project.clips.iter().map(|clip| clip.start).collect();
        assert_eq!(starts, vec![0, 0, 120, 120, 210, 210, 270]);
        assert_eq!(project.clips[0].color, ClipColor::Blue);
        assert_eq!(project.clips[6].color, ClipColor::Cyan);
        assert_eq!(
            project.clips[6].name.as_deref(),
            Some("Interview · didn't come in")
        );
        assert!(project
            .script
            .as_ref()
            .unwrap()
            .blocks
            .iter()
            .all(|block| match block {
                ScriptBlock::Footage { clip, .. } | ScriptBlock::Narration { clip, .. } =>
                    clip.is_some(),
            }));
        // Laying out again places nothing more.
        let count = project.clips.len();
        lay_out(&mut project);
        assert_eq!(project.clips.len(), count);
        clear_layout(&mut project);
        assert!(project.clips.is_empty());
        assert!(!crate::project_script::laid_out(&project));
    }

    #[test]
    fn a_cut_in_added_at_a_cut_opens_time_and_joins_the_script() {
        let mut project = project();
        lay_out(&mut project);
        let card = add_cut_in(&mut project, "Then the call came in.", 120).unwrap();
        let added = project.clip(&card).unwrap();
        assert_eq!((added.start, added.duration), (120, 90));
        // The old cut-in moved on by the card's length.
        assert!(project
            .clips
            .iter()
            .any(|clip| clip.start == 210 && clip.name.as_deref() == Some("Cut-in 1")));
        let blocks = &project.script.as_ref().unwrap().blocks;
        assert!(
            matches!(&blocks[1], ScriptBlock::Narration { text, .. } if text == "Then the call came in.")
        );
        assert!(add_cut_in(&mut project, "x", 7).is_err());
        assert_eq!(clock(3723.0), "1h02m03s");
        let style = cut_in_style(1920, 1080, "Short");
        assert!((style.size - 46.0).abs() < f32::EPSILON);
    }
}
