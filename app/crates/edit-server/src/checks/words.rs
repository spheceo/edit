//! The words on screen: a subtitle held past its cut, moved, coloured or two lines long, a review note left in, a
//! date boxed or glowing, text under a blur or leaving the frame, a line said under black, a courtroom's small text,
//! "actual image" over a window, the channel's word list (a listed word left plain, stars nothing explains), a
//! graphic or text gone before it's read, a File Viewer over a cut, a bodycam's intro run long, the intro's lines
//! left as plain subtitles, too few Windows screens or too little on one (edit_plan.ts, text_frame.ts, subtitles.ts
//! `wordListIssues`, edit_tools.ts).

use crate::patterns::PatternExt as _;
use std::collections::{BTreeMap, HashSet};

use edit_core::{Clip, ClipContent, TextPreset, TextStyle};
use serde_json::{json, Value};

use super::view::{
    float, head, is_subtitle, name, one, opacity_of, pattern, shared, text_of, whole, View,
};
use crate::subtitles::{is_form_of, suggestions, tokens, TimedWord, HOUSE_TERMS, NEGLECT_TERMS};

/// How far past an edge (a share of the frame's height) a text may reach before it's said: its size is an estimate.
const SLACK: f64 = 0.015;
/// A File Viewer holds at least this long (s); an outro's charges screen; any quote.
const VIEWER_HOLD: i64 = 4;
const CHARGES_HOLD: i64 = 5;
const QUOTE_HOLD: f64 = 4.0;
/// A bodycam intro's teasers run at most this long (s).
const LONGEST_INTRO: f64 = 40.0;
/// A Windows screen holds at least this many windows.
const FEWEST_WINDOWS: i64 = 3;

pattern!(FILE_VIEWER, r"(^|· )File Viewer$");
pattern!(ANY_VIEWER, r"Photo Viewer|Video Player|File Viewer");
pattern!(ACTUAL, r"(?i)\bactual (image|footage|photo|video)\b");
pattern!(SIZED_APART, r"^(Subtitle|Caption|Desktop profile)");
pattern!(SCREEN, r"^(.*?)Desktop · ");
pattern!(
    WINDOW,
    r"^(.*?Desktop) · (?:Photo Viewer|Video Player|Notepad)(?: · |$)"
);
pattern!(OWN_DESKTOP, r"(?i)(^|[-_])(desktop|windows)([-_]|$)");
pattern!(
    NOTE_LEFT,
    r"(?i)\[unclear|\[inaudible|\[crosstalk|\[\?\]|\?\?\?|\[unintelligible"
);
pattern!(
    MONTH,
    r"(?i)\b(january|february|march|april|may|june|july|august|september|october|november|december)\b"
);
pattern!(YEAR, r"\b[0-9]{4}\b");
pattern!(JUDGED, r"(?i)^subtitle|^caption|charge|callout|quote");

fn style_of(clip: &Clip) -> Option<&TextStyle> {
    match &clip.content {
        ClipContent::Text { style, .. } => Some(style),
        _ => None,
    }
}

pub fn issues(view: &View, teasers: &[(i64, i64)], outro: Option<(i64, i64)>) -> Vec<Value> {
    let mut issues = past_cut(view);
    issues.extend(as_styled(view));
    issues.extend(under_blur(view));
    issues.extend(off_frame(view));
    issues.extend(under_black(view));
    issues.extend(word_list(view));
    issues.extend(graphics_short(view, outro));
    issues.extend(texts_short(view));
    issues.extend(viewers_over_cuts(view));
    let has = |name: &str| crate::addons::has(view.project, name);
    if has("bodycam-intro") {
        issues.extend(intro_long(view, teasers));
    }
    if has("intro-captions") {
        issues.extend(uncaptioned(view, teasers));
    }
    if has("windows-screens") {
        issues.extend(windows(view));
    }
    issues
}

/// A subtitle up past the cut it's said before: into a cut-in's voice-over, or over the cut into another moment.
fn past_cut(view: &View) -> Vec<Value> {
    let voiceovers: Vec<&Clip> = view
        .clips()
        .filter(|clip| name(clip) == "Voice-over")
        .collect();
    let cut: Vec<&Clip> = view
        .clips()
        .filter(|clip| view.on_base(clip) && clip.is_video())
        .collect();
    let mut issues = Vec::new();
    for clip in view.clips().filter(|clip| is_subtitle(clip)) {
        let into_voiceover = voiceovers.iter().any(|other| shared(clip, other) > 0);
        let under = cut
            .iter()
            .find(|own| own.start <= clip.start && clip.start < own.end());
        let over_cut = under.is_some_and(|own| {
            let Some((source_in, speed)) = own.source_timing().filter(|_| clip.end() > own.end())
            else {
                return false;
            };
            // Carrying on in the same moment (a split, not a cut) is fine.
            let next_in = source_in + view.seconds(own.duration) * speed;
            !cut.iter().any(|next| {
                next.start == own.end()
                    && next.media_id() == own.media_id()
                    && next
                        .source_timing()
                        .is_some_and(|(from, _)| (from - next_in).abs() * view.fps < 2.0)
            })
        });
        if into_voiceover || over_cut {
            let into = if into_voiceover {
                "cut-in"
            } else {
                "next shot"
            };
            issues.push(json!({ "kind": "subtitle_past_cut", "clip": clip.id, "start": clip.start, "into": into }));
        }
    }
    issues
}

/// What a text says and how it's styled: notes left in, a boxed date, small text, labels, colours, place, lines.
fn as_styled(view: &View) -> Vec<Value> {
    let project = view.project;
    let mut issues = Vec::new();
    let courtroom = crate::addons::has(project, "courtroom-text");
    let smallest = crate::addons::setting(project, "courtroom-text", "smallest")
        .and_then(|size| size.as_f64())
        .unwrap_or(60.0);
    let (_, height) = view.frame();
    let viewers: Vec<&Clip> = view
        .shown()
        .filter(|clip| ANY_VIEWER.is(name(clip)))
        .collect();
    let (width, _) = view.frame();
    #[allow(clippy::cast_possible_truncation)]
    let row = f64::from(crate::captions_core::subtitle_row((width as f32, height as f32)).round());
    let mut moved: Vec<&str> = Vec::new();
    for clip in view.clips() {
        let Some(style) = style_of(clip) else {
            continue;
        };
        let text = text_of(clip);
        if NOTE_LEFT.is(text) {
            issues.push(json!({ "kind": "placeholder_text", "clip": clip.id, "start": clip.start, "text": text }));
        }
        if is_subtitle(clip) && project.script.is_some() {
            let at = clip.transform().copied().unwrap_or_default();
            let keyed = |param: &str| {
                clip.keyframes
                    .get(param)
                    .is_some_and(|keys| !keys.is_empty())
            };
            if f64::from(at.x).abs() > 1.0
                || (f64::from(at.y) - row).abs() > 1.0
                || keyed("x")
                || keyed("y")
            {
                moved.push(&clip.id);
            }
        }
        if style.label.is_none()
            && !is_subtitle(clip)
            && !name(clip).starts_with("Caption")
            && text.chars().count() <= 32
            && MONTH.is(text)
            && YEAR.is(text)
        {
            let boxed = style
                .background
                .as_ref()
                .is_some_and(|background| background.opacity > 0.0);
            let glow = style.glow.enabled;
            if boxed || glow {
                issues.push(json!({ "kind": "date_style", "clip": clip.id, "start": clip.start, "boxed": boxed, "glow": glow, "fix": "a date is white text with a drop shadow only: take its box and glow off" }));
            }
        }
        if is_subtitle(clip) {
            let lines = crate::house_rules::lines_of(clip).len();
            if lines > 1 {
                issues.push(json!({ "kind": "subtitle_two_lines", "clip": clip.id, "start": clip.start, "text": text, "lines": lines, "fix": "split it into one-line cues at a natural break (any edit to its text splits it itself), or shorten it" }));
            }
        }
        if !view.visible(clip) {
            continue;
        }
        if courtroom && !view.on_subtitles(clip) && !SIZED_APART.is(name(clip)) {
            let size = f64::from(style.size) / (height / 1080.0);
            if size < smallest {
                issues.push(json!({ "kind": "small_text", "clip": clip.id, "start": clip.start, "size": whole(size), "at_least": smallest, "text": head(text, 40), "fix": format!("make the text at least {smallest} px at 1080p after its scale, or remove it if it isn't meant to be read") }));
            }
        }
        if ACTUAL.is(text) {
            if let Some(over) = viewers.iter().find(|window| shared(window, clip) > 0) {
                issues.push(json!({ "kind": "actual_label_in_window", "clip": clip.id, "start": clip.start, "text": head(text, 40), "window": over.name, "fix": "delete it: the label is only for a picture filling the screen" }));
            }
        }
        // Who says a line is its label's colour; a courtroom's, with no label, never change by speaker.
        if is_subtitle(clip) && (style.label.is_some() || courtroom) {
            let [r, g, b, _] = style.color.0;
            if r.min(g).min(b) < 0.95 {
                issues.push(json!({ "kind": "subtitle_coloured", "clip": clip.id, "start": clip.start, "text": head(text, 40), "fix": "update_clips on the subtitles track: style.color [1,1,1,1]" }));
            }
        }
    }
    if !moved.is_empty() {
        let shown: Vec<&&str> = moved.iter().take(12).collect();
        issues.push(json!({ "kind": "subtitle_moved", "count": moved.len(), "clips": shown, "fix": "place_subtitles puts them all back at the bottom middle (the rest of the video's subtitles never move)" }));
    }
    issues
}

/// Words with a blur on a track above them while they're up, wherever the blur's box is.
fn under_blur(view: &View) -> Vec<Value> {
    let blurs: Vec<(&Clip, i64)> = view
        .shown()
        .filter(|clip| {
            matches!(&clip.content, ClipContent::Adjustment { blur, .. } if blur.radius > 0.0)
                && opacity_of(clip) > 0.0
        })
        .map(|clip| (clip, view.level(clip)))
        .collect();
    view.shown()
        .filter(|clip| clip.is_text())
        .filter_map(|clip| {
            let own = view.level(clip);
            let (over, _) = blurs
                .iter()
                .find(|(blur, level)| *level > own && shared(blur, clip) > 0)?;
            Some(json!({ "kind": "text_under_blur", "clip": clip.id, "blur": over.id, "start": clip.start.max(over.start) }))
        })
        .collect()
}

/// A text whose box crosses the frame's edge somewhere in its life: as it rises in, turns, or is moved by its keys.
/// One that moves with a picture is the engine's to place and is left out.
fn off_frame(view: &View) -> Vec<Value> {
    let (width, height) = view.frame();
    let mut issues = Vec::new();
    for clip in view.shown() {
        let ClipContent::Text {
            text,
            style,
            animation,
            opacity,
            transform,
            ..
        } = &clip.content
        else {
            continue;
        };
        if clip.parent.is_some() || text.trim().is_empty() || *opacity <= 0.0 {
            continue;
        }
        let size = crate::captions_core::caption_size(text, style);
        let mut frames: Vec<i64> = (0..clip.duration.min(90)).step_by(3).collect();
        frames.push(clip.duration - 1);
        #[allow(clippy::cast_possible_truncation)]
        frames.extend(
            clip.keyframes
                .values()
                .flatten()
                .map(|key| key.frame.round() as i64)
                .filter(|frame| *frame >= 0 && *frame < clip.duration),
        );
        frames.sort_unstable();
        frames.dedup();
        let mut worst: Option<(i64, &str, f64)> = None;
        for frame in frames {
            let (x, mut y, scale) = View::framing(clip, frame);
            #[allow(clippy::cast_precision_loss)]
            let turn = View::keyed(clip, "rotation", frame as f32, transform.rotation).to_radians();
            if animation.preset == TextPreset::Rise {
                let through =
                    (float(frame) / f64::from(animation.duration.max(1.0))).clamp(0.0, 1.0);
                y += (1.0 - through).powi(3) * f64::from(style.size) * 0.35 * scale;
            }
            let (w, h) = (f64::from(size.0) * scale, f64::from(size.1) * scale);
            let half_w = ((w * turn.cos()).abs() + (h * turn.sin()).abs()) / 2.0;
            let half_h = ((w * turn.sin()).abs() + (h * turn.cos()).abs()) / 2.0;
            for (edge, by) in [
                ("left", half_w - x - width / 2.0),
                ("right", x + half_w - width / 2.0),
                ("top", half_h - y - height / 2.0),
                ("bottom", y + half_h - height / 2.0),
            ] {
                if by > height * SLACK && worst.is_none_or(|(_, _, most)| by > most) {
                    worst = Some((frame, edge, by));
                }
            }
        }
        let Some((frame, edge, by)) = worst else {
            continue;
        };
        let px = whole(by);
        let when = if frame == 0 {
            "as it comes in".to_owned()
        } else {
            format!("{frame} frames in")
        };
        issues.push(json!({
            "kind": "text_off_frame",
            "clip": clip.id,
            "start": clip.start,
            "at": clip.start + frame,
            "edge": edge,
            "px": px,
            "text": head(text, 40),
            "fix": format!("it reaches {px} px past the {edge} edge {when}: move it in (x/y, or its keys) so every frame of its motion stays inside the frame, or shorten it"),
        }));
    }
    issues
}

/// A line subtitled while an opaque black covers the picture: the black is silent.
fn under_black(view: &View) -> Vec<Value> {
    let mut issues = Vec::new();
    let lines: Vec<&Clip> = view
        .shown()
        .filter(|clip| clip.is_text() && (is_subtitle(clip) || view.on_subtitles(clip)))
        .collect();
    for black in view.shown() {
        let ClipContent::Solid { fill, .. } = &black.content else {
            continue;
        };
        let [r, g, b, a] = fill.0;
        if opacity_of(black) < 0.95
            || black.keyframes.contains_key("opacity")
            || r.max(g).max(b) > 0.05
            || a < 0.95
            || black.duration < 10
        {
            continue;
        }
        for line in lines.iter().filter(|line| shared(black, line) >= 6) {
            issues.push(json!({ "kind": "line_under_black", "clip": black.id, "subtitle": line.id, "start": black.start.max(line.start), "end": black.end().min(line.end()), "text": head(text_of(line), 40), "fix": "the black is silent: play the line in picture before it (or end it before the black)" }));
        }
    }
    issues
}

// -------------------------------------------------------------- the word list

/// What can stand behind a starred word: every form of each listed word, the set stars of the ones that have them,
/// and the words that start with one ("chokeslamming").
#[derive(Default)]
struct Stars {
    words: HashSet<Vec<char>>,
    set: HashSet<Vec<char>>,
    starts: Vec<Vec<char>>,
}

/// A word as its stars are compared: lower case, letters, digits and stars.
fn star_key(word: &str) -> Vec<char> {
    word.to_lowercase()
        .chars()
        .filter(|one| one.is_alphanumeric() || *one == '*')
        .collect()
}

fn agree(a: &[char], b: &[char]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(a, b)| *a == '*' || *b == '*' || a == b)
}

impl Stars {
    fn of<'a>(entries: impl Iterator<Item = &'a str>) -> Self {
        let mut out = Self::default();
        for entry in entries {
            let mut parts = entry.split('=').map(str::trim);
            for part in tokens(parts.next().unwrap_or_default()) {
                let mut stems = vec![part.clone(), part.trim_end_matches('e').to_owned()];
                if let Some(last) = part.chars().last() {
                    stems.push(format!("{part}{last}"));
                }
                for stem in stems {
                    for end in ["", "s", "es", "ed", "ing", "in", "er", "ers", "en", "ive"] {
                        let form = format!("{stem}{end}");
                        if is_form_of(&form, &part) {
                            out.words.insert(form.chars().collect());
                        }
                    }
                }
                for end in ["slam", "hold"] {
                    let start = format!("{part}{end}");
                    if is_form_of(&start, &part) {
                        out.starts.push(start.chars().collect());
                    }
                }
            }
            for word in parts.next().unwrap_or_default().split_whitespace() {
                out.set.insert(star_key(word));
            }
        }
        out
    }

    fn explain(&self, word: &str) -> bool {
        let key = star_key(word);
        key.is_empty()
            || self.set.iter().any(|set| agree(&key, set))
            || self.words.iter().any(|form| agree(&key, form))
            || self.starts.iter().any(|start| {
                key.get(..start.len())
                    .is_some_and(|head| agree(head, start))
            })
    }
}

/// The video's own title on screen: never starred.
fn is_title(title: &str, text: &str) -> bool {
    let bare = |text: &str| tokens(text).join(" ");
    let (whole, shown) = (bare(title), bare(text));
    let (all, some) = (whole.chars().count(), shown.chars().count());
    #[allow(clippy::cast_precision_loss)]
    let most = some as f64 >= all as f64 * 0.7;
    all >= 12 && some > 0 && (shown.contains(&whole) || (whole.contains(&shown) && most))
}

/// A listed word left plain, and stars no list explains, or so many nothing is left to read. Words kept unmuted on
/// purpose (a "not muted" marker where they're said) stay plain; a neglect case's words explain stars but are never
/// asked for, as whether a case is one isn't known here.
fn word_list(view: &View) -> Vec<Value> {
    let channel = crate::subtitles::starred_words(view.project);
    let own = || {
        HOUSE_TERMS
            .iter()
            .copied()
            .chain(channel.iter().map(String::as_str))
    };
    let listed = Stars::of(own());
    let neglect = Stars::of(NEGLECT_TERMS.iter().copied());
    // Where a word was kept heard: its term and when (frames).
    let mut kept: Vec<(String, f64)> = Vec::new();
    for clip in view.clips().filter(|clip| view.heard(clip)) {
        let (Some((source_in, speed)), Some(media)) = (clip.source_timing(), view.source(clip))
        else {
            continue;
        };
        for marker in &media.markers {
            if marker.name == crate::subtitles::NOT_MUTED && clip.is_audio() {
                let at = float(clip.start) + (marker.time - source_in) / speed * view.fps;
                kept.push((tokens(&marker.note).join(" "), at));
            }
        }
    }
    let mut issues = Vec::new();
    for clip in view.shown().filter(|clip| clip.is_text()) {
        let text = text_of(clip);
        if is_title(&view.project.name, text) {
            continue;
        }
        let words: Vec<TimedWord> = text
            .split_whitespace()
            .zip(0..)
            .map(|(word, at)| TimedWord {
                text: word.to_owned(),
                start_ms: f64::from(at) * 100.0,
                end_ms: f64::from(at) * 100.0 + 50.0,
                speaker: None,
            })
            .collect();
        let near = view.fps * 0.5;
        let missed = suggestions(&words, false, f64::MIN, f64::MAX, &channel)
            .into_iter()
            .find(|found| {
                let key = tokens(&found.term).join(" ");
                !kept.iter().any(|(term, at)| {
                    *at >= float(clip.start) - near
                        && *at <= float(clip.end()) + near
                        && (key == *term || is_form_of(&key, term) || is_form_of(term, &key))
                })
            });
        if let Some(missed) = missed {
            issues.push(json!({ "kind": "word_unstarred", "clip": clip.id, "start": clip.start, "word": missed.term, "text": head(text, 80), "fix": format!("star {:?} here, as the channel's word list says", missed.term) }));
        }
        if !JUDGED.is(name(clip)) || !text.contains('*') {
            continue;
        }
        let starred: Vec<&str> = words
            .iter()
            .map(|word| word.text.as_str())
            .filter(|word| word.contains('*'))
            .collect();
        let unexplained = starred
            .iter()
            .find(|word| !listed.explain(word) && !neglect.explain(word));
        if let Some(word) = unexplained {
            issues.push(json!({ "kind": "caption_overstarred", "clip": clip.id, "start": clip.start, "word": word, "text": head(text, 80), "fix": format!("{word:?} is not on the channel's word list: write it plainly, or add the word to the list if the channel stars it") }));
        } else if words.len() >= 2 {
            let counted = starred.iter().filter(|word| listed.explain(word)).count();
            if counted * 2 >= words.len() {
                issues.push(json!({ "kind": "caption_overstarred", "clip": clip.id, "start": clip.start, "text": head(text, 80), "fix": "most of this line is stars, so nothing is left to read: keep ordinary words plain" }));
            }
        }
    }
    issues
}

// ------------------------------------------------------------ gone too soon

/// A File Viewer under four seconds, a charges screen in the outro (its only texts) under five.
fn graphics_short(view: &View, outro: Option<(i64, i64)>) -> Vec<Value> {
    let mut issues: Vec<Value> = view
        .clips()
        .filter(|clip| {
            clip.is_video()
                && FILE_VIEWER.is(name(clip))
                && clip.duration < view.frames(float(VIEWER_HOLD))
        })
        .map(|clip| json!({ "kind": "graphic_short", "clip": clip.id, "start": clip.start, "seconds": one(view.seconds(clip.duration)), "at_least": VIEWER_HOLD, "fix": format!("hold the File Viewer (its frame, photo and name) at least {VIEWER_HOLD} s over one shot") }))
        .collect();
    let Some((from, to)) = outro else {
        return issues;
    };
    let mut texts: Vec<(i64, i64)> = view
        .clips()
        .filter(|clip| {
            clip.is_text()
                && !view.on_subtitles(clip)
                && !is_subtitle(clip)
                && clip.start < to
                && clip.end() > from
        })
        .map(|clip| (clip.start, clip.end()))
        .collect();
    texts.sort_unstable();
    // A screen is the texts up together; a crossfade into the next isn't together.
    let mut screens: Vec<(i64, i64)> = Vec::new();
    for (start, end) in texts {
        match screens.last_mut() {
            Some(last) if start < last.1 - view.frames(0.5) => last.1 = last.1.max(end),
            _ => screens.push((start, end)),
        }
    }
    issues.extend(screens.into_iter().filter(|(start, end)| end - start < view.frames(float(CHARGES_HOLD))).map(
        |(start, end)| json!({ "kind": "graphic_short", "start": start, "end": end, "seconds": one(view.seconds(end - start)), "at_least": CHARGES_HOLD, "fix": format!("hold each person's charges at least {CHARGES_HOLD} s while the voice-over talks about them: lengthen this screen (its picture too), moving the next one later, never shortening another below {CHARGES_HOLD} s") }),
    ));
    issues
}

/// A red quote or a big line gone before it's read (a second and a half, then three words a second, never under
/// four), or with the shot under it changing.
fn texts_short(view: &View) -> Vec<Value> {
    let under: Vec<(&Clip, i64)> = view
        .clips()
        .filter(|clip| clip.is_video() && (view.on_base(clip) || name(clip).contains("B-roll")))
        .map(|clip| (clip, view.level(clip)))
        .collect();
    let mut issues = Vec::new();
    for clip in view
        .shown()
        .filter(|clip| clip.is_text() && !view.on_subtitles(clip))
    {
        let words = text_of(clip).split_whitespace().count();
        if !(name(clip) == "Red quote" || (name(clip).is_empty() && words >= 4)) {
            continue;
        }
        let seconds = view.seconds(clip.duration);
        #[allow(clippy::cast_precision_loss)]
        let needs = QUOTE_HOLD.max(1.5 + words as f64 / 3.0);
        let own = view.level(clip);
        let cut = under.iter().find(|(other, level)| {
            *level < own && other.start > clip.start + 5 && other.start < clip.end() - 5
        });
        let short = seconds < needs - 0.05;
        if !short && cut.is_none() {
            continue;
        }
        let needs = one(needs);
        let mut issue = json!({
            "kind": "text_short",
            "clip": clip.id,
            "start": clip.start,
            "seconds": one(seconds),
            "words": words,
            "at_least": needs,
            "fix": format!(
                "{}remove it if it only repeats what's heard and emphasises nothing; else {} over ONE shot, the shot under it lengthened with it (no B-roll cut under the words), moving what follows later",
                if short { format!("{words} words need {needs} s on screen: ") } else { String::new() },
                if short { "hold it that long" } else { "keep it" },
            ),
        });
        if let (Some((cut, _)), Some(fields)) = (cut, issue.as_object_mut()) {
            fields.insert("cut_under".into(), json!(cut.start));
        }
        issues.push(issue);
    }
    issues
}

/// A File Viewer sits over one shot.
fn viewers_over_cuts(view: &View) -> Vec<Value> {
    view.clips()
        .filter(|clip| clip.is_video() && FILE_VIEWER.is(name(clip)))
        .filter_map(|clip| {
            let cut = crate::house_rules::first_cut(view.project, clip)?;
            Some(json!({ "kind": "viewer_over_cut", "clip": clip.id, "start": clip.start, "cut": cut, "fix": "one shot under the whole File Viewer: lengthen the shot it opens on to its end (deleting or moving the shots after it), or start the viewer after the cut" }))
        })
        .collect()
}

// ----------------------------------------------------------------- the intro

/// A bodycam's teasers past forty seconds (an edit cut from a script plays them as written).
fn intro_long(view: &View, teasers: &[(i64, i64)]) -> Option<Value> {
    let start = teasers.iter().map(|teaser| teaser.0).min()?;
    let end = teasers.iter().map(|teaser| teaser.1).max()?;
    let seconds = view.seconds(teasers.iter().map(|(from, to)| to - from).sum());
    if super::speech::scripted(view) || seconds <= LONGEST_INTRO {
        return None;
    }
    Some(
        json!({ "kind": "intro_long", "start": start, "end": end, "teaser_seconds": whole(seconds), "at_most": LONGEST_INTRO, "fix": "keep ~30 s of the strongest emotional moments, mostly the suspect, ending on the arrest: cut calm lines, small talk and third parties from the teasers (remove_time)" }),
    )
}

/// Teasers subtitled plainly instead of as the speakers' captions.
fn uncaptioned(view: &View, teasers: &[(i64, i64)]) -> Vec<Value> {
    teasers
        .iter()
        .filter_map(|(start, end)| {
            let inside: Vec<&Clip> = view
                .clips()
                .filter(|clip| clip.is_text() && clip.start >= *start && clip.start < *end)
                .collect();
            let plain = inside
                .iter()
                .filter(|clip| name(clip).starts_with("Subtitle ·"))
                .count();
            let captioned = inside.iter().any(|clip| {
                name(clip).starts_with("Caption ·") || name(clip) == "Subtitle (teaser)"
            });
            (plain > 0 && !captioned).then(|| json!({ "kind": "intro_uncaptioned", "start": start, "end": end, "lines": plain, "fix": "caption_speakers over the intro (start and end in seconds): the teasers' lines as the speakers' captions, as every intro has them" }))
        })
        .collect()
}

/// Too few Windows screens for the cut-ins there are, and a screen with fewer than three windows on it.
fn windows(view: &View) -> Vec<Value> {
    let project = view.project;
    let setting = |key: &str, default: i64| {
        crate::addons::setting(project, "windows-screens", key)
            .and_then(|value| value.as_i64())
            .unwrap_or(default)
    };
    let cut_ins = i64::try_from(view.cut_ins()).unwrap_or(0);
    let wanted = (cut_ins / setting("every", 6).max(1)).max(setting("least", 0));
    let named: HashSet<&str> = view
        .clips()
        .filter_map(|clip| SCREEN.group(name(clip)))
        .collect();
    // On a channel a screen is the library's desktop effect, or the agent's own.
    let drawn = view
        .clips()
        .filter(|clip| {
            crate::mcp::tools::shots::shows(project, clip, &["windows-desktop"])
                || view
                    .media(clip)
                    .filter(|_| clip.is_video())
                    .and_then(|media| media.effect_from.as_deref().or(media.effect.as_deref()))
                    .is_some_and(|effect| OWN_DESKTOP.is(effect))
        })
        .count();
    let screens = i64::try_from(named.len() + drawn).unwrap_or(i64::MAX);
    let mut issues = Vec::new();
    if screens < wanted {
        issues.push(json!({ "kind": "windows_underused", "screens": screens, "at_least": wanted, "cut_ins": cut_ins, "fix": "make a cut-in whose narration lists findings or several people a Windows screen (v1-windows-desktop over it): Photo Viewers of who and what's named, a Notepad of the facts" }));
    }
    let mut sparse: BTreeMap<&str, (i64, i64)> = BTreeMap::new();
    for clip in view.clips() {
        if let Some(screen) = WINDOW.group(name(clip)) {
            let at = sparse.entry(screen).or_insert((clip.start, 0));
            *at = (at.0.min(clip.start), at.1 + 1);
        }
    }
    issues.extend(sparse.into_iter().filter(|(_, (_, count))| *count < FEWEST_WINDOWS).map(
        |(screen, (start, count))| json!({ "kind": "desktop_sparse", "desktop": screen, "start": start, "windows": count, "at_least": FEWEST_WINDOWS, "fix": "add windows that pop up as the narration names them: Photo Viewers of who and what's named, Video Players of the footage it describes" }),
    ));
    issues
}

/// Effects on the timeline whose code names a font they haven't: they're drawn in a stand-in.
pub fn fonts_missing(app: &crate::App, view: &View) -> Vec<Value> {
    let mut shown: BTreeMap<&str, (i64, i64)> = BTreeMap::new();
    for clip in view.shown() {
        if let Some(effect) = view.media(clip).and_then(|media| media.effect.as_deref()) {
            let span = shown.entry(effect).or_insert((clip.start, clip.end()));
            *span = (span.0.min(clip.start), span.1.max(clip.end()));
        }
    }
    shown
        .into_iter()
        .filter_map(|(effect, (start, end))| {
            let missing = app.effects.fonts_missing(&app.store, &view.project.id, effect);
            if missing.is_empty() {
                return None;
            }
            let named: Vec<String> = missing.iter().map(|family| format!("{family:?}")).collect();
            Some(json!({ "kind": "effect_font_missing", "effect": effect, "start": start, "end": end, "fonts": missing, "fix": format!("{effect} names {}, which it hasn't, so it's drawn in a stand-in: fetch_font the closest family on Google Fonts by its exact name (search_web), or use one of Edit's faces, and name that in its code", named.join(", ")) }))
        })
        .collect()
}
