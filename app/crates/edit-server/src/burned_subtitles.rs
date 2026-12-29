//! Subtitles already burned into a footage file's picture: another channel's finished video used as footage (Cuffed &
//! Caught, Nov 16: the source's white "That house is horrible." with the agent's blue subtitles stacked over it).
//! Brought back from before Dec 2 (burned_subtitles.ts); nightly-137 took `burned_in` and did nothing with it.
//!
//! Found once per file, when the agent first needs it (get_edit_context, or a subtitling tool: never on opening or
//! importing), from the words on screen Edit reads anyway (screen_text.rs: Vision on a Mac, PaddleOCR elsewhere),
//! sampled: PROBES frames spread over the file first, and only a file where those show subtitle-like lines is read on
//! a grid (at most MOST frames). A subtitle line is low in the picture, centred, mostly letters, its words changing
//! from sample to sample (a credit or a camera's stamp doesn't), and, when the file has a transcript, what's said at
//! that moment. Kept as spans of the file's own seconds with the band of the picture they sit in
//! (`subtitles-burned-v1.json` in its cache dir), judged again from the kept reads once a transcript comes.
//!
//! What uses it: get_edit_context (which files show them and where), add_subtitles and repack_subtitles (ours are left
//! off there by themselves; burned_in "cover" blurs their band, stuck to each clip, and lays ours), the store (an
//! agent's save that lays a subtitle of ours over theirs is refused in one line) and the intro's captions (they keep
//! off the band).

use crate::fields::WriteFields as _;
use edit_formats::JoinText as _;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use edit_core::{
    animated, Blur, BlurShape, Clip, ClipColor, ClipContent, Ease, Grade, Keyframe, Media,
    MediaKind, Project, TrackKind,
};
use edit_engine::screen_text::{Seen, Texts};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::house_rules::{fills_frame, framing_at, hidden, minus, COVER};
use crate::transcribe::{Transcript, Word};
use crate::{diag, App};

/// The file in the media's cache dir; a new method is a new file.
const FILE: &str = "subtitles-burned-v1.json";
/// Judging version: older kept files are judged again from the kept reads.
const JUDGE_VERSION: u32 = 2;
/// Frames looked at first, spread over the file.
const PROBES: usize = 24;
/// Probes with a subtitle-like line before the file is read on its grid.
const PROBE_HITS: usize = 2;
/// Frames on the grid at most, and the least seconds between them.
const MOST: f64 = 200.0;
const LEAST_STEP: f64 = 4.0;
/// A subtitle line's top is below this share of the height (one the transcript says may sit higher, to LOW_HEARD)…
const LOW: f64 = 0.72;
const LOW_HEARD: f64 = 0.35;
/// …its middle within this share of the centre.
const CENTRE: f64 = 0.2;
/// Samples with a subtitle line, and different lines among them, before a file counts as subtitled.
const LEAST_HITS: usize = 3;
/// The most one set of words may be of them: a line up for good is a credit or a sign.
const SAME: f64 = 0.4;
/// Two reads are the same words when they share this much (Jaccard).
const ALIKE: f64 = 0.6;
/// With a transcript: the share of lines it must say near when they're up, once this many lines had speech near.
const HEARD: f64 = 0.25;
const HEARD_FROM: usize = 3;
/// Seconds either side of a sample a line's words are looked for in the transcript.
const NEAR: f64 = 5.0;
/// Share of a line's words the transcript says for the line to count as heard.
const SAID: f64 = 0.5;
/// How long a subtitling tool waits for the footage it subtitles to be read.
pub const WAIT: Duration = Duration::from_secs(60);
/// Planning shares one grace period per scan. A tool placing captions still waits in its own right.
#[derive(Clone, Copy)]
pub enum Wait {
    Context,
    UpTo(Duration),
}

impl From<Duration> for Wait {
    fn from(value: Duration) -> Self {
        Self::UpTo(value)
    }
}
/// A file whose reading failed is tried again after this.
const RETRY: Duration = Duration::from_secs(10 * 60);

/// What to do with ours where footage has its own: none over theirs (the default), or theirs blurred and ours on it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BurnedIn {
    #[default]
    LeaveOff,
    Cover,
}

impl BurnedIn {
    /// The tools' `burned_in`.
    pub fn of(given: Option<&Value>) -> Result<Self, String> {
        match given {
            None => Ok(Self::LeaveOff),
            Some(given) if given == "leave_off" => Ok(Self::LeaveOff),
            Some(given) if given == "cover" => Ok(Self::Cover),
            Some(_) => Err(
                "burned_in is \"leave_off\" (the default: none of ours over theirs) or \"cover\" (theirs blurred, ours on it); clean_footage takes theirs out instead"
                    .into(),
            ),
        }
    }
}

/// A box as shares of the picture from its top left: x0, y0, x1, y1.
pub type Band = [f64; 4];

/// A file's burned-in subtitles: where (source seconds) and the band they sit in.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Burned {
    /// Source seconds [from, to) where its subtitles show.
    pub spans: Vec<(f64, f64)>,
    pub band: Band,
    /// A few lines read, as written.
    pub lines: Vec<String>,
    /// Share of the lines its transcript says when they're up; None when it has none.
    pub heard: Option<f64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct State {
    #[serde(default)]
    v: u32,
    /// The seconds read (indexes of screen_text's samples).
    read: Vec<i64>,
    /// What was read from: the file, or its light copy here.
    input: String,
    /// Whether a transcript was there when the reads were judged.
    transcript: bool,
    found: Option<Burned>,
}

static KNOWN: LazyLock<Mutex<HashMap<String, State>>> = LazyLock::new(Mutex::default);
/// Files with nothing kept yet, and when that was seen: looked for again after a few seconds (every save asks).
static MISSING: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Mutex::default);
static FAILED: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Mutex::default);
/// The sender goes when the scan ends, including on failure. A retry has its own deadline.
struct Reading {
    done: tokio::sync::watch::Receiver<()>,
    context_until: Option<Instant>,
}

impl Reading {
    fn until(&mut self, wait: Wait, now: Instant) -> Instant {
        match wait {
            Wait::Context => *self
                .context_until
                .get_or_insert(now + Duration::from_secs(8)),
            Wait::UpTo(most) => now + most,
        }
    }
}

static READING: LazyLock<Mutex<HashMap<String, Reading>>> = LazyLock::new(Mutex::default);
/// Files someone waits on now, and how many wait: read before the ones nobody waits on.
static WAITED: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Mutex::default);
/// One file read at a time: each is text recognition on up to MOST frames, beside the edit's own work.
static TURN: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

fn kept_file(path: &str) -> Option<PathBuf> {
    edit_engine::util::media_cache(Path::new(path)).map(|dir| dir.join(FILE))
}

fn load(path: &str) -> Option<State> {
    if let Some(state) = KNOWN.lock().get(path) {
        return Some(state.clone());
    }
    if MISSING
        .lock()
        .get(path)
        .is_some_and(|at| at.elapsed() < Duration::from_secs(5))
    {
        return None;
    }
    let read = kept_file(path)
        .and_then(|file| std::fs::read(file).ok())
        .and_then(|bytes| serde_json::from_slice::<State>(&bytes).ok());
    match read {
        Some(state) => {
            KNOWN.lock().insert(path.to_owned(), state.clone());
            MISSING.lock().remove(path);
            Some(state)
        }
        None => {
            MISSING.lock().insert(path.to_owned(), Instant::now());
            None
        }
    }
}

fn keep(path: &str, state: State) {
    let written = kept_file(path).map(|file| {
        crate::files::ensure_parent(&file)?;
        let bytes = serde_json::to_vec(&state).map_err(std::io::Error::other)?;
        crate::files::write_atomic(&file, &bytes)
    });
    if let Some(Err(error)) = written {
        diag::warn!("media", "keeping burned-in subtitles of {path}: {error}");
    }
    KNOWN.lock().insert(path.to_owned(), state);
    MISSING.lock().remove(path);
}

/// Tests: a file's reads known without reading it.
pub fn know(path: &str, found: Option<Burned>) {
    let state = State {
        v: JUDGE_VERSION,
        read: Vec::new(),
        input: path.to_owned(),
        transcript: true,
        found,
    };
    KNOWN.lock().insert(path.to_owned(), state);
}

// ---------------------------------------------------------------------------
// Judging

fn round_to(value: f64, places: f64) -> f64 {
    (value * places).round() / places
}

/// Words, not a camera's stamp: mostly letters, two words or more.
fn subtitle_like(text: &str) -> bool {
    let letters = text.chars().filter(|c| c.is_alphabetic()).count();
    let solid = text.chars().filter(|c| !c.is_whitespace()).count();
    letters >= 6 && letters as f64 >= solid as f64 * 0.6 && text.split_whitespace().count() >= 2
}

fn tokens(text: &str) -> HashSet<String> {
    text.to_lowercase()
        .split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .map(|one| one.replace('\'', ""))
        .filter(|one| one.chars().count() >= 2)
        .collect()
}

fn alike(a: &HashSet<String>, b: &HashSet<String>) -> bool {
    let both = a.intersection(b).count();
    both as f64 >= ALIKE * ((a.len() + b.len() - both).max(1)) as f64
}

/// The seconds to read first: PROBES spread over the file, clear of its very ends.
pub fn probes(duration: f64) -> BTreeSet<i64> {
    (0..PROBES)
        .map(|index| (duration * (index as f64 + 0.5) / PROBES as f64).floor() as i64)
        .filter(|second| *second >= 0 && (*second as f64) < duration)
        .collect()
}

/// The grid's seconds.
pub fn grid(duration: f64) -> BTreeSet<i64> {
    let step = LEAST_STEP.max(duration / MOST);
    let mut out = BTreeSet::new();
    let mut at = step / 2.0;
    while at < duration {
        out.insert(at.floor() as i64);
        at += step;
    }
    out
}

/// The lines low and centred at one sample that read as words.
fn candidates(lines: &[Seen]) -> impl Iterator<Item = &Seen> {
    lines.iter().filter(|line| {
        let [x0, y0, x1, _] = line.b;
        y0 >= LOW_HEARD && ((x0 + x1) / 2.0 - 0.5).abs() <= CENTRE && subtitle_like(&line.t)
    })
}

struct Hit<'a> {
    second: f64,
    lines: Vec<&'a Seen>,
    heard: Option<bool>,
}

/// The verdict on a file's reads (`texts`, second → lines) at `seconds`: its burned-in subtitles, or None when it
/// shows none. `words` is its transcript (None with none).
pub fn judge(
    texts: &Texts,
    seconds: &BTreeSet<i64>,
    duration: f64,
    words: Option<&[Word]>,
) -> Option<Burned> {
    let sorted: Vec<i64> = seconds
        .iter()
        .copied()
        .filter(|second| texts.contains_key(second))
        .collect();
    let said = |second: f64| -> Option<HashSet<String>> {
        let near: Vec<&Word> = words?
            .iter()
            .filter(|word| word.end >= second - NEAR && word.start <= second + NEAR)
            .collect();
        (!near.is_empty()).then(|| near.iter().flat_map(|word| tokens(&word.text)).collect())
    };
    let mut hits: Vec<Hit> = Vec::new();
    for second in &sorted {
        let second_at = *second as f64;
        let near = said(second_at);
        let heard_line = |line: &Seen| -> Option<bool> {
            let near = near.as_ref()?;
            let own = tokens(&line.t);
            let found = own.iter().filter(|one| near.contains(*one)).count();
            Some(!own.is_empty() && found as f64 >= own.len() as f64 * SAID)
        };
        let lines: Vec<&Seen> = candidates(texts.get(second).map_or(&[][..], Vec::as_slice))
            .filter(|line| line.b[1] >= LOW || heard_line(line) == Some(true))
            .collect();
        if lines.is_empty() {
            continue;
        }
        let heard = near
            .is_some()
            .then(|| lines.iter().any(|line| heard_line(line) == Some(true)));
        hits.push(Hit {
            second: second_at,
            lines,
            heard,
        });
    }
    if hits.len() < LEAST_HITS {
        return None;
    }
    // Changing: a credit, a lower third or a sign stays the same (read a little differently now and then).
    let mut groups: Vec<(HashSet<String>, usize)> = Vec::new();
    for hit in &hits {
        let words: HashSet<String> = hit.lines.iter().flat_map(|line| tokens(&line.t)).collect();
        match groups.iter_mut().find(|(own, _)| alike(own, &words)) {
            Some(group) => group.1 += 1,
            None => groups.push((words, 1)),
        }
    }
    let biggest = groups.iter().map(|(_, count)| *count).max().unwrap_or(0);
    if groups.len() < LEAST_HITS || biggest as f64 > hits.len() as f64 * SAME {
        return None;
    }
    // Said: with speech near, the transcript says enough of them.
    let judged: Vec<bool> = hits.iter().filter_map(|hit| hit.heard).collect();
    let heard = (!judged.is_empty())
        .then(|| judged.iter().filter(|heard| **heard).count() as f64 / judged.len() as f64);
    if heard.is_some_and(|share| judged.len() >= HEARD_FROM && share < HEARD) {
        return None;
    }
    // Spans: runs of hits, a few samples' gap bridged, padded by half the spacing.
    let mut steps: Vec<f64> = sorted
        .iter()
        .zip(sorted.iter().skip(1))
        .map(|(a, b)| (b - a) as f64)
        .collect();
    steps.sort_by(f64::total_cmp);
    steps.truncate((sorted.len() / 2).max(1));
    let spacing = steps.last().copied().unwrap_or(0.0).max(LEAST_STEP);
    let pad = spacing / 2.0 + 1.0;
    let mut spans: Vec<(f64, f64)> = Vec::new();
    for hit in &hits {
        let end = (hit.second + pad).min(duration);
        match spans.last_mut() {
            Some(last) if hit.second - pad - last.1 <= 3.0 * spacing => last.1 = end,
            _ => spans.push(((hit.second - pad).max(0.0), end)),
        }
    }
    let all: Vec<&Seen> = hits
        .iter()
        .flat_map(|hit| hit.lines.iter().copied())
        .collect();
    let edge = |pick: fn(&Band) -> f64, most: bool| {
        all.iter().map(|line| pick(&line.b)).fold(
            if most { f64::MIN } else { f64::MAX },
            if most { f64::max } else { f64::min },
        )
    };
    let share = |value: f64| round_to(value.clamp(0.0, 1.0), 1000.0);
    let band = [
        share(edge(|b| b[0], false) - 0.01),
        share(edge(|b| b[1], false) - 0.01),
        share(edge(|b| b[2], true) + 0.01),
        share(edge(|b| b[3], true) + 0.01),
    ];
    let mut lines: Vec<String> = Vec::new();
    for line in &all {
        let text = line.t.trim().to_owned();
        if lines.len() < 3 && !lines.contains(&text) {
            lines.push(text);
        }
    }
    Some(Burned {
        spans: spans
            .into_iter()
            .map(|(a, b)| (round_to(a, 10.0), round_to(b, 10.0)))
            .collect(),
        band,
        lines,
        heard: heard.map(|share| round_to(share, 100.0)),
    })
}

// ---------------------------------------------------------------------------
// Reading

/// Whether a media is footage to read: a video of two seconds or more, not a cleaned strip.
fn readable(media: &Media) -> bool {
    media.kind == MediaKind::Video
        && media.duration >= 2.0
        && media.cleans.is_none()
        && media.effect.is_none()
}

/// A file's burned-in subtitles: what was found (Some(None): none), or None while it isn't read yet.
pub fn of(media: &Media) -> Option<Option<Burned>> {
    load(&media.path).map(|state| state.found)
}

/// Holds the one turn to read: a file nobody waits on lets every one someone waits on go first.
async fn turn(path: &str) -> Option<tokio::sync::SemaphorePermit<'static>> {
    loop {
        let permit = TURN.acquire().await.ok()?;
        let free = {
            let waited = WAITED.lock();
            waited.is_empty()
                || waited.contains_key(path)
                || waited
                    .keys()
                    .all(|other| !READING.lock().contains_key(other))
        };
        if free {
            return Some(permit);
        }
        drop(permit);
        // Ends as soon as no file someone waits on is left to read (each wait is WAIT at most).
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Reads `media` for burned-in subtitles in the background unless it's read or being read.
pub fn warm(app: &Arc<App>, media: &Media) {
    if !readable(media) {
        return;
    }
    let transcript = app.media.paths(&media.path).transcript;
    if let Some(state) = load(&media.path) {
        // Judged again from what's kept once a transcript comes or the rules change (nothing read again).
        if (!state.transcript && transcript.is_file()) || state.v < JUDGE_VERSION {
            let media = media.clone();
            crate::spawn_blocking(move || rejudge(&media, &transcript, state));
        }
        return;
    }
    if FAILED
        .lock()
        .get(&media.path)
        .is_some_and(|at| at.elapsed() < RETRY)
    {
        return;
    }
    let (over, reading) = tokio::sync::watch::channel(());
    {
        let mut busy = READING.lock();
        if busy.contains_key(&media.path) {
            return;
        }
        busy.insert(
            media.path.clone(),
            Reading {
                done: reading,
                context_until: None,
            },
        );
    }
    let media = media.clone();
    tokio::spawn(async move {
        let done = async {
            let _turn = turn(&media.path).await.ok_or("Edit is stopping")?;
            let own = media.clone();
            crate::spawn_blocking(move || read(&own, &transcript))
                .await
                .map_err(|error| format!("crashed ({error}); this is a bug in Edit"))?
        }
        .await;
        if let Err(error) = done {
            FAILED.lock().insert(media.path.clone(), Instant::now());
            diag::warn!(
                "media",
                "reading {} for burned-in subtitles: {error}",
                media.name
            );
        }
        READING.lock().remove(&media.path);
        drop(over);
    });
}

fn words_in(transcript: &Path) -> Option<Vec<Word>> {
    if !transcript.is_file() {
        return None;
    }
    Transcript::read(transcript).map(|transcript| transcript.words)
}

/// Blocking: the file's probes, then its grid when they show subtitle-like lines.
fn read(media: &Media, transcript: &Path) -> Result<(), String> {
    let input = edit_engine::media::analysis_input(Path::new(&media.path));
    crate::reject_if(!input.is_file(), "its file isn't on this computer")?;
    let reader = crate::camera_clock::reads();
    let size = (
        if media.width == 0 { 1920 } else { media.width },
        if media.height == 0 {
            1080
        } else {
            media.height
        },
    );
    let mut seconds = probes(media.duration);
    let mut texts = reader.detect(&input, size, &seconds)?;
    let hits = texts
        .values()
        .filter(|lines| candidates(lines).next().is_some())
        .count();
    if hits >= PROBE_HITS {
        let more: BTreeSet<i64> = grid(media.duration).difference(&seconds).copied().collect();
        texts.extend(reader.detect(&input, size, &more)?);
        seconds.extend(more);
    }
    let words = words_in(transcript);
    let found = judge(&texts, &seconds, media.duration, words.as_deref());
    if let Some(found) = &found {
        diag::info!(
            "media",
            "{}: burned-in subtitles at {} ({})",
            media.name,
            spans_text(&found.spans),
            band_text(&found.band)
        );
    }
    keep(
        &media.path,
        State {
            v: JUDGE_VERSION,
            read: seconds.into_iter().collect(),
            input: input.to_string_lossy().into_owned(),
            transcript: words.is_some(),
            found,
        },
    );
    Ok(())
}

fn rejudge(media: &Media, transcript: &Path, state: State) {
    let words = words_in(transcript);
    let Some(texts) = crate::camera_clock::reads().cached(Path::new(&state.input)) else {
        return;
    };
    let seconds: BTreeSet<i64> = state.read.iter().copied().collect();
    let found = judge(&texts, &seconds, media.duration, words.as_deref());
    keep(
        &media.path,
        State {
            v: JUDGE_VERSION,
            transcript: words.is_some(),
            found,
            ..state
        },
    );
}

/// Start missing scans ahead of background work. Return the files still unread at the deadline.
pub async fn ready(app: &Arc<App>, media: &[Media], wait: impl Into<Wait>) -> Vec<Media> {
    let unread: Vec<&Media> = media
        .iter()
        .filter(|one| readable(one) && of(one).is_none())
        .collect();
    if unread.is_empty() {
        return Vec::new();
    }
    /// Takes the files off the waited list even when the one waiting gives up.
    struct Waiting(Vec<String>);
    impl Drop for Waiting {
        fn drop(&mut self) {
            let mut waited = WAITED.lock();
            for path in &self.0 {
                if let Some(count) = waited.get_mut(path) {
                    *count -= 1;
                    if *count == 0 {
                        waited.remove(path);
                    }
                }
            }
        }
    }
    let waiting = Waiting(unread.iter().map(|one| one.path.clone()).collect());
    for path in &waiting.0 {
        *WAITED.lock().entry(path.clone()).or_insert(0) += 1;
    }
    let wait = wait.into();
    let now = Instant::now();
    let mut reads = Vec::new();
    for one in &unread {
        warm(app, one);
        if let Some(reading) = READING.lock().get_mut(&one.path) {
            let until = reading.until(wait, now);
            if until > now {
                reads.push((until, reading.done.clone()));
            }
        }
    }
    for (until, mut read) in reads {
        if until > Instant::now() {
            let _ = tokio::time::timeout_at(until.into(), read.changed()).await;
        }
    }
    unread
        .into_iter()
        .filter(|one| of(one).is_none())
        .cloned()
        .collect()
}

/// "12–340s, 400–800s": the spans as the agent reads them.
pub fn spans_text(spans: &[(f64, f64)]) -> String {
    spans
        .iter()
        .map(|(a, b)| format!("{}–{}s", a.round(), b.round()))
        .join_text(", ")
}

/// The band as the agent reads it: "80–92% down, 22–78% across".
pub fn band_text(band: &Band) -> String {
    let [x0, y0, x1, y1] = band.map(|value| (value * 100.0).round());
    format!("{y0}–{y1}% down, {x0}–{x1}% across")
}

// ---------------------------------------------------------------------------
// On the timeline

/// Where on the timeline a file's burned-in subtitles show: one stretch of one clip.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    pub clip: String,
    pub media: String,
    /// Timeline frames [start, end).
    pub start: i64,
    pub end: i64,
    pub band: Band,
}

/// A box on the frame: centre x, y, width, height (project pixels from the frame's centre).
type Box4 = [f64; 4];

/// The band of `clip`'s picture on the frame at a frame of the clip.
fn band_box(project: &Project, clip: &Clip, media: &Media, band: &Band, frame: f64) -> Box4 {
    let (width, height) = (
        f64::from(project.settings.width),
        f64::from(project.settings.height),
    );
    let side = |own: u32, frame: f64| if own == 0 { frame } else { f64::from(own) };
    let (mw, mh) = (side(media.width, width), side(media.height, height));
    let placed = clip.transform().copied().unwrap_or_default();
    let (x, y, scale) = framing_at(clip, &placed, frame as f32);
    let fit = (width / mw).min(height / mh) * scale;
    let [x0, y0, x1, y1] = *band;
    [
        ((x0 + x1) / 2.0 - 0.5) * mw * fit + x,
        ((y0 + y1) / 2.0 - 0.5) * mh * fit + y,
        (x1 - x0) * mw * fit,
        (y1 - y0) * mh * fit,
    ]
}

/// Whether a blur covers `box` at timeline frame `frame`.
fn blurred_at(project: &Project, [x, y, w, h]: Box4, frame: i64) -> bool {
    project.clips.iter().any(|clip| {
        let ClipContent::Adjustment { blur, .. } = &clip.content else {
            return false;
        };
        if !clip.contains(frame) || hidden(project, &clip.track) || blur.is_off() {
            return false;
        }
        let strong =
            blur.radius >= 15.0 || blur.mosaic > 0.0 || blur.style == edit_core::BlurStyle::Smooth;
        if !strong {
            return false;
        }
        if blur.is_whole_frame() {
            return true;
        }
        let into = (frame - clip.start) as f32;
        let at = |param: &str, still: f32| f64::from(animated(clip, param, into, still));
        let (bx, by) = (at("blur.x", blur.x), at("blur.y", blur.y));
        let (bw, bh) = (at("blur.width", blur.width), at("blur.height", blur.height));
        (x - bx).abs() + w / 2.0 <= bw / 2.0 + 8.0 && (y - by).abs() + h / 2.0 <= bh / 2.0 + 8.0
    })
}

/// Whether the band is off the frame where the clip sits (scaled or cropped off).
fn off_frame(project: &Project, clip: &Clip, media: &Media, band: &Band, frame: f64) -> bool {
    if let ClipContent::Video { crop, .. } = &clip.content {
        if f64::from(crop.bottom) >= 1.0 - band[1] {
            return true;
        }
    }
    let [_, y, _, h] = band_box(project, clip, media, band, frame);
    y - h / 2.0 >= f64::from(project.settings.height) / 2.0 - 2.0
}

/// Where on the timeline (within frames [from, to)) footage shows its own burned-in subtitles: each visible clip's
/// stretch of a file that has them, less where a picture filling the frame above hides it and where they're blurred,
/// cleaned or framed off. Second: the files used there that aren't read yet.
pub fn on_timeline(project: &Project, from: i64, to: i64) -> (Vec<Shown>, Vec<Media>) {
    let fps = project.fps();
    let ours = crate::clean::reused_media(project);
    let stripped = crate::house_rules::stripped_frames(project);
    let level = |track: &str| project.tracks.iter().position(|one| one.id == track);
    let mut shown = Vec::new();
    let mut reading: Vec<Media> = Vec::new();
    for clip in &project.clips {
        let Some((media, source_in, speed)) = clip.video_source() else {
            continue;
        };
        if hidden(project, &clip.track) || !clip.overlaps(from, to) {
            continue;
        }
        // A finished video of ours has our own subtitles burned in: never doubled.
        let Some(media) = project
            .media(media)
            .filter(|media| readable(media) && !ours.contains(&media.id))
        else {
            continue;
        };
        let found = match of(media) {
            None => {
                if !reading.iter().any(|one| one.id == media.id) {
                    reading.push(media.clone());
                }
                continue;
            }
            Some(None) => continue,
            Some(Some(found)) => found,
        };
        let at = |seconds: f64| clip.start + ((seconds - source_in) / speed * fps).round() as i64;
        let pieces: Vec<(i64, i64)> = found
            .spans
            .iter()
            .map(|(a, b)| {
                (
                    at(*a).max(clip.start).max(from),
                    at(*b).min(clip.end()).min(to),
                )
            })
            .filter(|(a, b)| b > a)
            .collect();
        // Hidden under a picture that fills the frame on a track above.
        let mut holes: Vec<(i64, i64)> = project
            .clips
            .iter()
            .filter(|other| {
                other.overlaps(clip.start, clip.end())
                    && other.id != clip.id
                    && level(&other.track) > level(&clip.track)
                    && !hidden(project, &other.track)
                    && fills_frame(project, other)
            })
            .map(|other| (other.start, other.end()))
            .collect();
        holes.extend(stripped.get(&clip.id).cloned().unwrap_or_default());
        for (start, end) in minus(&pieces, &holes) {
            let gone = [start, (start + end) / 2, end - 1].iter().all(|frame| {
                let into = (frame - clip.start) as f64;
                off_frame(project, clip, media, &found.band, into)
                    || blurred_at(
                        project,
                        band_box(project, clip, media, &found.band, into),
                        *frame,
                    )
            });
            if !gone {
                shown.push(Shown {
                    clip: clip.id.clone(),
                    media: media.name.clone(),
                    start,
                    end,
                    band: found.band,
                });
            }
        }
    }
    shown.sort_by_key(|one| one.start);
    (shown, reading)
}

/// Whether frames [start, end) overlap any of `shown` by at least half of the shorter.
pub fn over<'a>(shown: impl IntoIterator<Item = &'a Shown>, start: i64, end: i64) -> bool {
    shown.into_iter().any(|one| {
        let both = end.min(one.end) - start.max(one.start);
        both as f64 >= 0.5 * (end - start).min(one.end - one.start).max(1) as f64
    })
}

/// The one line a save of ours over theirs is refused with.
fn conflict(project: &Project, shown: &[&Shown]) -> String {
    let fps = project.fps();
    let mut by_media: Vec<(&str, Vec<(f64, f64)>)> = Vec::new();
    for one in shown {
        let span = (one.start as f64 / fps, one.end as f64 / fps);
        match by_media.iter_mut().find(|(name, _)| *name == one.media) {
            Some((_, spans)) => spans.push(span),
            None => by_media.push((&one.media, vec![span])),
        }
    }
    let at: Vec<String> = by_media
        .iter()
        .map(|(name, spans)| format!("\"{name}\" at {}", spans_text(spans)))
        .collect();
    format!(
        "The footage already has subtitles burned in there ({} on the timeline), so ours stay off it.",
        at.join("; ")
    )
}

/// An agent's save that lays a subtitle of ours (new, moved or longer) over subtitles burned into the footage: the
/// line it's refused with. Subtitles already there before it are left to the audit.
pub fn refusal(before: &Project, after: &Project) -> Option<String> {
    fn ours(project: &Project) -> impl Iterator<Item = &Clip> {
        project.clips.iter().filter(|clip| {
            clip.is_text()
                && (clip.name().starts_with("Subtitle")
                    || project
                        .track(&clip.track)
                        .is_some_and(|track| track.subtitles))
        })
    }
    let was: HashMap<&str, &Clip> = ours(before).map(|clip| (clip.id.as_str(), clip)).collect();
    let placed: Vec<&Clip> = ours(after)
        .filter(|clip| !hidden(after, &clip.track))
        .filter(|clip| {
            was.get(clip.id.as_str()).is_none_or(|old| {
                old.start != clip.start || old.duration != clip.duration || old.track != clip.track
            })
        })
        .collect();
    if placed.is_empty() {
        return None;
    }
    let (shown, _) = on_timeline(after, 0, i64::MAX);
    if shown.is_empty() {
        return None;
    }
    // One already over theirs before this save (laid before they were found) and carried along by it is the audit's.
    let (already, _) = on_timeline(before, 0, i64::MAX);
    let newly: Vec<&Clip> = placed
        .into_iter()
        .filter(|clip| over(&shown, clip.start, clip.end()))
        .filter(|clip| {
            was.get(clip.id.as_str())
                .is_none_or(|old| !over(&already, old.start, old.end()))
        })
        .collect();
    let under: Vec<&Shown> = shown
        .iter()
        .filter(|one| {
            newly
                .iter()
                .any(|clip| over([*one], clip.start, clip.end()))
        })
        .collect();
    (!under.is_empty()).then(|| conflict(after, &under))
}

// ---------------------------------------------------------------------------
// Covering theirs (mark_blurs.ts' sticky blur)

/// The blur: strong enough that words can't be read.
const RADIUS: f32 = 35.0;
/// Frames between the keys of a moving blur (a push-in is smooth: linear between them is within a pixel).
const STEP: usize = 4;
/// The band grown by this share each way, plus FEATHER.
const GROW: f64 = 0.15;
const FEATHER: f64 = 10.0;

/// How much of a clip's own picture shows at a frame of the timeline (0–1): its fades and opacity.
fn own_alpha(clip: &Clip, frame: i64) -> f64 {
    if !clip.contains(frame) {
        return 0.0;
    }
    let (into, left) = (frame - clip.start, clip.end() - frame);
    let still = match &clip.content {
        ClipContent::Video { opacity, .. } | ClipContent::Solid { opacity, .. } => *opacity,
        _ => 1.0,
    };
    let mut alpha = f64::from(animated(clip, "opacity", into as f32, still));
    if clip.fade_in > 0 && into < clip.fade_in {
        alpha *= into as f64 / clip.fade_in as f64;
    }
    if clip.fade_out > 0 && left < clip.fade_out {
        alpha *= left as f64 / clip.fade_out as f64;
    }
    alpha.clamp(0.0, 1.0)
}

fn key(frame: usize, value: f64) -> Keyframe {
    Keyframe {
        frame: frame as f32,
        value: round_to(value, 1000.0) as f32,
        ease: Ease::Linear,
        handle_in: None,
        handle_out: None,
    }
}

/// The blur over `one`'s band, moved and scaled with its clip's framing and fading with its picture.
fn blur_for(project: &Project, one: &Shown) -> Option<Clip> {
    let clip = project.clip(&one.clip)?;
    let media = project.media(clip.media_id()?)?;
    let count = usize::try_from(one.end - one.start).ok()?;
    if count < 2 {
        return None;
    }
    let level = |track: &str| project.tracks.iter().position(|own| own.id == track);
    let above: Vec<&Clip> = project
        .clips
        .iter()
        .filter(|other| {
            other.overlaps(one.start, one.end)
                && other.id != clip.id
                && level(&other.track) > level(&clip.track)
                && !hidden(project, &other.track)
                && fills_frame(project, other)
        })
        .collect();
    let boxes: Vec<Box4> = (0..count)
        .map(|at| {
            let into = (one.start - clip.start) as f64 + at as f64;
            let [x, y, w, h] = band_box(project, clip, media, &one.band, into);
            let grown = 1.0 + 2.0 * GROW;
            [x, y, w * grown + 2.0 * FEATHER, h * grown + 2.0 * FEATHER]
        })
        .collect();
    let first = *boxes.first()?;
    let mut keyframes: BTreeMap<String, Vec<Keyframe>> = BTreeMap::new();
    for (index, param) in ["blur.x", "blur.y", "blur.width", "blur.height"]
        .iter()
        .enumerate()
    {
        let value = |at: usize| {
            boxes
                .get(at)
                .and_then(|own| own.get(index))
                .copied()
                .unwrap_or_default()
        };
        let mut frames: Vec<usize> = (0..count).step_by(STEP).collect();
        if frames.last() != Some(&(count - 1)) {
            frames.push(count - 1);
        }
        if frames.iter().any(|at| (value(*at) - value(0)).abs() >= 0.5) {
            keyframes.insert(
                (*param).to_owned(),
                frames.into_iter().map(|at| key(at, value(at))).collect(),
            );
        }
    }
    // Its strength follows the picture through a dissolve, three times as fast, so no half-blurred word reads.
    let fade: Vec<f64> = (0..count)
        .map(|at| {
            let frame = one.start + at as i64;
            let through: f64 = above
                .iter()
                .map(|other| 1.0 - own_alpha(other, frame))
                .product();
            (3.0 * own_alpha(clip, frame) * through).min(1.0)
        })
        .collect();
    if fade.iter().any(|value| *value < 0.98) {
        let mut keys = Vec::new();
        for (at, value) in fade.iter().enumerate() {
            let near = |other: Option<&f64>| (other.unwrap_or(value) - value).abs() < 0.001;
            let before = near(at.checked_sub(1).and_then(|at| fade.get(at)));
            let after = near(fade.get(at + 1));
            let ramp = !(before && after);
            if at == 0 || at == count - 1 || (ramp && at % 2 == 0) || before != after {
                keys.push(key(at, *value));
            }
        }
        keyframes.insert("opacity".to_owned(), keys);
    }
    Some(Clip {
        id: String::new(),
        track: String::new(),
        start: one.start,
        duration: one.end - one.start,
        color: ClipColor::Blue,
        // Named for its clip too, so the house rules know whose it is wherever the clip moves.
        name: Some(format!("{COVER} · {}", clip.id)),
        link: None,
        fade_in: 0,
        fade_out: 0,
        keyframes,
        person: None,
        parent: None,
        track_lost: None,
        content: ClipContent::Adjustment {
            grade: Grade::default(),
            shake: Default::default(),
            glitch: Default::default(),
            blur: Blur {
                radius: RADIUS,
                x: first[0].round() as f32,
                y: first[1].round() as f32,
                width: first[2].round() as f32,
                height: first[3].round() as f32,
                feather: FEATHER as f32,
                shape: BlurShape::Rect,
                ..Blur::default()
            },
            opacity: 1.0,
        },
    })
}

/// A lane of covers free over [start, end), else a new one above every picture track and under every text.
fn lane(project: &mut Project, start: i64, end: i64) -> String {
    if let Some(track) = project.tracks.iter().find(|track| {
        track.kind == TrackKind::Video
            && !track.subtitles
            && project.holds_only(&track.id, |c| is_cover(c) && !c.overlaps(start, end))
    }) {
        return track.id.clone();
    }
    let top = project
        .tracks
        .iter()
        .rposition(|track| {
            project.clips.iter().any(|clip| {
                clip.track == track.id
                    && !matches!(
                        clip.content,
                        ClipContent::Text { .. } | ClipContent::Audio { .. }
                    )
            })
        })
        .map_or(0, |at| at + 1);
    project.insert_track(top, TrackKind::Video, |_| {})
}

fn is_cover(clip: &Clip) -> bool {
    clip.name().starts_with(COVER)
}

/// Covers each of `shown` with a blur over the band, stuck to its clip (it follows a push-in and fades with a
/// dissolve). The covers laid before over the same frames go first. Returns how many.
pub fn cover(project: &mut Project, shown: &[Shown]) -> usize {
    project.clips.retain(|clip| {
        !(is_cover(clip)
            && shown
                .iter()
                .any(|one| clip.start < one.end && one.start < clip.end()))
    });
    let made: Vec<Clip> = shown
        .iter()
        .filter_map(|one| blur_for(project, one))
        .collect();
    let count = made.len();
    for mut blur in made {
        blur.id = project.fresh_id("c");
        blur.track = lane(project, blur.start, blur.end());
        project.clips.push(blur);
    }
    count
}

/// The band of `media` for a caption to keep off, while it shows in source seconds [from, to); None when it doesn't.
pub fn obstacle(media: &Media, from: f64, to: f64) -> Option<Band> {
    let found = of(media)??;
    found
        .spans
        .iter()
        .any(|(a, b)| *a < to && from < *b)
        .then_some(found.band)
}

/// What a subtitle run does about theirs before laying `lines` (frames) of ours: the stretches ours are left off
/// ("leave_off"), or none, theirs covered where one of ours would sit on them ("cover"); and how many were covered.
pub fn make_way(
    project: &mut Project,
    lines: &[(i64, i64)],
    burned_in: BurnedIn,
) -> (Vec<Shown>, usize) {
    let (shown, _) = on_timeline(project, 0, i64::MAX);
    if burned_in == BurnedIn::LeaveOff || shown.is_empty() {
        return (shown, 0);
    }
    let clashing: Vec<Shown> = shown
        .into_iter()
        .filter(|one| lines.iter().any(|(start, end)| over([one], *start, *end)))
        .collect();
    let covered = cover(project, &clashing);
    (Vec::new(), covered)
}

// ---------------------------------------------------------------------------
// What the agent is told

/// Adds to a subtitle run's answer what was done about the footage's own subtitles.
pub fn say(summary: &mut Value, left_off: usize, covered: usize, unread: &[Media]) {
    let Some(fields) = summary.as_object_mut() else {
        return;
    };
    if left_off > 0 {
        fields.put("left_to_the_burned_in_subtitles", json!(left_off));
    }
    if covered > 0 {
        fields.put("burned_in_subtitles_covered", json!(covered));
    }
    if !unread.is_empty() {
        let (failed, reading): (Vec<&Media>, Vec<&Media>) = unread
            .iter()
            .partition(|one| FAILED.lock().contains_key(&one.path));
        for (key, list) in [
            ("could_not_read_for_burned_in_subtitles", failed),
            ("not_yet_read_for_burned_in_subtitles", reading),
        ] {
            if !list.is_empty() {
                let names: Vec<&str> = list.iter().map(|one| one.name.as_str()).collect();
                fields.insert(key.into(), json!(names));
            }
        }
        fields.put("burned_note", "look at these files' frames for subtitles of their own under ours; once read, get_edit_context lists any they have");
    }
}

/// A media row's burned-in subtitles in get_edit_context: where in the file, the band, and what they say.
pub fn row(media: &Media) -> String {
    let Some(Some(found)) = of(media) else {
        return String::new();
    };
    let said: Vec<String> = found
        .lines
        .iter()
        .take(2)
        .map(|line| format!("\"{}\"", line.chars().take(40).collect::<String>()))
        .collect();
    format!(
        " · burned-in subtitles at {} of it, {} ({})",
        spans_text(&found.spans),
        band_text(&found.band),
        said.join(", ")
    )
}

/// get_edit_context's `burned_subtitles`: where the timeline shows footage's own, and what to do about ours there.
pub fn context(project: &Project, from: i64, to: i64) -> Option<Value> {
    let (shown, unread) = on_timeline(project, from, to);
    if shown.is_empty() {
        return (!unread.is_empty()).then(|| json!({
            "shown": [],
            "unchecked": unread.len(),
            "note": "Some footage has yet to be checked for burned-in subtitles. The subtitle tools check before placing ours."
        }));
    }
    let fps = project.fps();
    let rows: Vec<Value> = shown
        .iter()
        .take(40)
        .map(|one| {
            json!({
                "media": one.media,
                "clip": one.clip,
                "seconds": format!("{:.1}–{:.1}", one.start as f64 / fps, one.end as f64 / fps),
            })
        })
        .collect();
    let mut out = json!({
        "shown": rows,
        "note": "This footage already has subtitles burned into its picture there: they are the subtitles, and ours stay off them (add_subtitles and repack_subtitles leave ours off there by themselves; a subtitle of ours laid over them is refused). Only a channel taught to cover theirs and place ours passes burned_in \"cover\" (a blur over their band, stuck to each clip). Never ask about it.",
    });
    if let Some(fields) = out.as_object_mut().filter(|_| shown.len() > 40) {
        fields.put("more", json!(shown.len() - 40));
    }
    if let Some(fields) = out.as_object_mut().filter(|_| !unread.is_empty()) {
        fields.put("unchecked", json!(unread.len()));
    }
    Some(out)
}

/// The footage a project's timeline plays within [from, to) that isn't read yet.
pub fn unread(project: &Project, from: i64, to: i64) -> Vec<Media> {
    on_timeline(project, from, to).1
}

/// Read what the timeline plays and judge it again when a transcript arrives.
pub async fn prepare(
    app: &Arc<App>,
    project: &Project,
    from: i64,
    to: i64,
    wait: impl Into<Wait>,
) -> Vec<Media> {
    let played: HashSet<&str> = project
        .clips
        .iter()
        .filter(|clip| clip.overlaps(from, to))
        .filter_map(Clip::media_id)
        .collect();
    for media in &project.media {
        if played.contains(media.id.as_str()) && of(media).is_some() {
            warm(app, media);
        }
    }
    ready(app, &unread(project, from, to), wait).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_shares_one_grace_period_per_read_but_subtitles_keep_their_own_wait() {
        let scan = || Reading {
            done: tokio::sync::watch::channel(()).1,
            context_until: None,
        };
        let start = Instant::now();
        let expiry = start + Duration::from_secs(8);
        let again = start + Duration::from_secs(12);
        let mut reading = scan();
        assert_eq!(reading.until(WAIT.into(), start), start + WAIT);
        assert_eq!(reading.until(Wait::Context, start), expiry);
        assert_eq!(
            reading.until(Wait::Context, start + Duration::from_secs(3)),
            expiry
        );
        assert_eq!(reading.until(Wait::Context, again), expiry);
        assert_eq!(reading.until(WAIT.into(), again), again + WAIT);
        assert_eq!(
            scan().until(Wait::Context, again),
            again + Duration::from_secs(8)
        );
    }

    const SAID: [(i64, &str); 9] = [
        (2, "That house is horrible."),
        (6, "Get out of the car now."),
        (10, "I did not do anything wrong"),
        (14, "Put your hands behind your back"),
        (18, "Where were you last night"),
        (22, "He told me to wait here"),
        (26, "You are under arrest today"),
        (30, "Can I call my mother please"),
        (34, "Watch your head getting in"),
    ];

    fn spoken(line: impl Fn(&str) -> String) -> Vec<Word> {
        SAID.iter()
            .flat_map(|(at, said)| {
                line(said)
                    .split(' ')
                    .enumerate()
                    .map(|(index, text)| {
                        let start = *at as f64 + index as f64 * 0.3;
                        Word::new(text, start, start + 0.25)
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn seen(t: &str, y: f64) -> Seen {
        Seen {
            b: [0.3, y, 0.7, y + 0.06],
            t: t.into(),
        }
    }

    fn reads(line: impl Fn(usize, i64, &str) -> Seen) -> (Texts, BTreeSet<i64>) {
        let texts: Texts = SAID
            .iter()
            .enumerate()
            .map(|(index, (at, said))| (at + 1, vec![line(index, *at, said)]))
            .collect();
        let seconds = texts.keys().copied().collect();
        (texts, seconds)
    }

    #[test]
    fn a_line_low_and_centred_that_changes_is_a_subtitle() {
        let heard = spoken(str::to_owned);
        let (texts, seconds) = reads(|_, _, said| seen(said, 0.84));
        let found = judge(&texts, &seconds, 40.0, Some(&heard)).unwrap();
        assert_eq!(found.spans, vec![(0.0, 38.0)]);
        assert_eq!(found.band, [0.29, 0.83, 0.71, 0.91]);
        assert_eq!(found.heard, Some(1.0));
        assert_eq!(found.lines.first().unwrap(), "That house is horrible.");
        // With no transcript, the picture alone.
        assert_eq!(judge(&texts, &seconds, 40.0, None).unwrap().heard, None);
        // Changing words nobody says (a ticker) aren't the footage's subtitles.
        let other = spoken(|_| "mumbling something quiet here".into());
        assert_eq!(judge(&texts, &seconds, 40.0, Some(&other)), None);
    }

    #[test]
    fn a_credit_a_stamp_or_words_up_top_are_not() {
        for line in [
            |_: usize, _: i64, _: &str| seen("Produced by Northside Studio", 0.84),
            |_: usize, at: i64, _: &str| seen(&format!("08/14/2025 16:13:{at}"), 0.84),
            |_: usize, _: i64, said: &str| seen(said, 0.1),
        ] {
            let (texts, seconds) = reads(line);
            assert_eq!(judge(&texts, &seconds, 40.0, None), None);
        }
    }

    #[test]
    fn higher_in_the_picture_only_what_is_said_counts() {
        let heard = spoken(str::to_owned);
        let (texts, seconds) = reads(|_, _, said| seen(said, 0.62));
        let found = judge(&texts, &seconds, 40.0, Some(&heard)).unwrap();
        assert_eq!(found.band[1], 0.61);
        assert_eq!(judge(&texts, &seconds, 40.0, None), None);
        let (texts, seconds) =
            reads(|index, _, said| seen(said, if index % 2 == 0 { 0.42 } else { 0.91 }));
        let found = judge(&texts, &seconds, 40.0, Some(&heard)).unwrap();
        assert_eq!(found.band[1], 0.41);
    }

    #[test]
    fn spans_are_where_they_show() {
        let (mut texts, seconds) = reads(|_, _, said| seen(said, 0.84));
        for at in [23, 27, 31, 35] {
            texts.insert(at, Vec::new());
        }
        let found = judge(&texts, &seconds, 40.0, None).unwrap();
        assert_eq!(found.spans, vec![(0.0, 22.0)]);
    }

    #[test]
    fn a_long_file_is_read_on_at_most_two_hundred_frames() {
        assert_eq!(probes(400.0).len(), PROBES);
        assert!(grid(36_000.0).len() <= 200);
        assert_eq!(grid(40.0).len(), 10);
    }
}
