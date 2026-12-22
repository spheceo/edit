//! The sound, read off the timeline (edit_plan.ts `audit`, music_audit.ts, typing_sounds.ts, silent_sounds.ts and
//! edit_tools.ts's sound-effect checks): transitions and pop-ups nobody hears, music that runs on, restarts, stops or
//! changes under a narration, one-moment effects playing their whole file or landing late, risers that peak off their
//! cut, typing that isn't its line's, and a sound placed on a silent stretch of its file.
//!
//! The silent check reads the waveform every file with sound has (`peaks.bin`: a byte per 1/`PEAKS_PER_SECOND` s, the
//! peak as round(sqrt(peak) × 255)); a file whose waveform isn't made yet is passed over.

use std::collections::{BTreeMap, HashMap};

use edit_core::{Clip, ClipContent, Media, MediaKind, TextPreset};
use serde_json::{json, Map, Value};

use super::view::{
    float, is_audio, is_narration, is_text, is_video, joined, name, one, pattern, source_of,
    text_of, two, uncovered, whole, View,
};
use crate::App;

/// Seconds of one song a bed may play before a change is asked for, and an interrogation's, which runs a section.
const LONGEST_BED: f64 = 25.0;
const LONGEST_SECTION_BED: f64 = 90.0;
/// The marker a placed sound lines up on the cut, and one on each other hit in a file of several.
pub const HIT: &str = "hit";
pub const OTHER_HIT: &str = "another hit";
/// A one-moment sound longer than this plays only its hit, for `HIT_PLAY` seconds.
pub const LONG_MOMENT: f64 = 4.0;
pub const HIT_PLAY: f64 = 1.8;
/// Seconds of a sharp sound's file before its hit that may play first.
const LATE_HIT: f64 = 0.2;
/// The waveform byte at -50 dBFS: at or below it a sound plays nothing anyone hears.
const SILENT_BYTE: u8 = 14;
const TRANSITIONS: [&str; 5] = ["Drop", "Flash", "Dip", "Light leak", "Bridge flash"];

pattern!(
    HIT_NAME,
    r"(?i)boom|impact|hit|thud|stinger|bass|drop|slam|sub"
);
pattern!(RISER_NAME, r"(?i)riser|rise|swell|build|reverse|whoosh");
pattern!(RISER, r"(?i)riser|rise\b|swell|build[- ]?up|reverse");
pattern!(
    POPUP,
    r"(?i)^(File Viewer|Photo inset|Name callout|name box|Pause\b)"
);
pattern!(
    MOMENT,
    r"(?i)whoosh|swoosh|swish|impact|\bhit\b|boom|click|riser|stinger|slam|thud|transition|shutter"
);
pattern!(BED, r"(?i)music|drone|ambien|bed\b|loop");
pattern!(
    SHARP,
    r"(?i)shutter|camera|click|impact|\bhit\b|boom|thud|slam|stinger"
);
pattern!(BUILDS, r"(?i)whoosh|swoosh|riser|build");
pattern!(TYPING, r"(?i)typ(ing|ewriter)");

/// Whether a sound's names say it's one moment (a whoosh, a hit), not a bed.
pub fn is_moment(named: &str) -> bool {
    MOMENT.is(named)
}

pub fn is_typing(named: &str) -> bool {
    TYPING.is(named)
}

/// A sound clip's own name and its file's.
pub fn named(view: &View, clip: &Clip) -> String {
    format!(
        "{} {}",
        name(clip),
        view.media(clip).map_or("", |media| media.name.as_str())
    )
}

fn volume(clip: &Clip) -> f32 {
    match &clip.content {
        ClipContent::Audio { volume_db, .. } => *volume_db,
        _ => 0.0,
    }
}

/// The edit's sound effects and music as heard: audio files, never footage's own sound, on a track that plays and not
/// turned down to nothing.
fn placed<'a>(view: &'a View<'a>) -> impl Iterator<Item = (&'a Clip, &'a Media)> + 'a {
    view.clips()
        .filter(|clip| is_audio(clip) && volume(clip) > -40.0 && view.heard(clip))
        .filter(|clip| {
            view.source(clip)
                .is_some_and(|media| media.kind == MediaKind::Audio)
        })
        .filter_map(|clip| Some((clip, view.media(clip)?)))
}

/// Source seconds a clip plays: from, to.
fn played(view: &View, clip: &Clip) -> (f64, f64, f64) {
    let (from, speed) = source_of(clip).unwrap_or((0.0, 1.0));
    (from, from + view.seconds(clip.duration) * speed, speed)
}

/// What a cut is missing to be heard as a section starting: a hit on it, a riser building into it.
pub fn cut_sounds(view: &View, at: i64) -> Vec<&'static str> {
    let second = view.frames(1.0);
    let sounds: Vec<(&Clip, String)> = view
        .shown()
        .filter(|clip| {
            is_audio(clip)
                && !is_narration(clip)
                && !view.is_music(clip)
                && view
                    .source(clip)
                    .is_some_and(|media| media.kind == MediaKind::Audio)
        })
        .map(|clip| (clip, named(view, clip)))
        .collect();
    let mut missing = Vec::new();
    if !sounds.iter().any(|(clip, named)| {
        HIT_NAME.is(named)
            && clip.start <= at + 4
            && clip.end() >= at
            && clip.start >= at - 2 * second
    }) {
        missing.push("a hit");
    }
    if !sounds
        .iter()
        .any(|(clip, named)| RISER_NAME.is(named) && clip.start < at && clip.end() >= at - 6)
    {
        missing.push("a riser");
    }
    missing
}

/// The timeline's sound checks for a full edit. `sections`: an interrogation's, whose beds run a section each.
pub fn issues(view: &View, section_beds: bool) -> Vec<Value> {
    let mut issues = Vec::new();
    unheard(view, &mut issues);
    music(view, section_beds, &mut issues);
    issues
}

/// Transitions and pop-ups with no sound of their own.
fn unheard(view: &View, issues: &mut Vec<Value>) {
    let heard: Vec<(i64, i64)> = view
        .clips()
        .filter(|clip| {
            is_audio(clip)
                && !is_narration(clip)
                && view
                    .source(clip)
                    .is_some_and(|media| media.kind == MediaKind::Audio)
        })
        .map(|clip| (clip.start, clip.end()))
        .collect();
    let (near, short) = (view.frames(0.5), view.frames(4.0));
    for clip in view
        .clips()
        .filter(|clip| TRANSITIONS.contains(&name(clip)))
    {
        let middle = clip.start + clip.duration / 2;
        if !heard.iter().any(|(start, stop)| {
            (start - middle).abs() <= near
                || (stop - start <= short && *start <= middle && middle <= stop + near)
        }) {
            issues.push(json!({ "kind": "silent_transition", "clip": clip.id, "at": middle }));
        }
    }
    let (before, after) = (view.frames(0.7), view.frames(0.3));
    let mut pops: Vec<&Clip> = view
        .clips()
        .filter(|clip| POPUP.is(name(clip)) && !name(clip).starts_with("Pause ·"))
        .collect();
    pops.sort_by_key(|clip| clip.start);
    let mut popped: Vec<i64> = Vec::new();
    for clip in pops {
        // One per moment: a window's frame, picture and name open together.
        if popped.iter().any(|at| (at - clip.start).abs() <= after) {
            continue;
        }
        popped.push(clip.start);
        if !heard.iter().any(|(start, stop)| {
            stop - start <= short && *start >= clip.start - before && *start <= clip.start + after
        }) {
            issues.push(json!({ "kind": "silent_popup", "clip": clip.id, "at": clip.start, "fix": "a soft click on it (add_from_library, ~8 LU under the speech)" }));
        }
    }
}

/// Whether `next` carries on `before` in the same song: a bed split or looped on purpose.
fn continues(view: &View, before: &Clip, next: &Clip) -> bool {
    let Some(media) = view
        .media(next)
        .filter(|_| before.media_id() == next.media_id())
    else {
        return false;
    };
    if (next.start - before.end()).abs() > whole(view.fps / 2.0).max(2) || media.duration <= 0.0 {
        return false;
    }
    let expected = played(view, before).1 % media.duration;
    let from = played(view, next).0;
    (expected - from).abs() <= 0.75 || (expected + media.duration - from).abs() <= 0.75
}

fn music(view: &View, section_beds: bool, issues: &mut Vec<Value>) {
    let music: Vec<&Clip> = view.shown().filter(|clip| view.is_music(clip)).collect();
    let narrations: Vec<&Clip> = view.clips().filter(|clip| is_narration(clip)).collect();
    let longest = if section_beds {
        LONGEST_SECTION_BED
    } else {
        LONGEST_BED
    };
    let grace = view.frames(2.5);
    for clip in &music {
        let (from, to, _) = played(view, clip);
        // A bed over one long narration and no more can't be shorter without stopping or changing in it.
        let one_narration = narrations
            .iter()
            .any(|voice| voice.start - grace <= clip.start && clip.end() <= voice.end() + grace);
        if to - from > longest && !one_narration {
            issues.push(json!({ "kind": "music_bed_long", "clip": clip.id, "start": clip.start, "seconds": one(to - from) }));
        }
    }
    let mut songs: BTreeMap<&str, Vec<&Clip>> = BTreeMap::new();
    for clip in &music {
        songs
            .entry(clip.media_id().unwrap_or(""))
            .or_default()
            .push(clip);
    }
    let often = if section_beds { 6 } else { 3 };
    for (media, mut clips) in songs {
        clips.sort_by_key(|clip| clip.start);
        // Pieces of one continuous bed are one passage; bringing the song back is another.
        let mut starts: Vec<i64> = Vec::new();
        let mut last: Option<&Clip> = None;
        for clip in clips {
            if !last.is_some_and(|before| continues(view, before, clip)) {
                starts.push(clip.start);
            }
            last = Some(clip);
        }
        if starts.len() >= often {
            let named = view.project.media(media).map_or(media, |own| &own.name);
            issues.push(json!({ "kind": "music_repeated", "media": media, "name": named, "start": starts.get(often - 1), "starts": starts }));
        }
    }
    let second = view.frames(1.0);
    for clip in &music {
        let stop = clip.end();
        if let Some(talking) = narrations
            .iter()
            .find(|voice| voice.start < stop && voice.end() - stop > second)
        {
            let carried = music.iter().any(|other| {
                other.id != clip.id
                    && other.start <= stop + second / 2
                    && other.end() > stop + second / 2
            });
            if !carried {
                issues.push(json!({ "kind": "music_stops_mid_narration", "clip": clip.id, "at": stop, "narration_left": one(view.seconds(talking.end() - stop)) }));
            }
        }
        if let Some(under) = narrations
            .iter()
            .find(|voice| clip.start > voice.start + second && clip.start < voice.end() - second)
        {
            issues.push(json!({
                "kind": "music_change_mid_narration",
                "clip": clip.id,
                "at": clip.start,
                "narration": [under.start, under.end()],
                "fix": "keep the bed that's playing to the narration's end (or start this one on the narration's first frame, with its transition); change music only where what we hear changes",
            }));
        }
    }
}

/// Music as a viewer hears it: narration with no bed under it, a bed that starts over every few seconds.
pub fn beds(view: &View) -> Vec<Value> {
    let mut music: Vec<(&Clip, &Media)> = view
        .clips()
        .filter(|clip| is_audio(clip))
        .filter_map(|clip| Some((clip, view.media(clip)?)))
        .filter(|(_, media)| super::view::is_music_file(media))
        .filter(|(clip, _)| !is_narration(clip))
        .collect();
    if music.is_empty() {
        return Vec::new();
    }
    music.sort_by_key(|(clip, _)| clip.start);
    let spans = |clips: Vec<&Clip>| -> Vec<(i64, i64)> {
        joined(
            clips.iter().map(|clip| (clip.start, clip.end())).collect(),
            1,
        )
    };
    let beds = spans(music.iter().map(|(clip, _)| *clip).collect());
    let spoken = spans(view.clips().filter(|clip| is_narration(clip)).collect());
    let most = view.frames(4.0);
    let mut issues = Vec::new();
    for (from, to) in spoken {
        for (start, end) in uncovered(from, to, beds.clone()) {
            if end - start >= most {
                issues.push(json!({
                    "kind": "music_missing_under_narration",
                    "start": start,
                    "end": end,
                    "seconds": one(view.seconds(end - start)),
                    "fix": "cover the narration with a continuous music bed: place one for the whole stretch (seconds long enough), continuing its source rather than restarting it, and fade it only where the bed should end",
                }));
            }
        }
    }
    let mut last: HashMap<&str, &Clip> = HashMap::new();
    for (next, media) in music {
        let Some(before) = last.insert(media.id.as_str(), next) else {
            continue;
        };
        let apart = view.seconds(next.start - before.start);
        if played(view, next).0 > 0.5
            || apart > 15.0
            || view.seconds(next.start - before.end()) > 1.5
            || played(view, before).1 >= media.duration - 0.75
            || continues(view, before, next)
        {
            continue;
        }
        issues.push(json!({
            "kind": "music_restarts_from_zero",
            "clip": next.id,
            "start": next.start,
            "media": media.id,
            "name": media.name,
            "apart_seconds": one(apart),
            "fix": format!("continue {} from where the previous piece reaches instead of starting it at 0 again; when the source itself ends, one loop back to 0 is right, but not every few seconds", media.name),
        }));
    }
    issues
}

/// One-moment sound effects: played whole for seconds, from before a late hit, or several hits at once.
pub fn effects(view: &View) -> Vec<Value> {
    let mut issues = Vec::new();
    for (clip, media) in placed(view) {
        let called = named(view, clip);
        let (from, to, speed) = played(view, clip);
        if MOMENT.is(&called) && !BED.is(&called) && to - from > LONG_MOMENT {
            issues.push(json!({
                "kind": "sfx_long",
                "clip": clip.id,
                "start": clip.start,
                "seconds": one(to - from),
                "fix": format!("one hit, not the file: update its duration to ~{HIT_PLAY} s around the hit (source_in a second before the media's \"hit\" marker) with a short fade_out, or delete it if nothing on screen calls for it; add_from_library places only the hit by itself"),
            }));
        }
        let hit = media
            .markers
            .iter()
            .find(|marker| marker.name == HIT)
            .map(|marker| marker.time);
        // A whoosh or riser builds up to its hit on purpose.
        if let Some(hit) =
            hit.filter(|hit| SHARP.is(&called) && !BUILDS.is(&media.name) && hit - from > LATE_HIT)
        {
            let late = whole((hit - from) / speed * view.fps);
            issues.push(json!({
                "kind": "sfx_late_hit",
                "clip": clip.id,
                "start": clip.start,
                "frames_late": late,
                "fix": format!("its hit lands {late} frames after the clip starts, after a lead-in nobody wants: set source_in to {} and start it {} frames before the moment it's for", two(hit - 0.1), whole(0.1 / speed * view.fps)),
            }));
        }
        let mut hits: Vec<f64> = media
            .markers
            .iter()
            .filter(|marker| marker.name == HIT || marker.name == OTHER_HIT)
            .map(|marker| marker.time)
            .filter(|at| *at >= from - 0.03 && *at < to - 0.02)
            .collect();
        hits.sort_by(f64::total_cmp);
        if let Some(next) = hits.get(1) {
            #[allow(clippy::cast_possible_truncation)]
            let until = (((next - from - 0.01) / speed * view.fps).floor() as i64).max(1);
            issues.push(json!({
                "kind": "sfx_several_hits",
                "clip": clip.id,
                "start": clip.start,
                "hits": hits.len(),
                "fix": format!("its file holds several hits and this clip plays {}: shorten it to end before the next one (duration {until} frames from its source_in), or place it again with add_from_library, which plays one hit by itself", hits.len()),
            }));
        }
    }
    issues
}

/// Risers whose climax (their hit in the last 40%, else their end) misses the cut they build into.
pub fn risers(view: &View) -> Vec<Value> {
    let mut cuts: Vec<i64> = view
        .clips()
        .filter(|clip| TRANSITIONS.contains(&name(clip)))
        .map(|clip| clip.start + clip.duration / 2)
        .chain(
            view.clips()
                .filter(|clip| view.on_base(clip) && is_video(clip))
                .flat_map(|clip| [clip.start, clip.end()]),
        )
        .collect();
    cuts.sort_unstable();
    let mut issues = Vec::new();
    for (clip, media) in placed(view) {
        let (from, to, speed) = played(view, clip);
        if !RISER.is(&named(view, clip)) || media.duration >= 45.0 || to - from > 6.0 {
            continue;
        }
        let peak = media
            .markers
            .iter()
            .find(|marker| marker.name == HIT)
            .map(|marker| marker.time)
            .filter(|hit| *hit >= media.duration * 0.6 && *hit > from && *hit <= to)
            .unwrap_or(to);
        let climax = clip.start + whole((peak - from) / speed * view.fps);
        let cut = cuts.iter().copied().find(|at| {
            *at >= climax - view.frames(0.5)
                && *at <= climax + view.frames(3.0)
                && *at >= clip.start
        });
        // Within a fifth of a second is on it.
        let Some(cut) = cut.filter(|cut| (cut - climax).abs() > view.frames(0.2)) else {
            continue;
        };
        let off = cut - climax;
        issues.push(json!({
            "kind": "riser_off_cut",
            "clip": clip.id,
            "start": clip.start,
            "cut": cut,
            "frames_off": off,
            "fix": format!("its climax is {} frames {} the cut at frame {cut}: move it to start {} (update_clips), so it peaks on the cut", off.abs(), if off > 0 { "before" } else { "after" }, clip.start + off),
        }));
    }
    issues
}

// ------------------------------------------------------------------ typing

/// Each typewriter line's typing: its first frame and the one after its last letter (spaces aren't typed). A coded
/// effect's lines are the ones its page says it types (`window.typing`), where its clip shows them.
fn typed_lines(view: &View) -> Vec<(i64, i64)> {
    let mut lines: Vec<(i64, i64)> = view
        .clips()
        .filter_map(|clip| {
            let ClipContent::Text {
                text, animation, ..
            } = &clip.content
            else {
                return None;
            };
            if animation.preset != TextPreset::Typewriter {
                return None;
            }
            let glyphs = text.chars().filter(|c| !c.is_whitespace()).count();
            let gaps = float(i64::try_from(glyphs.saturating_sub(1)).unwrap_or(0));
            let typing = f64::from(animation.stagger.max(0.0)) * gaps;
            #[allow(clippy::cast_possible_truncation)]
            let length = (typing.ceil() as i64 + 1).max(1);
            Some((clip.start, clip.start + length))
        })
        .collect();
    for clip in view.clips().filter(|clip| is_video(clip)) {
        let (Some(media), Some((source_in, speed))) = (view.media(clip), source_of(clip)) else {
            continue;
        };
        if speed <= 0.0 {
            continue;
        }
        let shown = |at: f64| clip.start + view.frames((at - source_in) / speed);
        lines.extend(
            media
                .typing
                .iter()
                .map(|[from, to]| (shown(*from), shown(*to).min(clip.end())))
                .filter(|(from, to)| *from >= clip.start && from < to),
        );
    }
    lines.sort_unstable();
    lines
}

/// The line a typing sound belongs to: the one starting nearest it, within half a second.
fn line_for(view: &View, lines: &[(i64, i64)], clip: &Clip) -> Option<(i64, i64)> {
    lines
        .iter()
        .copied()
        .filter(|line| (line.0 - clip.start).abs() <= view.frames(0.5))
        .min_by_key(|line| (line.0 - clip.start).abs())
}

/// Typing sounds cut to their line, from its first letter to its last; how many changed (a plan's own pass).
pub fn fit_typing(project: &mut edit_core::Project) -> usize {
    let view = View::new(project);
    let lines = typed_lines(&view);
    let mut fitted: Vec<(String, i64, i64)> = Vec::new();
    for clip in view.clips().filter(|clip| is_audio(clip)) {
        let Some(media) = view.media(clip).filter(|_| TYPING.is(&named(&view, clip))) else {
            continue;
        };
        let Some((from, to)) = line_for(&view, &lines, clip) else {
            continue;
        };
        #[allow(clippy::cast_possible_truncation)]
        let most = ((media.duration * view.fps).floor() as i64).max(1);
        let length = (to - from).min(most);
        let fade = (to - from).min(2);
        if clip.start == from
            && clip.duration == length
            && source_of(clip).is_some_and(|(at, _)| at == 0.0)
            && clip.fade_out == fade
        {
            continue;
        }
        fitted.push((clip.id.clone(), from, length));
    }
    for (id, from, length) in &fitted {
        let Some(clip) = project.clips.iter_mut().find(|clip| clip.id == *id) else {
            continue;
        };
        clip.start = *from;
        clip.duration = *length;
        clip.fade_in = 0;
        clip.fade_out = 2.min(*length);
        if let ClipContent::Audio { source_in, .. } = &mut clip.content {
            *source_in = 0.0;
        }
    }
    fitted.len()
}

/// Typing sounds that start off their line or play on once it's typed.
pub fn typing_off(view: &View) -> Vec<Value> {
    let lines = typed_lines(view);
    let mut issues = Vec::new();
    for clip in view
        .clips()
        .filter(|clip| is_audio(clip) && TYPING.is(&named(view, clip)))
    {
        let Some(line) = line_for(view, &lines, clip) else {
            let under = lines
                .iter()
                .find(|(from, to)| *from < clip.end() && clip.start < *to);
            // Over a coded effect that doesn't say when its lines type (`window.typing`), it isn't known here.
            let coded = view.clips().any(|other| {
                is_video(other)
                    && super::view::shared(other, clip) > 0
                    && view
                        .media(other)
                        .is_some_and(|media| media.effect.is_some() && media.typing.is_empty())
            });
            let mut issue = Map::new();
            issue.insert("kind".to_owned(), json!("typing_sound_off"));
            issue.insert("clip".to_owned(), json!(clip.id));
            issue.insert("start".to_owned(), json!(clip.start));
            match under {
                Some((from, to)) => {
                    issue.insert("line".to_owned(), json!([from, to]));
                    issue.insert("fix".to_owned(), json!(format!("start {from}, duration {}, source_in 0 (its line's first letter to its last)", to - from)));
                }
                None if coded => continue,
                None => {
                    issue.insert("fix".to_owned(), json!("no line types here: delete it, or place it on a line's \"desktop line\" marker"));
                }
            }
            issues.push(Value::Object(issue));
            continue;
        };
        if (clip.start - line.0).abs() > 1 || clip.end() > line.1 + 2 {
            issues.push(json!({ "kind": "typing_sound_off", "clip": clip.id, "start": clip.start, "line": [line.0, line.1], "fix": format!("start {}, duration {}, source_in 0 (from the line's first letter to its last; add_from_library on the line's \"desktop line\" marker does this itself)", line.0, line.1 - line.0) }));
        }
    }
    issues
}

// ------------------------------------------------------------------ silence

/// Sounds that play only a silent stretch of their file (`only`: these clips). Reads waveforms: run off the async threads.
pub fn silent(app: &App, view: &View, only: Option<&[String]>) -> Vec<Value> {
    let per_second = f64::from(crate::media::PEAKS_PER_SECOND);
    let mut read: HashMap<&str, Option<Vec<u8>>> = HashMap::new();
    let mut issues = Vec::new();
    for (clip, media) in placed(view) {
        if only.is_some_and(|ids| !ids.contains(&clip.id)) {
            continue;
        }
        let Some(peaks) = read
            .entry(media.path.as_str())
            .or_insert_with(|| std::fs::read(app.media.paths(&media.path).peaks).ok())
        else {
            continue;
        };
        let (from, to, _) = played(view, clip);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let (first, last) = (
            (from * per_second).floor().max(0.0) as usize,
            ((to * per_second).ceil().max(0.0) as usize).min(peaks.len()),
        );
        let Some(loudest) = peaks
            .get(first..last)
            .and_then(|played| played.iter().max().copied())
        else {
            continue;
        };
        if loudest > SILENT_BYTE {
            continue;
        }
        let loud = |byte: &u8| *byte > SILENT_BYTE;
        #[allow(clippy::cast_precision_loss)]
        let heard = peaks
            .iter()
            .position(loud)
            .zip(peaks.iter().rposition(loud))
            .map(|(start, end)| (start as f64 / per_second, (end + 1) as f64 / per_second));
        let fix = match heard {
            None => format!(
                "{} is silent throughout: use another sound, or delete it",
                media.name
            ),
            Some((start, end)) => format!("it plays {from:.2}–{to:.2} s of {}, silent there; the file is heard from {start:.2} s to {end:.2} s: move source_in into that (update_clip)", media.name),
        };
        issues.push(json!({
            "kind": "sound_silent",
            "clip": clip.id,
            "start": clip.start,
            "from": two(from),
            "to": two(to),
            "peak_db": (loudest > 0).then(|| whole(40.0 * (f64::from(loudest) / 255.0).log10())),
            "heard": heard.map(|(start, end)| json!([start, end])),
            "fix": fix,
        }));
    }
    issues
}

/// What a tool that placed or moved sounds says of those that play only silence; "" when none does.
pub fn silent_note(app: &App, project: &edit_core::Project, ids: &[String]) -> String {
    if ids.is_empty() {
        return String::new();
    }
    silent(app, &View::new(project), Some(ids))
        .iter()
        .map(|issue| {
            let peak = issue
                .get("peak_db")
                .and_then(Value::as_i64)
                .map_or_else(|| "none".to_owned(), |peak| format!("{peak} dBFS"));
            let said = |key: &str| issue.get(key).and_then(Value::as_str).unwrap_or("");
            format!(
                "\nwarning: {} plays nothing (peak {peak}): {}",
                said("clip"),
                said("fix")
            )
        })
        .collect()
}

/// An interrogation's tape rolling (`interrogation-structure`): a riser over the countdown's last seconds, a hit on
/// the tape's first frame, the prologue's music cut there, the countdown running from the date; and its end, held on
/// its last page, never a new picture after it.
pub fn tape(view: &View) -> Vec<Value> {
    pattern!(STARTS_IN, "STARTS IN");
    pattern!(NOT_A_PAGE, r"^(Subtitle|Caption|Countdown)");
    let second = view.frames(1.0);
    let mut issues = Vec::new();
    let counts: Vec<&Clip> = view
        .shown()
        .filter(|clip| is_text(clip) && name(clip) == "Countdown")
        .collect();
    if let (Some(tape), Some(first)) = (
        counts.iter().map(|clip| clip.end()).max(),
        counts.iter().map(|clip| clip.start).min(),
    ) {
        let mut missing: Vec<String> = cut_sounds(view, tape)
            .into_iter()
            .map(|one| {
                if one == "a hit" {
                    "a hit on the tape's first frame".to_owned()
                } else {
                    "a riser building into it".to_owned()
                }
            })
            .collect();
        if let Some(runs_on) = view
            .shown()
            .find(|clip| view.is_music(clip) && clip.start < tape && clip.end() > tape + second / 2)
        {
            missing.push(format!(
                "the prologue's music ({}) cut on the tape's first frame",
                runs_on.id
            ));
        }
        if !missing.is_empty() {
            issues.push(json!({ "kind": "tape_start_unmarked", "at": tape, "missing": missing }));
        }
        let date = view
            .shown()
            .find(|clip| is_text(clip) && name(clip) == "Date" && clip.start < tape)
            .map(|clip| clip.start);
        let off = counts.iter().find(|clip| !STARTS_IN.is(text_of(clip)));
        if date.is_some_and(|date| first > date + second / 2) || off.is_some() {
            let mut issue = json!({
                "kind": "countdown_late",
                "at": first,
                "reads": off.map_or("", |clip| text_of(clip)),
                "fix": "one countdown, \"INTERROGATION STARTS IN\", from the date's first frame (the map coming on) to the tape's first frame",
            });
            if let (Some(date), Some(fields)) = (date, issue.as_object_mut()) {
                fields.insert("date_at".to_owned(), json!(date));
            }
            issues.push(issue);
        }
    }
    let shown: Vec<&Clip> = view
        .shown()
        .filter(|clip| {
            !matches!(
                clip.content,
                ClipContent::Audio { .. } | ClipContent::Adjustment { .. }
            )
        })
        .collect();
    let last = shown.iter().map(|clip| clip.end()).max().unwrap_or(0);
    let page = shown
        .iter()
        .filter(|clip| is_text(clip) && !NOT_A_PAGE.is(name(clip)))
        .map(|clip| clip.end())
        .max()
        .unwrap_or(0);
    if page > 0 && last - page > second / 2 && last - page < 8 * second {
        let after: Vec<&String> = shown
            .iter()
            .filter(|clip| is_video(clip) && clip.start >= page - 1 && clip.start < last)
            .map(|clip| &clip.id)
            .collect();
        if !after.is_empty() {
            issues.push(json!({ "kind": "end_new_picture", "clips": after, "at": page, "fix": "end on the last page held (its picture and words) to the last word, fading out; take the picture after it away" }));
        }
    }
    issues
}
