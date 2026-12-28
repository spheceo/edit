//! How loud things are against the narration (footage_levels.ts `issues`), each stretch as measured in the background:
//! - `footage_quiet`, `footage_loud`: the footage's speech (first word to last, by its transcript) more than `OFF` LU
//!   under or over the voice-overs. A stray clip is a moment; three, or ten seconds of them, is the mix.
//! - `music_loud`: music less than `MUSIC_CLOSEST` LU under the narration it plays beneath.
//! - `sfx_loud`: a whoosh, hit or typing not at least `SFX_CLOSEST` LU under it.
//! - `music_mood` (interrogation-music): a drone, pulsing or high-pace bed under an interrogation's narration.

use crate::patterns::PatternExt as _;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use edit_core::{Clip, ClipContent, LibraryKind, Media, MediaKind, Project};
use parking_lot::Mutex;
use serde_json::{json, Value};

use super::sounds::{is_moment, is_typing, named};
use super::view::{float, one, pattern, shared, whole, View};
use crate::mcp::tools::footage::{is_voiceover, Footage, Stretch};

pub const OFF: f64 = 6.0;
pub const MUSIC_UNDER: f64 = 20.0;
const MUSIC_CLOSEST: f64 = 16.0;
const SFX_UNDER: f64 = 5.0;
const SFX_CLOSEST: f64 = 2.0;

pattern!(WRONG_MOOD, r"(?i)drones|pulsing|high-pace");

/// A stretch's loudness: measured (`None`: silent there, or nothing in it), or not yet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Level {
    Known(Option<f64>),
    Waiting,
}

type Key = (PathBuf, i64, i64);

/// The loudness measured so far, of each stretch asked about.
static HEARD: LazyLock<Mutex<HashMap<Key, Option<f64>>>> = LazyLock::new(Mutex::default);
/// Forgotten past this many (an hour's edit has a few thousand).
const MOST: usize = 50_000;

fn key(stretch: &Stretch) -> Key {
    (
        stretch.path.clone(),
        whole(stretch.from * 1000.0),
        whole(stretch.seconds * 1000.0),
    )
}

pub(crate) fn measured(stretch: &Stretch) -> Level {
    HEARD
        .lock()
        .get(&key(stretch))
        .map_or(Level::Waiting, |level| Level::Known(*level))
}

/// Starts measuring `wanted`, a file at a time; how many of them are on their way.
pub(crate) fn measure(project: &Project, wanted: Vec<Stretch>) -> usize {
    let mut files: BTreeMap<PathBuf, Vec<Stretch>> = BTreeMap::new();
    for stretch in wanted {
        let file = files.entry(stretch.path.clone()).or_default();
        if !file.iter().any(|one| key(one) == key(&stretch)) {
            file.push(stretch);
        }
    }
    let mut waiting = 0;
    for (path, stretches) in files {
        let media = project
            .media
            .iter()
            .find(|media| Path::new(&media.path) == path);
        let Some(media) = media.filter(|media| super::reading::readable(media)) else {
            continue;
        };
        let count = stretches.len();
        let started =
            super::reading::start(format!("levels/{}", media.path), &media.name, move || {
                edit_engine::loudness::blocks(&path)?;
                for stretch in &stretches {
                    let lufs = crate::mcp::tools::footage::levels(
                        &stretch.path,
                        stretch.from,
                        stretch.seconds,
                    );
                    let mut heard = HEARD.lock();
                    if heard.len() >= MOST {
                        heard.clear();
                    }
                    heard.insert(key(stretch), lufs.ok().map(|(lufs, _)| lufs));
                }
                Ok(())
            });
        waiting += if started { count } else { 0 };
    }
    waiting
}

fn volume(clip: &Clip) -> f64 {
    match &clip.content {
        ClipContent::Audio { volume_db, .. } => f64::from(*volume_db),
        _ => 0.0,
    }
}

/// The source `clip` plays over timeline frames [from, to).
fn stretch(view: &View, clip: &Clip, media: &Media, (from, to): (i64, i64)) -> Stretch {
    let (source_in, speed) = clip.source_timing().unwrap_or((0.0, 1.0));
    Stretch {
        path: PathBuf::from(&media.path),
        from: source_in + view.seconds(from - clip.start) * speed,
        seconds: view.seconds(to - from) * speed,
    }
}

/// The issues, and the stretches that have to be measured for the rest.
pub(crate) fn issues(
    view: &View,
    footage: &[Footage],
    level: impl Fn(&Stretch) -> Level,
    category: impl Fn(&str) -> Option<String>,
) -> (Vec<Value>, Vec<Stretch>) {
    let mut wanted: Vec<Stretch> = Vec::new();
    let mut heard = |stretch: Stretch| match level(&stretch) {
        Level::Known(lufs) => lufs,
        Level::Waiting => {
            wanted.push(stretch);
            None
        }
    };
    let narration: Vec<&Clip> = view
        .clips()
        .filter(|clip| view.heard(clip) && is_voiceover(view.project, clip))
        .collect();
    let (mut energy, mut seconds) = (0.0, 0.0);
    for clip in &narration {
        let Some(media) = view.media(clip).filter(|media| !media.is_sound_effect()) else {
            continue;
        };
        let length = view.seconds(clip.duration);
        if let Some(lufs) = heard(stretch(view, clip, media, (clip.start, clip.end()))) {
            energy += length * 10_f64.powf((lufs + volume(clip)) / 10.0);
            seconds += length;
        }
    }
    let narrated = (seconds > 0.0).then(|| 10.0 * (energy / seconds).log10());
    let mut off: Vec<(&Clip, f64)> = Vec::new();
    for own in footage {
        let lufs = own.speech.clone().and_then(&mut heard);
        if let Some((lufs, narrated)) = lufs.zip(narrated) {
            off.push((&own.clip, lufs + volume(&own.clip) - narrated));
        }
    }
    let mut issues = Vec::new();
    for (kind, picked) in [
        (
            "footage_quiet",
            off.iter().filter(|one| one.1 < -OFF).collect::<Vec<_>>(),
        ),
        (
            "footage_loud",
            off.iter().filter(|one| one.1 > OFF).collect(),
        ),
    ] {
        let seconds = view.seconds(picked.iter().map(|(clip, _)| clip.duration).sum());
        let Some((first, _)) = picked.first() else {
            continue;
        };
        if picked.len() < 3 && seconds < 10.0 {
            continue;
        }
        let mut by: Vec<f64> = picked.iter().map(|(_, by)| *by).collect();
        by.sort_by(f64::total_cmp);
        issues.push(json!({
            "kind": kind, "start": first.start, "clips": picked.len(), "seconds": whole(seconds),
            "typical_lu_from_voiceover": by.get(by.len() / 2).map(|by| one(*by)), "first": first.id, "fix": "level_footage",
        }));
    }
    for clip in view
        .clips()
        .filter(|clip| clip.is_audio() && view.heard(clip) && !is_voiceover(view.project, clip))
    {
        let (Some(media), Some(source)) = (view.media(clip), view.source(clip)) else {
            continue;
        };
        if media.kind != MediaKind::Audio || source.kind == MediaKind::Video {
            continue;
        }
        let library =
            media.library == Some(LibraryKind::Music) || media.path.contains("/library/music/");
        if library || media.duration >= 45.0 {
            issues.extend(music(view, clip, media, &narration, narrated, &mut heard));
            let lasting = narration
                .iter()
                .any(|over| float(shared(clip, over)) >= 2.0 * view.fps);
            let mood = category(&media.path).filter(|one| WRONG_MOOD.is(one) && lasting);
            if let Some(category) = mood {
                issues.push(json!({
                    "kind": "music_mood", "clip": clip.id, "at": clip.start, "category": category,
                    "fix": "under an interrogation's narration: Investigative (evidence, timelines, background), Low tones (regular narration), Building tension (the build-up before a turn) or Revelation (the reveal)",
                }));
            }
        } else {
            issues.extend(effect(view, clip, media, narrated, &mut heard));
        }
    }
    (issues, wanted)
}

/// Music too close under the first narration it plays beneath for two seconds or more.
fn music(
    view: &View,
    clip: &Clip,
    media: &Media,
    narration: &[&Clip],
    narrated: Option<f64>,
    heard: &mut impl FnMut(Stretch) -> Option<f64>,
) -> Option<Value> {
    for over in narration {
        let (from, to) = (clip.start.max(over.start), clip.end().min(over.end()));
        if float(to - from) < 2.0 * view.fps {
            continue;
        }
        let lufs = heard(stretch(view, clip, media, (from, to)));
        let Some((lufs, narrated)) = lufs.zip(narrated) else {
            continue;
        };
        let under = narrated - (lufs + volume(clip));
        if under < MUSIC_CLOSEST {
            let to = one(volume(clip) - (MUSIC_UNDER - under));
            return Some(json!({
                "kind": "music_loud", "clip": clip.id, "at": from, "lu_under_voiceover": one(under),
                "fix": format!("volume_db {to} (~{MUSIC_UNDER} LU under the narration)"),
            }));
        }
    }
    None
}

fn effect(
    view: &View,
    clip: &Clip,
    media: &Media,
    narrated: Option<f64>,
    heard: &mut impl FnMut(Stretch) -> Option<f64>,
) -> Option<Value> {
    let named = named(view, clip);
    if volume(clip) <= -40.0 || !(is_moment(&named) || is_typing(&named)) {
        return None;
    }
    let mut played = stretch(view, clip, media, (clip.start, clip.end()));
    played.seconds = played.seconds.min((media.duration - played.from).max(0.1));
    let over = heard(played)? + volume(clip) - narrated?;
    (over > -SFX_CLOSEST).then(|| {
        let to = one(volume(clip) - over - SFX_UNDER);
        json!({
            "kind": "sfx_loud", "clip": clip.id, "at": clip.start, "lu_over_narration": one(over),
            "fix": format!("volume_db {to} (~{SFX_UNDER} LU under the narration; add_from_library's under_speech does it when placing)"),
        })
    })
}
