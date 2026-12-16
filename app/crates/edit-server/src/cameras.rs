//! Bodycams (cameras.ts): which camera each moment of a file was filmed on, read off the ID the camera burns into its
//! picture ("AXON BODY 4 D01A2379M"), and the voices split by it. A bodycam's wearer is one officer, never seen, and
//! the closest voice; two partners' cameras cut together sound alike, and were heard as one voice: on one video the
//! partner's 2,066 words were all labelled McCall. Split by camera, naming (speakers.rs) sees two voices, the one that
//! says "I'm Officer McCall" on his own camera and the one that says "McCall did" on the other.
//!
//! The IDs are read by Claude from strips of the picture's top and bottom edges every few seconds, tiled onto a few
//! sheets, asked at once. The strips come from keyframes only: an ID stays put between them, and an encoder puts one
//! on each cut, where cameras change (a 25-minute video's took 101 s decoding every frame, 8 s this way). Read once
//! Scribe's words are in (transcribe.rs) and again after new voices (voices.rs); nothing here ever fails a transcript.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};

use crate::ask_claude::{ask_json, Question, OPUS};
use crate::transcribe::Transcript;
use crate::{diag, App};

/// Seconds between frames read (more on a long file: at most `MOST` frames).
const EVERY: f64 = 5.0;
const MOST: f64 = 720.0;
/// Frames on one sheet (4 across).
const PER_SHEET: usize = 120;
/// A camera read on fewer frames than this is a misreading.
const LEAST_FRAMES: usize = 3;
/// A voice is split only where it says this many words on a camera.
const LEAST_WORDS: usize = 20;
/// How long cutting the strips, and one sheet's question, may take.
const STRIPS_LIMIT: Duration = Duration::from_secs(20 * 60);
const ASK_LIMIT: Duration = Duration::from_secs(5 * 60);

/// The camera (its ID) at each read frame, one every `step` seconds; "" where none shows.
#[derive(Debug, PartialEq)]
pub struct Reading {
    pub step: f64,
    pub ids: Vec<String>,
}

/// Splits `transcript`'s voices by bodycam when its file shows more than one camera: a voice with `LEAST_WORDS` words
/// on two cameras keeps its number on the camera it says most on and takes a new one on each other; every voice's
/// camera is written to `transcript.cameras`.
pub async fn split(app: &App, source: &str, transcript: &mut Transcript) {
    if transcript.words.iter().any(|word| word.speaker.is_some()) {
        if let Some(reading) = read(app, source).await {
            apply(transcript, &reading);
        }
    }
}

/// The cameras `source` shows; None for a file with no picture, one too short, or when they can't be read (logged).
pub async fn read(app: &App, source: &str) -> Option<Reading> {
    let path = source.to_owned();
    let probe = tokio::task::spawn_blocking(move || edit_engine::media::probe(Path::new(&path)));
    let probe = probe.await.ok()?.ok()?;
    let seconds = probe.duration;
    if probe.width == 0 || !seconds.is_finite() || seconds < EVERY * LEAST_FRAMES as f64 * 2.0 {
        return None;
    }
    match read_sheets(app, source, seconds).await {
        Ok(reading) => Some(reading),
        Err(error) => {
            let said = format!("{source}: reading its bodycams: {error}; its voices stay as heard");
            diag::warn("media", &said);
            None
        }
    }
}

async fn read_sheets(app: &App, source: &str, seconds: f64) -> Result<Reading, String> {
    let step = EVERY.max(seconds / MOST);
    let folder = crate::effects::Scratch::new(&app.store.cache_dir(), "cameras-")
        .map_err(|error| error.to_string())?;
    // Each frame's top and bottom eighth stacked, 480 wide: an overlay's ID reads at that size.
    let filter = format!(
        "fps=1/{step:.3},split[a][b];[a]crop=iw:ih/8:0:0[top];[b]crop=iw:ih/8:0:ih*7/8[bottom];[top][bottom]vstack,scale=480:-2,pad=iw+4:ih+4:2:2:red,tile=4x{}",
        PER_SHEET / 4
    );
    let ffmpeg = crate::config::tool("ffmpeg");
    let sheet = |name: &str| folder.path().join(name).to_string_lossy().into_owned();
    let mut argv = vec![ffmpeg.to_string_lossy().into_owned()];
    let options = "-hide_banner -loglevel error -y -skip_frame nokey";
    argv.extend(options.split(' ').map(str::to_owned));
    argv.extend(["-i", source, "-filter_complex", &filter, "-q:v", "4"].map(str::to_owned));
    argv.push(sheet("sheet-%03d.jpg"));
    let made = crate::process::run_async(argv, STRIPS_LIMIT)
        .await
        .map_err(|error| error.to_string())?;
    if !made.status.success() {
        let said = String::from_utf8_lossy(&made.stderr).trim().to_owned();
        return Err(format!("couldn't cut the camera strips: {said}"));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let frames = (seconds / step).floor() as usize + 1;
    let mut ids = vec![String::new(); frames];
    let mut work = Vec::new();
    for (index, first) in (0..frames).step_by(PER_SHEET).enumerate() {
        let path = folder.path().join(format!("sheet-{:03}.jpg", index + 1));
        if !path.is_file() {
            break;
        }
        let count = PER_SHEET.min(frames - first);
        let mut question = question(count).with_images(vec![path]);
        question.timeout = Some(ASK_LIMIT);
        work.push(async move { (first, count, ask_json(app, question).await) });
    }
    let sheets = work.len();
    for (first, count, answer) in futures_util::future::join_all(work).await {
        for (at, id) in tiles(&answer?, count)? {
            if let Some(slot) = ids.get_mut(first + at) {
                *slot = id;
            }
        }
    }
    let shown: BTreeSet<&str> = ids
        .iter()
        .map(String::as_str)
        .filter(|id| !id.is_empty())
        .collect();
    let said = if shown.is_empty() {
        "none".to_owned()
    } else {
        shown.into_iter().collect::<Vec<_>>().join(", ")
    };
    diag::info(
        "media",
        &format!("{source}: bodycam IDs read on {sheets} sheets: {said}"),
    );
    Ok(Reading { step, ids })
}

/// The question for one sheet of `count` tiles.
fn question(count: usize) -> Question {
    let prompt = format!(
        "This sheet has {count} tiles in red borders, numbered 0 to {} left to right, top to bottom. Each is the top and bottom edge of one frame of police or security footage. For each tile give the camera's device ID or serial from the overlay burned into the picture (in \"AXON BODY 4 D01A2379M\" it is \"D01A2379M\"; the date, time and maker are not the ID), exactly as shown, or \"\" when the tile shows none. Answer every tile.",
        count - 1
    );
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["tiles"],
        "properties": {"tiles": {"type": "array", "items": {
            "type": "object",
            "additionalProperties": false,
            "required": ["n", "id"],
            "properties": {"n": {"type": "integer"}, "id": {"type": "string"}},
        }}},
    });
    Question::new(OPUS, "", prompt, "Claude opus reading the bodycams' IDs")
        .with_schema(schema)
        .with_effort("low")
}

/// The (tile, ID) pairs in an answer; tiles outside the sheet ignored.
fn tiles(answer: &Value, count: usize) -> Result<Vec<(usize, String)>, String> {
    let list = answer["tiles"]
        .as_array()
        .ok_or("the model's answer has no tiles")?;
    let pair = |item: &Value| {
        let at = usize::try_from(item["n"].as_u64()?).ok()?;
        let id = item["id"].as_str()?.to_owned();
        (at < count).then_some((at, id))
    };
    Ok(list.iter().filter_map(pair).collect())
}

/// Splits the voices by the cameras read (see `split`).
pub fn apply(transcript: &mut Transcript, reading: &Reading) {
    let ids = cleaned(&reading.ids);
    let shown: BTreeSet<&String> = ids.iter().filter(|id| !id.is_empty()).collect();
    if shown.len() < 2 {
        return;
    }
    let camera_at = |time: f64| {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let at = (time / reading.step).round().max(0.0) as usize;
        ids.get(at.min(ids.len() - 1)).filter(|id| !id.is_empty())
    };
    // Words per voice per camera.
    let mut counts: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    for word in &transcript.words {
        if let (Some(voice), Some(camera)) = (&word.speaker, camera_at(word.start)) {
            let said = counts.entry(voice.clone()).or_default();
            *said.entry(camera.clone()).or_default() += 1;
        }
    }
    let mut used: BTreeSet<String> = transcript
        .words
        .iter()
        .filter_map(|word| word.speaker.clone())
        .collect();
    let mut cameras: BTreeMap<String, String> = BTreeMap::new();
    let mut renamed: HashMap<(String, String), String> = HashMap::new();
    for (voice, by_camera) in counts {
        let mut ranked: Vec<(String, usize)> = by_camera.into_iter().collect();
        ranked.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        for (at, (camera, count)) in ranked.into_iter().enumerate() {
            if at == 0 {
                cameras.insert(voice.clone(), camera);
            } else if count >= LEAST_WORDS {
                let fresh = (0..)
                    .map(|free| format!("speaker_{free}"))
                    .find(|one| !used.contains(one))
                    .unwrap_or_default();
                used.insert(fresh.clone());
                cameras.insert(fresh.clone(), camera.clone());
                renamed.insert((voice.clone(), camera), fresh);
            }
        }
    }
    for word in &mut transcript.words {
        if let (Some(voice), Some(camera)) = (&word.speaker, camera_at(word.start)) {
            if let Some(other) = renamed.get(&(voice.clone(), camera.clone())) {
                word.speaker = Some(other.clone());
            }
        }
    }
    transcript.cameras = cameras;
}

fn counted(ids: &[String]) -> HashMap<&str, usize> {
    let mut counts = HashMap::new();
    for id in ids.iter().filter(|id| !id.is_empty()) {
        *counts.entry(id.as_str()).or_default() += 1;
    }
    counts
}

/// The IDs as one spelling each: upper case without spaces, a misreading one character off a commoner ID taken as that
/// ID, an ID seen on fewer than `LEAST_FRAMES` frames dropped, and a lone frame between two of the same camera taken
/// as that camera.
pub fn cleaned(given: &[String]) -> Vec<String> {
    let ids: Vec<String> = given
        .iter()
        .map(|id| id.to_uppercase().split_whitespace().collect())
        .collect();
    let counts = counted(&ids);
    let mut common: Vec<(&str, usize)> = counts.iter().map(|(id, count)| (*id, *count)).collect();
    common.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let mut canonical: HashMap<&str, &str> = HashMap::new();
    for (id, count) in &common {
        let near = common
            .iter()
            .find(|(other, more)| more > count && one_apart(id, other));
        let as_one = near.map_or(*id, |(near, _)| {
            canonical.get(near).copied().unwrap_or(near)
        });
        canonical.insert(id, as_one);
    }
    let merged: Vec<String> = ids
        .iter()
        .map(|id| canonical.get(id.as_str()).copied().unwrap_or("").to_owned())
        .collect();
    let totals = counted(&merged);
    let kept: Vec<&str> = merged
        .iter()
        .map(|id| match totals.get(id.as_str()) {
            Some(total) if *total >= LEAST_FRAMES => id.as_str(),
            _ => "",
        })
        .collect();
    kept.iter()
        .enumerate()
        .map(|(at, id)| {
            let before = at.checked_sub(1).and_then(|before| kept.get(before));
            match before {
                Some(before) if !before.is_empty() && kept.get(at + 1) == Some(before) => *before,
                _ => *id,
            }
            .to_owned()
        })
        .collect()
}

/// Whether two IDs differ by one character (changed, added or dropped).
fn one_apart(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let same = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let after = |word: &[char], from: usize| word.get(from..).unwrap_or_default().to_vec();
    a.len().abs_diff(b.len()) <= 1
        && after(&a, same + usize::from(a.len() >= b.len()))
            == after(&b, same + usize::from(b.len() >= a.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcribe::Word;

    fn list(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    fn words(voice: &str, from: f64, count: usize) -> Vec<Word> {
        (0..count)
            .map(|at| {
                let start = from + at as f64 * 0.4;
                Word {
                    speaker: Some(voice.into()),
                    ..Word::new("word", start, start + 0.3)
                }
            })
            .collect()
    }

    #[test]
    fn ids_read_are_made_one_spelling_each_misreadings_dropped() {
        let read = list(&[
            "D01A45518",
            "D01A45518",
            "D01A4551B",
            "D01A45518",
            "",
            "D01A2379M",
            "D01A2379M",
            "XYZ",
            "D01A2379M",
            "d01a2379m",
        ]);
        let (a, b) = ("D01A45518", "D01A2379M");
        assert_eq!(cleaned(&read), [a, a, a, a, "", b, b, b, b, b]);
    }

    #[test]
    fn a_voice_heard_on_two_bodycams_is_two_officers() {
        // McCall's camera for the first minute, his partner's after; both officers heard as speaker_1.
        let mut transcript = Transcript {
            words: [
                words("speaker_1", 10.0, 30),
                words("speaker_0", 30.0, 25),
                words("speaker_1", 70.0, 40),
                words("speaker_0", 100.0, 25),
                words("speaker_2", 130.0, 5),
            ]
            .concat(),
            ..Transcript::default()
        };
        let (his, partners) = ("D01A45518", "D01A2379M");
        let ids = (0..40)
            .map(|at| if at < 12 { his } else { partners }.to_owned())
            .collect();
        apply(&mut transcript, &Reading { step: 5.0, ids });
        let voice_at = |time: f64| {
            let word = transcript.words.iter().find(|word| word.start >= time);
            word.unwrap().speaker.clone().unwrap()
        };
        // A voice keeps its number on the camera it says most on.
        assert_eq!(voice_at(70.0), "speaker_1");
        assert_eq!(voice_at(10.0), "speaker_4");
        assert_eq!(voice_at(130.0), "speaker_2");
        // The suspect, on both cameras, is split too: naming gives both the same name.
        let suspect = [voice_at(30.0), voice_at(100.0)];
        assert!(suspect.contains(&"speaker_0".into()) && suspect.contains(&"speaker_3".into()));
        assert_eq!(transcript.cameras.len(), 5);
        assert_eq!(transcript.cameras["speaker_4"], his);
        assert_eq!(transcript.cameras["speaker_2"], partners);
        assert!(crate::speakers::bodycams(&transcript).contains("speaker_4: camera D01A45518"));
    }

    #[test]
    fn one_camera_changes_nothing() {
        let mut transcript = Transcript {
            words: words("speaker_1", 0.0, 50),
            ..Transcript::default()
        };
        let before = transcript.clone();
        let ids = vec!["D01A2379M".to_owned(); 10];
        apply(&mut transcript, &Reading { step: 5.0, ids });
        assert_eq!(transcript, before);
    }
}
