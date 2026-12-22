//! Gunfire in a recording: when each shot is heard, to the millisecond, and
//! until when it rings. What `gunfire_pass.rs` lowers in an edit.
//!
//! Two ways of hearing it, each good at what the other isn't:
//! - **When**: a shot is a rise across the whole spectrum within a few
//!   milliseconds that then falls away as noise. Measured every millisecond in
//!   seven bands (`Listening`), which also hears doors, knocks and clicks.
//! - **What**: a small sound classifier (two EfficientATs, MobileNets taught on
//!   AudioSet, github.com/fschmid56/EfficientAT, MIT, Florian Schmid; their
//!   gunfire classes averaged, in one 3.7 MB file) says how much the two
//!   seconds around an attack sound like gunfire. It also hears it in a
//!   helicopter's radio, which has no attacks.
//!
//! A stretch is gunfire where both agree (`bursts`). Tried on 24 h of the
//! team's bodycam, dashcam and finished videos (Dec 22, about half of them
//! other copies of the same footage): nothing else taken for gunfire, and two
//! scenes missed that the transcript tags. A lone shot is only `sure` beside
//! others, or where the transcript says gunfire too.
//!
//! One decode, as it comes: the classifier runs only around the attacks.
//! Kept as `<cache>/<media key>/gunfire-v1.json`.

use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;
use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use serde::{Deserialize, Serialize};
use tract_onnx::prelude::*;

/// The analysis's file name; another method is another version.
const FILE: &str = "gunfire-v1.json";
const MODEL: &[u8] = include_bytes!("../models/gunfire_efficientat.onnx");
const RATE: usize = 32_000;
/// Samples a millisecond.
const STEP: usize = RATE / 1000;

/// Attacks this far apart (seconds) are one stretch of gunfire.
const TOGETHER: f64 = 3.0;
/// The least the classifier gives an attack for it to be a shot at all: with
/// support (a tag, or surer gunfire within `NEAR`), and on its own.
const LEAST: f32 = 0.10;
const ALONE: f32 = 0.12;
/// Two attacks are enough, or one with support, when it's this sure.
const SURE: f32 = 0.25;
/// Where the transcript has a gunfire tag, this is enough.
const TAGGED: f32 = 0.05;
const NEAR: f64 = 15.0;
/// A transcript's tag is this loose (seconds).
const TAG_SLACK: f64 = 1.5;
/// A weaker attack this close to a strong one is another shot.
const BESIDE: f64 = 1.2;

/// A volley is one run of attacks this close (seconds): where part of it is sure, the rest is too, however little the
/// classifier gave it (it wavers in the middle of one), up to `REACH` either way.
const VOLLEY: f64 = 0.7;
const REACH: f64 = 5.0;

/// One shot: its attack, until when it rings (seconds of the file), how much
/// it sounds like gunfire (0–1), and whether its attack is clear by itself.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Shot {
    pub at: f64,
    pub to: f64,
    pub score: f32,
    pub strong: bool,
}

/// Shots together: the first's attack to the last's end.
#[derive(Clone, Debug, PartialEq)]
pub struct Burst {
    pub shots: Vec<Shot>,
    /// Gunfire, and not only something that may be.
    pub sure: bool,
}

/// Every stretch that is, or may be, gunfire. `tagged`: where the file's
/// transcript has a gunfire sound (seconds).
pub fn bursts(shots: &[Shot], tagged: &[(f64, f64)]) -> Vec<Burst> {
    let in_tag = |at: f64| {
        tagged
            .iter()
            .any(|(from, to)| (from - TAG_SLACK..=to + TAG_SLACK).contains(&at))
    };
    let mut groups: Vec<Vec<Shot>> = Vec::new();
    for shot in shots
        .iter()
        .filter(|shot| shot.strong && shot.score >= if in_tag(shot.at) { TAGGED } else { LEAST })
    {
        match groups.last_mut() {
            Some(group)
                if group
                    .last()
                    .is_some_and(|last| shot.at - last.at <= TOGETHER) =>
            {
                group.push(*shot);
            }
            _ => groups.push(vec![*shot]),
        }
    }
    let span = |group: &[Shot]| {
        let first = group.first().map_or(0.0, |shot| shot.at);
        (first, group.last().map_or(first, |shot| shot.at))
    };
    let score = |group: &[Shot]| group.iter().map(|shot| shot.score).fold(0.0, f32::max);
    // On its own first; what's near one of those is then judged with it.
    let alone: Vec<bool> = groups
        .iter()
        .map(|group| {
            group.iter().any(|shot| in_tag(shot.at))
                || (group.len() >= 3 && score(group) >= ALONE)
                || (group.len() == 2 && score(group) >= SURE)
        })
        .collect();
    let certain: Vec<(f64, f64)> = groups
        .iter()
        .zip(&alone)
        .filter(|(_, alone)| **alone)
        .map(|(group, _)| span(group))
        .collect();
    let mut out: Vec<Burst> = Vec::new();
    for (group, alone) in groups.iter().zip(alone) {
        let (from, to) = span(group);
        let near = certain
            .iter()
            .any(|(first, last)| from - last <= NEAR && first - to <= NEAR);
        let sure = alone || near && (group.len() >= 3 || score(group) >= SURE);
        let (first, last) = if sure {
            volley(shots, from, to)
        } else {
            (from, to)
        };
        let mine = |shot: &&Shot| {
            (first..=last).contains(&shot.at)
                || (!shot.strong && (from - BESIDE..=to + BESIDE).contains(&shot.at))
        };
        let mine: Vec<Shot> = shots.iter().filter(mine).copied().collect();
        // Two stretches of one volley are one.
        let end = out
            .last()
            .and_then(|before| before.shots.last())
            .map_or(f64::MIN, |shot| shot.at);
        match out.last_mut() {
            Some(before) if mine.first().is_some_and(|shot| shot.at <= end) => {
                before.sure |= sure;
                before
                    .shots
                    .extend(mine.into_iter().filter(|shot| shot.at > end));
            }
            _ => out.push(Burst { shots: mine, sure }),
        }
    }
    out
}

/// How far the run of attacks that `from`–`to` is part of goes on either way.
fn volley(shots: &[Shot], from: f64, to: f64) -> (f64, f64) {
    let (mut first, mut last) = (from, to);
    for shot in shots.iter().rev().filter(|shot| shot.at < from) {
        if first - shot.at > VOLLEY || from - shot.at > REACH {
            break;
        }
        first = shot.at;
    }
    for shot in shots.iter().filter(|shot| shot.at > to) {
        if shot.at - last > VOLLEY || shot.at - to > REACH {
            break;
        }
        last = shot.at;
    }
    (first, last)
}

type Known = Mutex<HashMap<String, Arc<Vec<Shot>>>>;

fn memory() -> &'static Known {
    static MEMORY: OnceLock<Known> = OnceLock::new();
    MEMORY.get_or_init(Default::default)
}

/// The shots heard in the file, if it's been gone over already.
pub fn known(path: &Path) -> Option<Arc<Vec<Shot>>> {
    let key = crate::media::media_key(path);
    if let Some(found) = memory().lock().get(&key) {
        return Some(Arc::clone(found));
    }
    let bytes = std::fs::read(crate::util::media_cache(path)?.join(FILE)).ok()?;
    let shots = Arc::new(serde_json::from_slice::<Vec<Shot>>(&bytes).ok()?);
    memory().lock().insert(key, Arc::clone(&shots));
    Some(shots)
}

/// The shots in the file at `path`, gone over now when it hasn't been. Slow
/// the first time (seconds for an hour of sound), one file at a time.
pub fn shots(path: &Path) -> Result<Arc<Vec<Shot>>, String> {
    static WORKING: Mutex<()> = Mutex::new(());
    if let Some(found) = known(path) {
        return Ok(found);
    }
    let _working = WORKING.lock();
    if let Some(found) = known(path) {
        return Ok(found);
    }
    let made = Arc::new(crate::log::time_on(
        "audio",
        "audio: gunfire",
        &path.to_string_lossy(),
        || analyse(path),
    )?);
    if let Some(dir) = crate::util::media_cache(path) {
        let kept = std::fs::create_dir_all(&dir)
            .map_err(|error| error.to_string())
            .and_then(|()| serde_json::to_vec(&*made).map_err(|error| error.to_string()))
            .and_then(|bytes| {
                crate::util::write_atomic(&dir.join(FILE), &bytes)
                    .map_err(|error| error.to_string())
            });
        if let Err(error) = kept {
            crate::log::warn(
                "audio",
                format!("keeping the gunfire of {}: {error}", path.display()),
            );
        }
    }
    memory()
        .lock()
        .insert(crate::media::media_key(path), Arc::clone(&made));
    Ok(made)
}

fn analyse(path: &Path) -> Result<Vec<Shot>, String> {
    let mut listening = Listening::new();
    decode(&crate::media::analysis_input(path), |block| {
        listening.push(block)
    })?;
    listening.finish()
}

/// Streams the first sound of the file as mono samples at `RATE`, a second at a
/// time, until `take` fails. In 16 bits, which stops at full scale and halves a
/// stereo sum: as floats a loud AAC came to 2.5 times full scale, and against
/// that peak the shots beside it counted as too quiet.
fn decode(path: &Path, mut take: impl FnMut(&[f32]) -> Result<(), String>) -> Result<(), String> {
    let mut command = crate::util::ffmpeg_command();
    crate::util::background_command(&mut command);
    let mut child = command
        .args(["-hide_banner", "-loglevel", "error", "-nostdin"])
        .args(["-protocol_whitelist", crate::util::protocols(path)])
        .args(crate::util::url_args(path))
        .arg("-i")
        .arg(path)
        .args(["-map", "0:a:0", "-ac", "1", "-ar", "32000"])
        .args(["-c:a", "pcm_s16le", "-f", "s16le", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("ffmpeg: {error}"))?;
    let mut stdout = child.stdout.take().ok_or("ffmpeg stdout")?;
    let mut bytes = vec![0_u8; RATE * 2];
    let mut heard = false;
    let read = loop {
        // Whole seconds (the last one shorter).
        let mut filled = 0;
        let read = loop {
            match stdout.read(bytes.get_mut(filled..).unwrap_or_default()) {
                Ok(0) => break Ok(()),
                Ok(count) => filled += count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => break Err(format!("reading {}: {error}", path.display())),
            }
        };
        let block: Vec<f32> = bytes
            .get(..filled)
            .unwrap_or_default()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|sample| f32::from(i16::from_le_bytes(*sample)) / 32768.0)
            .collect();
        heard |= !block.is_empty();
        let read = read.and_then(|()| take(&block));
        if read.is_err() || filled < bytes.len() {
            break read;
        }
    };
    if read.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|error| format!("ffmpeg: {error}"))?;
    read?;
    // Cut short is not heard: kept, it would say the rest has no gunfire.
    if !status.success() {
        let said = if heard { "all of " } else { "" };
        return Err(format!("couldn't hear {said}{}", path.display()));
    }
    Ok(())
}

fn db(power: f32) -> f32 {
    10.0 * (1e-10 + power).log10()
}

// ---------------------------------------------------------------------------
// When: attacks across the spectrum.

/// The 4 ms looked through each millisecond, and the bands it adds up:
/// 250 Hz a bin, roughly an octave a band, each with one vote in the attack.
const FRAME: usize = 128;
const BANDS: [(usize, usize); 7] = [
    (1, 4),
    (4, 8),
    (8, 14),
    (14, 22),
    (22, 32),
    (32, 44),
    (44, 56),
];

/// The four levels (dB) of a millisecond: the bands' average, the high and the
/// low ones, and how flat the spectrum is (0: noise; far below: a tone).
type Levels = [f32; 4];

struct Spectra {
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    frame: Vec<Complex32>,
    scratch: Vec<Complex32>,
}

impl Spectra {
    fn new() -> Self {
        let fft = FftPlanner::new().plan_fft_forward(FRAME);
        let scratch = vec![Complex32::default(); fft.get_inplace_scratch_len()];
        Self {
            fft,
            window: hann(FRAME),
            frame: vec![Complex32::default(); FRAME],
            scratch,
        }
    }

    /// The levels of `FRAME` samples.
    fn levels(&mut self, samples: &[f32]) -> Levels {
        for ((into, sample), weight) in self.frame.iter_mut().zip(samples).zip(&self.window) {
            *into = Complex32::new(sample * weight, 0.0);
        }
        self.fft
            .process_with_scratch(&mut self.frame, &mut self.scratch);
        let mut power = [0_f32; FRAME / 2];
        for (into, bin) in power.iter_mut().zip(&self.frame) {
            *into = bin.norm_sqr() / 3072.0;
        }
        let sum = |(from, to): (usize, usize)| -> f32 {
            power.get(from..to).unwrap_or_default().iter().sum()
        };
        let broad = BANDS.iter().take(6).map(|band| db(sum(*band))).sum::<f32>() / 6.0;
        let middle = power.get(3..32).unwrap_or_default();
        let count = middle.len() as f32;
        let flat = middle.iter().map(|power| db(*power)).sum::<f32>() / count
            - db(middle.iter().sum::<f32>() / count);
        [broad, db(sum((8, 56))), db(sum((1, 8))), flat]
    }
}

/// A symmetric Hann window.
fn hann(length: usize) -> Vec<f32> {
    let last = (length.max(2) - 1) as f64;
    (0..length)
        .map(|at| (0.5 - 0.5 * (std::f64::consts::TAU * at as f64 / last).cos()) as f32)
        .collect()
}

/// A possible attack, as heard before the file's loudest sample is known:
/// levels in dB, averaged over milliseconds from it.
#[derive(Clone, Copy)]
struct Heard {
    /// Milliseconds into the file, and until when it rings.
    at: usize,
    end: usize,
    strength: f32,
    /// How much louder it is than just before (15 ms), and than before that (45 ms).
    fast: f32,
    slow: f32,
    /// The bands, the high ones, the low ones and the flatness over its first 15 ms.
    early: Levels,
    /// The bands' and the flatness's 15–40 ms, the bands' 40–70, 75–125 and the 95 before.
    body: f32,
    body_flat: f32,
    later: f32,
    after: f32,
    before: f32,
}

impl Heard {
    /// Its levels under a loudest sample of `loudest` dB.
    fn against(&self, loudest: f32) -> Self {
        let [level, high, low, flat] = self.early;
        Self {
            strength: self.strength - 0.45 * loudest,
            early: [level - loudest, high - loudest, low - loudest, flat],
            body: self.body - loudest,
            later: self.later - loudest,
            after: self.after - loudest,
            before: self.before - loudest,
            ..*self
        }
    }
}

/// An attack that may be a shot.
#[derive(Clone, Copy, Debug)]
struct Attack {
    at: usize,
    end: usize,
    strong: bool,
}

/// Milliseconds an attack is judged by, before and after it.
const PAST: usize = 95;
const AHEAD: usize = 125;
/// And its ringing: what was heard before it, and how long it may last.
const TAIL_PAST: usize = 750;
const TAIL_MOST: usize = 900;
/// The ringing's levels are averaged over this many milliseconds.
const EVEN: usize = 13;
/// The sound kept behind the last millisecond: a classifier's window that ends just past an attack.
const KEPT: usize = 4 * RATE;

/// A file being gone over.
struct Listening {
    spectra: Spectra,
    ear: Option<Ear>,
    /// The sound from sample `sound_from` on, after `FRAME / 2` of silence.
    sound: Vec<f32>,
    sound_from: usize,
    /// Running sums of the levels up to each millisecond, from `sums_from` on;
    /// and of the ringing (0.6 of the bands and 0.4 of the high ones).
    sums: Vec<[f64; 5]>,
    sums_from: usize,
    /// The strengths of the last two milliseconds, for peaks.
    last: [Option<f32>; 2],
    /// The loudest sample so far.
    peak: f32,
    heard: Vec<Heard>,
    /// How many of `heard` have their ends.
    ended: usize,
    /// The classifier's windows (`EVERY` apart) still to be heard, and what was.
    wanted: BTreeSet<usize>,
    scores: HashMap<usize, f32>,
}

impl Listening {
    fn new() -> Self {
        Self {
            spectra: Spectra::new(),
            ear: None,
            sound: vec![0.0; FRAME / 2],
            sound_from: 0,
            sums: vec![[0.0; 5]],
            sums_from: 0,
            last: [None; 2],
            peak: 0.0,
            heard: Vec::new(),
            ended: 0,
            wanted: BTreeSet::new(),
            scores: HashMap::new(),
        }
    }

    /// Milliseconds gone through.
    fn now(&self) -> usize {
        self.sums_from + self.sums.len() - 1
    }

    /// Samples there have been.
    fn samples(&self) -> usize {
        self.sound_from + self.sound.len() - FRAME / 2
    }

    fn push(&mut self, block: &[f32]) -> Result<(), String> {
        self.peak = block
            .iter()
            .fold(self.peak, |top, sample| top.max(sample.abs()));
        self.sound.extend_from_slice(block);
        loop {
            let from = self.now() * STEP - self.sound_from;
            let Some(frame) = self.sound.get(from..from + FRAME) else {
                break;
            };
            let [broad, high, low, flat] = self.spectra.levels(frame);
            let ringing = 0.6 * broad + 0.4 * high;
            let mut sum = self.sums.last().copied().unwrap_or_default();
            for (sum, level) in sum.iter_mut().zip([broad, high, low, flat, ringing]) {
                *sum += f64::from(level);
            }
            self.sums.push(sum);
            self.judge();
        }
        self.score(false)?;
        self.end(false);
        // Only what the next attacks look back on is kept.
        let gone = self.sound.len().saturating_sub(KEPT + FRAME);
        self.sound.drain(..gone);
        self.sound_from += gone;
        let gone = self
            .sums
            .len()
            .saturating_sub(TAIL_PAST + 2 * TAIL_MOST + 100);
        self.sums.drain(..gone);
        self.sums_from += gone;
        Ok(())
    }

    /// The average of a level from millisecond `from` up to `to`.
    fn mean(&self, level: usize, from: usize, to: usize) -> f32 {
        let at = |ms: usize| {
            ms.checked_sub(self.sums_from)
                .and_then(|index| self.sums.get(index))
                .and_then(|sum| sum.get(level))
                .copied()
                .unwrap_or_default()
        };
        ((at(to) - at(from)) / (to.max(from + 1) - from) as f64) as f32
    }

    /// The millisecond that now has all it's judged by: kept when it's a peak.
    fn judge(&mut self) {
        let Some(now) = self.now().checked_sub(AHEAD).filter(|now| *now >= PAST) else {
            return;
        };
        let strength = self.strength(now);
        let [before, peak] = self.last;
        self.last = [peak, Some(strength)];
        let (Some(before), Some(peak)) = (before, peak) else {
            return;
        };
        if peak <= before || peak < strength {
            return;
        }
        let at = now - 1;
        let span = |level: usize, from: usize, to: usize| self.mean(level, at + from, at + to);
        let heard = Heard {
            at,
            end: at,
            strength: peak,
            fast: span(0, 1, 7) - self.mean(0, at - 15, at - 1),
            slow: span(0, 2, 17) - self.mean(0, at - 45, at - 3),
            early: [
                span(0, 1, 15),
                span(1, 1, 15),
                span(2, 1, 15),
                span(3, 1, 15),
            ],
            body: span(0, 15, 40),
            body_flat: span(3, 15, 40),
            later: span(0, 40, 70),
            after: span(0, 75, 125),
            before: self.mean(0, at - 95, at - 15),
        };
        // The file's loudest sample may be still to come, and only makes this
        // one quieter against it: what isn't clear now never is.
        if clear(&heard.against(self.loudest())) {
            self.wanted
                .extend(around(at).filter(|window| !self.scores.contains_key(window)));
        }
        self.heard.push(heard);
    }

    fn strength(&self, at: usize) -> f32 {
        let fast = self.mean(0, at + 1, at + 7) - self.mean(0, at - 15, at - 1);
        let slow = self.mean(0, at + 2, at + 17) - self.mean(0, at - 45, at - 3);
        0.6 * fast + 0.4 * slow + 0.45 * self.mean(0, at + 1, at + 15)
    }

    /// The loudest sample so far, in dB.
    fn loudest(&self) -> f32 {
        20.0 * self.peak.max(1e-4).log10()
    }

    /// Asks the classifier of the windows that are in; at the end, of all of them.
    fn score(&mut self, last: bool) -> Result<(), String> {
        let samples = self.samples();
        // Whole windows in the file; a shorter one has its own, silence after it.
        let windows = samples.saturating_sub(HEARS).div_ceil(EVERY).max(1);
        while let Some(window) = self.wanted.first().copied() {
            if last && window >= windows {
                break;
            }
            if !last && window * EVERY + HEARS > samples {
                break;
            }
            self.wanted.pop_first();
            let from = (window * EVERY + FRAME / 2).saturating_sub(self.sound_from);
            let mut sound: Vec<f32> = self.sound.iter().skip(from).take(HEARS).copied().collect();
            sound.resize(HEARS, 0.0);
            let ear = match self.ear.take() {
                Some(ear) => ear,
                None => Ear::new()?,
            };
            let score = ear.score(&sound);
            self.ear = Some(ear);
            self.scores.insert(window, score?);
        }
        Ok(())
    }

    /// Finds until when the attacks ring that have been heard long enough.
    fn end(&mut self, last: bool) {
        let loudest = self.loudest();
        while let Some(heard) = self.heard.get(self.ended).copied() {
            if !last && heard.at + TAIL_MOST + EVEN > self.now() {
                break;
            }
            let peak = heard.against(loudest);
            if shaped(&peak) || clear(&peak) {
                let end = heard.at + self.rings(heard.at);
                if let Some(heard) = self.heard.get_mut(self.ended) {
                    heard.end = end;
                }
            }
            self.ended += 1;
        }
    }

    /// For how long an attack rings (ms): until its fall back towards what was
    /// heard before it has held for 24 ms.
    fn rings(&self, at: usize) -> usize {
        let level = |ms: usize| self.mean(4, ms - EVEN / 2, ms + EVEN / 2 + 1);
        let end = (at + TAIL_MOST).min(self.now().saturating_sub(EVEN));
        let peak = (at..(at + 55).min(end)).map(level).fold(f32::MIN, f32::max);
        let first = at.saturating_sub(TAIL_PAST).max(EVEN);
        let mut past: Vec<f32> = (first..at - 5).map(level).collect();
        past.sort_by(f32::total_cmp);
        let floor = past.get(past.len() * 15 / 100).copied().unwrap_or(-100.0);
        // At least 8 dB down, and in silence 20 is enough.
        let quiet = (floor + 3.0).max(peak - 20.0).min(peak - 8.0);
        let tail: Vec<bool> = (at + 40..end).map(|ms| level(ms) < quiet).collect();
        tail.windows(24)
            .position(|held| held.iter().filter(|below| **below).count() >= 22)
            .map_or(end.saturating_sub(at), |found| 40 + found + 15)
    }

    fn finish(mut self) -> Result<Vec<Shot>, String> {
        self.score(true)?;
        self.end(true);
        let loudest = self.loudest();
        let peaks: Vec<Heard> = self
            .heard
            .iter()
            .map(|heard| heard.against(loudest))
            .filter(|heard| heard.strength >= -13.0)
            .collect();
        let score = |at: usize| {
            around(at)
                .filter_map(|window| self.scores.get(&window).copied())
                .fold(0.0, f32::max)
        };
        let attacks = select(&apart(&peaks));
        let next = attacks.iter().skip(1).map(|next| next.at);
        let shots: Vec<Shot> = attacks
            .iter()
            .zip(next.chain([usize::MAX]))
            .map(|(attack, next)| Shot {
                at: attack.at as f64 / 1000.0,
                to: attack.end.min(next) as f64 / 1000.0,
                score: score(attack.at),
                strong: attack.strong,
            })
            .collect();
        // What's nowhere near gunfire (a door, a knock) isn't kept.
        let spans: Vec<(f64, f64)> = shots
            .iter()
            .filter(|shot| shot.score >= TAGGED)
            .map(|shot| volley(&shots, shot.at, shot.at))
            .collect();
        Ok(shots
            .into_iter()
            .filter(|shot| {
                let at = spans.partition_point(|(_, last)| *last < shot.at);
                spans.get(at).is_some_and(|(first, _)| *first <= shot.at)
            })
            .collect())
    }
}

/// Only the strongest of peaks closer than 30 ms.
fn apart(peaks: &[Heard]) -> Vec<Heard> {
    let mut order: Vec<usize> = (0..peaks.len()).collect();
    let strength = |index: &usize| peaks.get(*index).map_or(0.0, |peak| peak.strength);
    order.sort_by(|a, b| strength(b).total_cmp(&strength(a)).then(b.cmp(a)));
    let mut gone = vec![false; peaks.len()];
    for index in order {
        let Some(peak) = peaks
            .get(index)
            .filter(|_| !gone.get(index).copied().unwrap_or(true))
        else {
            continue;
        };
        let near = |other: &Heard| other.at.abs_diff(peak.at) < 30;
        let below = peaks.iter().zip(&mut gone).take(index).rev();
        for (_, gone) in below.take_while(|(other, _)| near(other)) {
            *gone = true;
        }
        let above = peaks.iter().zip(&mut gone).skip(index + 1);
        for (_, gone) in above.take_while(|(other, _)| near(other)) {
            *gone = true;
        }
    }
    peaks
        .iter()
        .zip(gone)
        .filter(|(_, gone)| !gone)
        .map(|(peak, _)| *peak)
        .collect()
}

/// The peaks that sound like shots (levels in dB under the file's loudest
/// sample): clear ones, and weaker ones close beside a clear one as loud.
fn select(peaks: &[Heard]) -> Vec<Attack> {
    let strong: Vec<bool> = peaks.iter().map(clear).collect();
    let mut kept: Vec<(Attack, f32)> = Vec::new();
    for (index, peak) in peaks.iter().enumerate() {
        let strong_here = strong.get(index).copied().unwrap_or(false);
        let beside = || {
            let as_loud = |(other, strong): (&Heard, &bool)| {
                *strong && (other.early[0] - peak.early[0]).abs() < 6.0
            };
            let near = |(other, _): &(&Heard, &bool)| other.at.abs_diff(peak.at) < 1200;
            let around = || peaks.iter().zip(&strong);
            around().take(index).rev().take_while(near).any(as_loud)
                || around().skip(index + 1).take_while(near).any(as_loud)
        };
        if !(strong_here || weaker(peak) && beside()) {
            continue;
        }
        let attack = Attack {
            at: peak.at,
            end: peak.end,
            strong: strong_here,
        };
        let score = peak.fast + peak.slow + peak.early[0] + peak.body;
        match kept.last_mut() {
            Some((last, best)) if peak.at - last.at < 80 => {
                if score > *best {
                    (*last, *best) = (attack, score);
                }
            }
            _ => kept.push((attack, score)),
        }
    }
    kept.into_iter().map(|(attack, _)| attack).collect()
}

/// Loud and broad enough, still sounding after 15 ms, and noise rather than a
/// voice: not a thin click, a held vowel, a hiss or a slow swell.
fn shaped(peak: &Heard) -> bool {
    let [level, high, low, flat] = peak.early;
    level >= -32.0
        && low >= -23.0
        && high >= -26.0
        && peak.body >= -34.0
        && peak.body >= level - 7.0
        && peak.body < level + 6.0
        && flat + peak.body_flat >= -17.0
        && flat >= -9.5
        && peak.body_flat >= -10.0
        && low - high <= 12.0
        && high - low <= 9.0
}

fn clear(peak: &Heard) -> bool {
    let [level, high, _, _] = peak.early;
    let sharp = shaped(peak)
        && peak.fast >= 7.0
        && peak.slow >= 8.0
        && level - peak.before > 6.0
        && peak.later < level + 6.0
        && (level >= -28.0 || peak.slow >= 15.0);
    // A bass-heavy one only with a steep rise and fall.
    let heavy = peak.fast > 22.0
        && peak.slow > 20.0
        && level > -28.0
        && peak.body > level - 6.0
        && peak.body < level + 3.0
        && high > -24.0
        && peak.body_flat > -11.0
        && peak.after < level - 4.0;
    sharp || heavy
}

/// One that counts only beside a clear one: over the last one's ringing.
fn weaker(peak: &Heard) -> bool {
    let [level, _, low, flat] = peak.early;
    let loud = level >= -16.0
        && peak.body >= -16.0
        && peak.later >= -17.0
        && peak.fast >= 3.0
        && peak.slow >= 3.0;
    let small = flat >= -7.0
        && peak.body_flat >= -8.0
        && peak.fast >= 3.0
        && peak.slow >= 2.0
        && peak.fast + peak.slow >= 8.0
        && level >= -28.0
        && low >= -22.0
        && peak.after < level - 1.0;
    shaped(peak) && (loud || small)
}

// ---------------------------------------------------------------------------
// What: the classifier around the attacks.

/// The classifier hears two seconds, asked every half.
const HEARS: usize = 2 * RATE;
const EVERY: usize = RATE / 2;
const MELS: usize = 128;
const COLUMNS: usize = 200;
const MEL_FFT: usize = 1024;

/// The classifier's windows that hear the millisecond `at` (and half a second either side).
fn around(at: usize) -> std::ops::RangeInclusive<usize> {
    at.saturating_sub(2500).div_ceil(500)..=(at + 500) / 500
}

/// The classifier and the picture of the sound it was taught on: 128 mel bands
/// every 10 ms (Kaldi's, 0–15 kHz), after a pre-emphasis.
struct Ear {
    plan: Arc<TypedRunnableModel>,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    /// Each band's first bin and the bins' weights.
    bands: Vec<(usize, Vec<f32>)>,
}

impl Ear {
    fn new() -> Result<Self, String> {
        static PLAN: Mutex<Option<Arc<TypedRunnableModel>>> = Mutex::new(None);
        let mut kept = PLAN.lock();
        let plan = match kept.as_ref() {
            Some(plan) => Arc::clone(plan),
            None => {
                let made = tract_onnx::onnx()
                    .model_for_read(&mut std::io::Cursor::new(MODEL))
                    .and_then(|model| {
                        model.with_input_fact(0, f32::fact([1, 1, MELS, COLUMNS]).into())
                    })
                    .and_then(|model| model.into_optimized())
                    .and_then(|model| model.into_runnable())
                    .map_err(|error| format!("the gunfire model: {error}"))?;
                *kept = Some(Arc::clone(&made));
                made
            }
        };
        Ok(Self {
            plan,
            fft: FftPlanner::new().plan_fft_forward(MEL_FFT),
            window: hann(800),
            bands: mel_bands(),
        })
    }

    /// How much two seconds of sound are like gunfire, 0–1.
    fn score(&self, sound: &[f32]) -> Result<f32, String> {
        let input: Tensor =
            tract_ndarray::Array4::from_shape_vec((1, 1, MELS, COLUMNS), self.picture(sound))
                .map_err(|error| error.to_string())?
                .into();
        let outputs = self
            .plan
            .run(tvec!(input.into()))
            .map_err(|error| format!("the gunfire model: {error}"))?;
        let view = outputs
            .first()
            .ok_or("the gunfire model gave nothing")?
            .to_plain_array_view::<f32>()
            .map_err(|error| error.to_string())?;
        view.iter()
            .next()
            .copied()
            .ok_or_else(|| "the gunfire model gave nothing".to_owned())
    }

    /// The bands' rows of columns.
    fn picture(&self, sound: &[f32]) -> Vec<f32> {
        let sharp: Vec<f32> = sound
            .windows(2)
            .map(|pair| match pair {
                [before, now] => now - 0.97 * before,
                _ => 0.0,
            })
            .collect();
        let last = sharp.len().saturating_sub(1);
        let mut out = vec![0.0; MELS * COLUMNS];
        let mut frame = vec![Complex32::default(); MEL_FFT];
        let mut scratch = vec![Complex32::default(); self.fft.get_inplace_scratch_len()];
        for column in 0..COLUMNS {
            frame.fill(Complex32::default());
            // Centred on the column's sample, the sound mirrored at its ends.
            let from = column as isize * 320 - 400;
            let weighted = frame.iter_mut().skip(112).zip(&self.window).enumerate();
            for (at, (into, weight)) in weighted {
                let sample = (from + at as isize).unsigned_abs();
                let sample = if sample > last {
                    (2 * last).saturating_sub(sample)
                } else {
                    sample
                };
                into.re = sharp.get(sample).copied().unwrap_or(0.0) * weight;
            }
            self.fft.process_with_scratch(&mut frame, &mut scratch);
            for (row, (first, weights)) in self.bands.iter().enumerate() {
                let power: f32 = frame
                    .iter()
                    .skip(*first)
                    .zip(weights)
                    .map(|(bin, weight)| bin.norm_sqr() * weight)
                    .sum();
                if let Some(into) = out.get_mut(row * COLUMNS + column) {
                    *into = ((power + 1e-5).ln() + 4.5) / 5.0;
                }
            }
        }
        out
    }
}

/// Kaldi's mel filters: triangles evenly apart in mels.
fn mel_bands() -> Vec<(usize, Vec<f32>)> {
    let mel = |hertz: f64| 1127.0 * (1.0 + hertz / 700.0).ln();
    let step = mel(15_000.0) / (MELS + 1) as f64;
    (0..MELS)
        .map(|band| {
            let left = band as f64 * step;
            let weight = |bin: usize| {
                let at = mel(bin as f64 * RATE as f64 / MEL_FFT as f64);
                ((at - left) / step).min((left + 2.0 * step - at) / step)
            };
            let first = (0..MEL_FFT / 2).find(|bin| weight(*bin) > 0.0).unwrap_or(0);
            let weights = (first..MEL_FFT / 2)
                .map(weight)
                .take_while(|weight| *weight > 0.0)
                .map(|weight| weight as f32)
                .collect();
            (first, weights)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Noise that's the same every time, -1 to 1.
    fn noise(seed: &mut u32) -> f32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        *seed as f32 / u32::MAX as f32 * 2.0 - 1.0
    }

    /// A quiet room with, at each second of `shots`, a crack and its ringing: noise that falls 20 dB in ~140 ms.
    fn shooting(seconds: usize, shots: &[f64]) -> Vec<f32> {
        let mut seed = 77;
        let mut out: Vec<f32> = (0..seconds * RATE)
            .map(|_| noise(&mut seed) * 0.003)
            .collect();
        for shot in shots {
            let from = (shot * RATE as f64) as usize;
            for (at, sample) in out.iter_mut().skip(from).take(RATE / 2).enumerate() {
                let fall = (-(at as f32) / (0.06 * RATE as f32)).exp();
                *sample += noise(&mut seed) * 0.9 * fall;
            }
        }
        out
    }

    fn heard(sound: &[f32], block: usize) -> Vec<Shot> {
        let mut listening = Listening::new();
        for block in sound.chunks(block) {
            listening.push(block).unwrap();
        }
        listening.finish().unwrap()
    }

    #[test]
    fn shots_are_timed_to_the_millisecond_however_the_sound_comes() {
        let at = [3.0, 3.35, 3.7, 4.1, 9.25];
        let sound = shooting(12, &at);
        let shots = heard(&sound, RATE);
        assert_eq!(shots.len(), at.len(), "{shots:?}");
        for (shot, at) in shots.iter().zip(at) {
            assert!((shot.at - at).abs() <= 0.004, "{} for {at}", shot.at);
            let rang = shot.to - shot.at;
            assert!((0.05..0.35).contains(&rang), "{at} rang {rang}");
            assert!(shot.strong && shot.score > ALONE, "{shot:?}");
        }
        assert_eq!(shots, heard(&sound, 7001));
        let bursts = bursts(&shots, &[]);
        assert_eq!(bursts.len(), 2);
        assert!(bursts[0].sure && bursts[0].shots.len() == 4);
    }

    #[test]
    fn a_tone_a_hum_and_silence_are_no_shots() {
        let beep: Vec<f32> = (0..6 * RATE)
            .map(|at| {
                let on = (at / RATE) % 2 == 1;
                let wave = (at as f32 * 1000.0 * std::f32::consts::TAU / RATE as f32).sin();
                if on {
                    wave * 0.5
                } else {
                    0.0
                }
            })
            .collect();
        assert_eq!(heard(&beep, RATE), []);
        assert_eq!(heard(&vec![0.0; 3 * RATE], RATE), []);
        assert_eq!(heard(&[], RATE), []);
        assert_eq!(heard(&[0.4; 900], RATE), []);
    }

    fn shot(at: f64, score: f32) -> Shot {
        Shot {
            at,
            to: at + 0.2,
            score,
            strong: true,
        }
    }

    fn sure(shots: &[Shot], tagged: &[(f64, f64)]) -> Vec<bool> {
        bursts(shots, tagged)
            .iter()
            .map(|burst| burst.sure)
            .collect()
    }

    #[test]
    fn a_burst_is_sure_and_a_lone_shot_needs_support() {
        let three = [shot(10.0, 0.13), shot(10.4, 0.13), shot(12.0, 0.12)];
        assert_eq!(sure(&three, &[]), [true]);
        assert_eq!(sure(&three[..2], &[]), [false], "two, barely");
        assert_eq!(sure(&[shot(5.0, 0.3), shot(6.0, 0.2)], &[]), [true]);
        // A radio's squawk or a door scores high too, once.
        assert_eq!(sure(&[shot(50.0, 0.67)], &[]), [false]);
        assert_eq!(sure(&[shot(50.0, 0.06)], &[(49.0, 52.0)]), [true]);
        let mut beside = three.to_vec();
        beside.extend([shot(20.0, 0.3), shot(26.0, 0.12), shot(60.0, 0.5)]);
        assert_eq!(sure(&beside, &[]), [true, true, false, false]);
        assert_eq!(sure(&[shot(50.0, 0.04)], &[]), [] as [bool; 0]);
    }

    #[test]
    fn a_weaker_shot_comes_with_the_clear_ones_beside_it() {
        let weak = Shot {
            strong: false,
            ..shot(13.0, 0.13)
        };
        let far = Shot {
            strong: false,
            ..shot(20.0, 0.13)
        };
        let shots = [shot(10.0, 0.2), shot(11.0, 0.2), shot(12.0, 0.2), weak, far];
        let found = bursts(&shots, &[]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].shots.len(), 4);
    }

    #[test]
    fn the_rest_of_a_volley_comes_with_its_sure_part() {
        // Every 0.4 s from 10 s; the classifier only gave the middle anything.
        let mut shots: Vec<Shot> = (0..12)
            .map(|at| {
                shot(
                    10.0 + f64::from(at) * 0.4,
                    if (4..8).contains(&at) { 0.3 } else { 0.0 },
                )
            })
            .collect();
        shots.push(shot(16.0, 0.0));
        let found = bursts(&shots, &[]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].shots, shots[..12]);
        // A volley with two sure parts is one stretch; and one on for minutes isn't followed past `REACH`.
        for shot in &mut shots[9..12] {
            shot.score = 0.3;
        }
        assert_eq!(bursts(&shots, &[]).len(), 1);
        let long: Vec<Shot> = (0..100)
            .map(|at| shot(f64::from(at) * 0.5, if at < 3 { 0.3 } else { 0.0 }))
            .collect();
        let found = bursts(&long, &[]);
        assert_eq!(found[0].shots.last().map(|shot| shot.at), Some(6.0));
        // One that only may be gunfire takes nothing with it.
        shots.iter_mut().for_each(|shot| shot.score = 0.0);
        shots[5].score = 0.2;
        let found = bursts(&shots, &[]);
        assert_eq!((found[0].sure, found[0].shots.len()), (false, 1));
    }

    /// The bands as torchaudio's Kaldi filters have them, which the classifier was taught with.
    #[test]
    fn the_mel_bands_are_kaldis() {
        let bands = mel_bands();
        assert_eq!(bands.len(), MELS);
        assert!(bands.iter().any(|(_, weights)| !weights.is_empty()));
        let (first, weights) = &bands[127];
        assert!((*first + weights.len()).abs_diff(480) <= 1, "to 15 kHz");
    }
}
