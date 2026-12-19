//! A time on the camera's own clock, as the footage's seconds (camera_clock.ts). Bodycam, dashcam and interview-room
//! footage carries its clock burned into the picture ("2023-05-14 T14:32:05 Z AXON BODY 3 X81234567", "Room 1
//! 05/04/22 12:03:42"); `find_camera_time` says where a time the person gives shows, exact to the frame.
//!
//! It reads the clock with the words-on-screen reader Edit already has (`edit_engine::screen_text`):
//!   1. where it is: a few frames' words (screen_text's 960-wide reads, kept and shared with the audit's), the lines
//!      that read as a clock; else the picture's top and bottom bands at the file's own size;
//!   2. a coarse pass over the file, only that corner (`read_at`): clock = source + offset, one offset per continuous
//!      stretch, a jump in the offset being a cut (compilations and excerpts);
//!   3. the asked time's stretch, then the frame where that second begins, narrowed 7 frames a round around it.
//!
//! Every read is kept with the media (`camera-clock-v1.json` in its cache dir), so a second ask of the same file reads
//! only around its answer. One ask reads 600 frames at most, over every file. Reads run off the async workers; tests
//! stand in for the engine's reads (`stand_in`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, LazyLock};

use edit_core::{Media, MediaKind, Project};
use edit_engine::screen_text::{Seen, Texts};
use parking_lot::{Mutex, RwLock};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::diag;
use crate::mcp::registry::{text, Answer as ToolAnswer, ToolCall};
use crate::mcp::stable_stringify;
use crate::watch::js;

#[allow(clippy::expect_used)]
fn pattern(text: &str) -> Regex {
    // The patterns are constants: one that doesn't compile is a bug the first test that reaches it catches.
    Regex::new(text).expect("a constant pattern")
}

/// The file in the media's cache dir; a new method is a new file.
const FILE: &str = "camera-clock-v1.json";
/// Seconds of a file looked at to find its clock (shares of its length).
const LOCATE_AT: [f64; 5] = [0.1, 0.3, 0.5, 0.7, 0.9];
/// Where a clock the 960-wide read missed is looked for: the picture's top and bottom.
const BANDS: [[f64; 4]; 2] = [[0.0, 0.0, 1.0, 0.2], [0.0, 0.8, 1.0, 1.0]];
/// The coarse pass: at most this many frames, at least this many seconds apart.
const COARSE_MOST: f64 = 60.0;
const COARSE_LEAST_STEP: f64 = 3.0;
/// Two reads are the same stretch when their offsets (clock − source) differ by at most this.
const SAME: f64 = 1.5;
/// Frames read at once while narrowing to the frame a second begins.
const NARROW: i64 = 7;
/// Rounds of filling in gaps where a stretch nobody has read could hide, and the frames a round.
const FILL_ROUNDS: usize = 3;
const FILL_MOST: usize = 60;
/// The most frames one ask reads, over every file.
const READ_MOST: i64 = 600;

type Box4 = [f64; 4];

// ── The engine's reads, for tests to stand in for ──

/// What reads the words on screen (screen_text.rs).
pub trait Reads: Send + Sync {
    /// The words in `region` of the frames at `times` (seconds), at the file's own size.
    fn read_at(
        &self,
        input: &Path,
        size: (u32, u32),
        fps: f64,
        region: Box4,
        times: &[f64],
    ) -> Result<Vec<Vec<Seen>>, String>;
    /// screen_text's 960-wide words at whole seconds (kept with the file, shared with the audit).
    fn detect(
        &self,
        input: &Path,
        size: (u32, u32),
        seconds: &BTreeSet<i64>,
    ) -> Result<Texts, String>;
    /// What screen_text has kept of the file.
    fn cached(&self, input: &Path) -> Option<Texts>;
}

struct Engine;

impl Reads for Engine {
    fn read_at(
        &self,
        input: &Path,
        size: (u32, u32),
        fps: f64,
        region: Box4,
        times: &[f64],
    ) -> Result<Vec<Vec<Seen>>, String> {
        edit_engine::screen_text::read_at(input, size, fps, region, times)
    }

    fn detect(
        &self,
        input: &Path,
        size: (u32, u32),
        seconds: &BTreeSet<i64>,
    ) -> Result<Texts, String> {
        edit_engine::screen_text::detect(input, size, seconds)
    }

    fn cached(&self, input: &Path) -> Option<Texts> {
        edit_engine::screen_text::cached(input)
    }
}

static READS: LazyLock<RwLock<Arc<dyn Reads>>> = LazyLock::new(|| RwLock::new(Arc::new(Engine)));

/// Tests: reads the words on screen through `reads` (None: the engine again), and forgets what's kept in memory.
pub fn stand_in(reads: Option<Arc<dyn Reads>>) {
    *READS.write() = reads.unwrap_or_else(|| Arc::new(Engine));
    KNOWN.lock().clear();
}

pub(crate) fn reads() -> Arc<dyn Reads> {
    Arc::clone(&READS.read())
}

// ── Reading a clock ──

/// A clock as shown: the day of its date (days since 1970-01-01; None when it shows none) and the second of the day.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clock {
    pub day: Option<i64>,
    pub second: i64,
    /// The second was given (a clock always shows it; an asked time may stop at the minute).
    pub seconds: bool,
}

const MONTHS: [&str; 12] = [
    "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
];

fn digit_or_colon(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_ascii_digit() || c == ':')
}

fn digit(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_ascii_digit())
}

/// OCR's usual slips in numbers: O for 0, l, I or | for 1, ; for :.
fn cleaned(text: &str) -> String {
    let mut out: Vec<char> = text.to_uppercase().replace(';', ":").chars().collect();
    for _ in 0..2 {
        let was = out.clone();
        let at = |i: isize| -> Option<char> {
            usize::try_from(i).ok().and_then(|i| was.get(i).copied())
        };
        for (i, c) in out.iter_mut().enumerate() {
            let i = i as isize;
            if *c == 'O' && (digit_or_colon(at(i - 1)) || digit_or_colon(at(i + 1))) {
                *c = '0';
            }
        }
        let was = out.clone();
        let at = |i: isize| -> Option<char> {
            usize::try_from(i).ok().and_then(|i| was.get(i).copied())
        };
        for (i, c) in out.iter_mut().enumerate() {
            let i = i as isize;
            if !matches!(*c, 'L' | 'I' | '|') {
                continue;
            }
            let after_digit = digit_or_colon(at(i - 1));
            let after_mark = digit(at(i - 2))
                && at(i - 1).is_some_and(|c| matches!(c, '.' | '\'' | '’'))
                && digit(at(i + 1));
            let before_digits = digit_or_colon(at(i + 1)) && digit(at(i + 2));
            if after_digit || after_mark || before_digits {
                *c = '1';
            }
        }
    }
    out.into_iter().collect()
}

/// Days since 1970-01-01 of a civil date.
pub(crate) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The civil date of a day number.
pub(crate) fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

fn day_of(year: i64, month: i64, day: i64) -> Option<i64> {
    let year = if year < 100 { year + 2000 } else { year };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || !(1990..=2100).contains(&year) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    (civil_from_days(days) == (year, month, day)).then_some(days)
}

fn number(text: &str) -> i64 {
    text.parse().unwrap_or(0)
}

/// `(\d{1,2})([-/.])(\d{1,2})\2(\d{4}|\d{2})(?!\d)`, as a backtracking engine finds it first.
fn short_date(text: &str) -> Option<(i64, char, i64, i64)> {
    let chars: Vec<char> = text.chars().collect();
    let digits_at = |from: usize, count: usize| -> Option<String> {
        let part: String = chars.get(from..from + count)?.iter().collect();
        part.chars().all(|c| c.is_ascii_digit()).then_some(part)
    };
    for start in 0..chars.len() {
        for first in [2, 1] {
            let Some(a) = digits_at(start, first) else {
                continue;
            };
            let at = start + first;
            let Some(sep) = chars
                .get(at)
                .copied()
                .filter(|c| matches!(c, '-' | '/' | '.'))
            else {
                continue;
            };
            for second in [2, 1] {
                let Some(b) = digits_at(at + 1, second) else {
                    continue;
                };
                let next = at + 1 + second;
                if chars.get(next) != Some(&sep) {
                    continue;
                }
                for year in [4, 2] {
                    let Some(y) = digits_at(next + 1, year) else {
                        continue;
                    };
                    if chars.get(next + 1 + year).is_some_and(char::is_ascii_digit) {
                        continue;
                    }
                    return Some((number(&a), sep, number(&b), number(&y)));
                }
            }
        }
    }
    None
}

/// The date in `text` (already cleaned), as a day number.
fn date_in(text: &str) -> Option<i64> {
    static LONG: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"(\d{4})[-/.](\d{1,2})[-/.](\d{1,2})"));
    static DAY_MONTH: LazyLock<Regex> = LazyLock::new(|| {
        pattern(&format!(
            r"(\d{{1,2}})(?:ST|ND|RD|TH)?[\s.,-]*({})[A-Z]*\.?[\s.,-]*(\d{{4}})",
            MONTHS.join("|")
        ))
    });
    static MONTH_DAY: LazyLock<Regex> = LazyLock::new(|| {
        pattern(&format!(
            r"({})[A-Z]*\.?[\s.,-]*(\d{{1,2}})(?:ST|ND|RD|TH)?[\s.,-]*(\d{{4}})",
            MONTHS.join("|")
        ))
    });
    let month = |name: &str| {
        MONTHS
            .iter()
            .position(|one| name.starts_with(one))
            .map_or(0, |at| at as i64 + 1)
    };
    let group =
        |found: &regex::Captures<'_>, n: usize| found.get(n).map_or("", |m| m.as_str()).to_owned();
    if let Some(found) = LONG.captures(text) {
        return day_of(
            number(&group(&found, 1)),
            number(&group(&found, 2)),
            number(&group(&found, 3)),
        );
    }
    if let Some((mut a, sep, mut b, year)) = short_date(text) {
        // Dots are day first (14.05.2023); slashes and dashes month first, as US cameras show it, unless that can't be.
        if sep == '.' || (a > 12 && b <= 12) {
            std::mem::swap(&mut a, &mut b);
        }
        return day_of(year, a, b);
    }
    if let Some(found) = DAY_MONTH.captures(text) {
        return day_of(
            number(&group(&found, 3)),
            month(&group(&found, 2)),
            number(&group(&found, 1)),
        );
    }
    if let Some(found) = MONTH_DAY.captures(text) {
        return day_of(
            number(&group(&found, 3)),
            month(&group(&found, 1)),
            number(&group(&found, 2)),
        );
    }
    None
}

struct TimeAt {
    at: usize,
    length: usize,
    parts: [Option<String>; 4],
}

/// A clock whose colons the reader didn't see as colons: a run of digits and the marks it read in their place, two or
/// more of them, holding five or six digits (H:MM:SS, HH:MM:SS).
fn loose_time(clean: &str) -> Option<TimeAt> {
    static RUN: LazyLock<Regex> = LazyLock::new(|| pattern(r"[\d.'’,:]+"));
    static HALF: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\s*([AP])\.?\s?M\b\.?"));
    for run in RUN.find_iter(clean) {
        let trimmed = run
            .as_str()
            .trim_start_matches(|c: char| !c.is_ascii_digit());
        let body = trimmed.trim_end_matches(|c: char| !c.is_ascii_digit());
        let digits: String = body.chars().filter(char::is_ascii_digit).collect();
        let marks = body
            .split(|c: char| c.is_ascii_digit())
            .filter(|mark| !mark.is_empty())
            .count();
        if marks < 2 || (digits.len() != 5 && digits.len() != 6) {
            continue;
        }
        let at = run.end() - trimmed.len();
        let half = HALF.captures(clean.get(at + body.len()..).unwrap_or(""));
        let split = digits.len() - 4;
        return Some(TimeAt {
            at,
            length: body.len()
                + half
                    .as_ref()
                    .and_then(|half| half.get(0))
                    .map_or(0, |m| m.len()),
            parts: [
                digits.get(..split).map(str::to_owned),
                digits.get(split..split + 2).map(str::to_owned),
                digits.get(split + 2..).map(str::to_owned),
                half.and_then(|half| half.get(1))
                    .map(|m| m.as_str().to_owned()),
            ],
        });
    }
    None
}

/// The clock in `text`: its time (12 or 24 hour), with the date beside it when there is one. A time without seconds
/// only when `minutes` (an asked time, never a clock read off a frame).
pub fn parse_clock(text: &str, minutes: bool) -> Option<Clock> {
    static STRICT: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r"(\d{1,2})\s?:\s?(\d{2})(?:\s?:\s?(\d{2}))?(?:\s*([AP])\.?\s?M\b\.?)?")
    });
    let clean = cleaned(text);
    let time = match STRICT.captures(&clean) {
        Some(found) => {
            let whole = found.get(0)?;
            TimeAt {
                at: whole.start(),
                length: whole.len(),
                parts: [1, 2, 3, 4].map(|n| found.get(n).map(|m| m.as_str().to_owned())),
            }
        }
        None => loose_time(&clean)?,
    };
    let [hours, minutes_given, seconds_given, half] = time.parts;
    if seconds_given.is_none() && !minutes {
        return None;
    }
    let mut hour = number(hours.as_deref().unwrap_or("0"));
    let minute = number(minutes_given.as_deref().unwrap_or("0"));
    let second = seconds_given.as_deref().map_or(0, number);
    if let Some(half) = &half {
        if !(1..=12).contains(&hour) {
            return None;
        }
        hour = hour % 12 + if half == "P" { 12 } else { 0 };
    }
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let rest = format!(
        "{} {}",
        clean.get(..time.at).unwrap_or(""),
        clean.get(time.at + time.length..).unwrap_or("")
    );
    Some(Clock {
        day: date_in(&rest),
        second: hour * 3600 + minute * 60 + second,
        seconds: seconds_given.is_some(),
    })
}

/// A clock as the agent reads it: "2023-05-14 14:32:05", or "14:32:05" with no date.
pub fn clock_text(clock: &Clock) -> String {
    let time = format!(
        "{:02}:{:02}:{:02}",
        clock.second / 3600,
        (clock.second / 60) % 60,
        clock.second % 60
    );
    match clock.day {
        None => time,
        Some(day) => {
            let (year, month, day) = civil_from_days(day);
            format!("{year:04}-{month:02}-{day:02} {time}")
        }
    }
}

/// Seconds from `from` to `to`: by the date when both show one, else by the time of day, the nearer way round.
pub fn between(from: &Clock, to: &Clock) -> i64 {
    if let (Some(a), Some(b)) = (from.day, to.day) {
        return (b - a) * 86_400 + to.second - from.second;
    }
    let apart = (to.second - from.second).rem_euclid(86_400);
    if apart >= 43_200 {
        apart - 86_400
    } else {
        apart
    }
}

// ── Where the clock is ──

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
pub struct Anchor {
    #[serde(rename = "box")]
    pub area: Box4,
    pub dated: bool,
}

fn centre(area: &Box4) -> (f64, f64) {
    ((area[0] + area[2]) / 2.0, (area[1] + area[3]) / 2.0)
}

/// A line beside another: the line above or below it, or next to it on the same line.
fn besides(a: &Box4, b: &Box4) -> bool {
    let ((ax, ay), (bx, by)) = (centre(a), centre(b));
    (ay - by).abs() < 0.08 && (ax - bx).abs() < 0.3
}

/// The clock's places in a few frames' words: lines that read as a clock, grouped by where they sit.
pub fn anchors_of(frames: &[Vec<Seen>]) -> Vec<Anchor> {
    struct Group {
        boxes: Vec<Box4>,
        dated: usize,
    }
    let mut groups: Vec<Group> = Vec::new();
    for lines in frames {
        for (index, line) in lines.iter().enumerate() {
            let Some(clock) = parse_clock(&line.t, false) else {
                continue;
            };
            let (x, y) = centre(&line.b);
            let near = groups.iter_mut().find(|group| {
                group.boxes.first().is_some_and(|first| {
                    let (gx, gy) = centre(first);
                    (gx - x).abs() < 0.06 && (gy - y).abs() < 0.04
                })
            });
            // A date in a box of its own beside the time: read with it.
            let date = if clock.day.is_none() {
                lines.iter().enumerate().find(|(other_index, other)| {
                    *other_index != index
                        && besides(&other.b, &line.b)
                        && date_in(&cleaned(&other.t)).is_some()
                })
            } else {
                None
            };
            let dated = clock.day.is_some() || date.is_some();
            let mut boxes = vec![line.b];
            if let Some((_, date)) = date {
                boxes.push(date.b);
            }
            match near {
                None => groups.push(Group {
                    boxes,
                    dated: usize::from(dated),
                }),
                Some(group) => {
                    group.boxes.extend(boxes);
                    group.dated += usize::from(dated);
                }
            }
        }
    }
    let anchors: Vec<(Anchor, usize)> = groups
        .iter()
        .map(|group| {
            let fold = |pick: fn(&Box4) -> f64, min: bool| {
                group.boxes.iter().map(pick).fold(
                    if min {
                        f64::INFINITY
                    } else {
                        f64::NEG_INFINITY
                    },
                    |a, b| {
                        if min {
                            a.min(b)
                        } else {
                            a.max(b)
                        }
                    },
                )
            };
            (
                Anchor {
                    area: [
                        fold(|b| b[0], true),
                        fold(|b| b[1], true),
                        fold(|b| b[2], false),
                        fold(|b| b[3], false),
                    ],
                    dated: group.dated > 0,
                },
                group.boxes.len(),
            )
        })
        .collect();
    let any_dated = anchors.iter().any(|(anchor, _)| anchor.dated);
    let mut kept: Vec<(Anchor, usize)> = anchors
        .into_iter()
        .filter(|(anchor, _)| !any_dated || anchor.dated)
        .collect();
    kept.sort_by_key(|one| std::cmp::Reverse(one.1));
    kept.into_iter().map(|(anchor, _)| anchor).collect()
}

/// What to read: the anchors grown to take a date line beside them and a wider time, as one box.
pub fn region_of(anchors: &[Anchor]) -> Box4 {
    let grown: Vec<Box4> = anchors
        .iter()
        .map(|anchor| {
            let area = anchor.area;
            let (w, h) = (area[2] - area[0], area[3] - area[1]);
            let across = (w * 0.4).max(0.03);
            let down = (h * 1.5).max(0.03);
            [
                area[0] - across,
                area[1] - down,
                area[2] + across,
                area[3] + down,
            ]
        })
        .collect();
    let clamp = |value: f64| (value.clamp(0.0, 1.0) * 1000.0 + 0.5).floor() / 1000.0;
    let min = |pick: fn(&Box4) -> f64| grown.iter().map(pick).fold(f64::INFINITY, f64::min);
    let max = |pick: fn(&Box4) -> f64| grown.iter().map(pick).fold(f64::NEG_INFINITY, f64::max);
    [
        clamp(min(|b| b[0])),
        clamp(min(|b| b[1])),
        clamp(max(|b| b[2])),
        clamp(max(|b| b[3])),
    ]
}

/// The clock in one frame's words: the time line nearest an anchor (a dated one first), its date from a line beside it
/// when it shows none.
pub fn clock_in(lines: &[Seen], anchors: &[Anchor]) -> Option<(Clock, String)> {
    let mut best: Option<(Clock, String, f64)> = None;
    for (index, line) in lines.iter().enumerate() {
        let Some(mut clock) = parse_clock(&line.t, false) else {
            continue;
        };
        let (x, y) = centre(&line.b);
        let distance = anchors
            .iter()
            .map(|anchor| {
                let (ax, ay) = centre(&anchor.area);
                (ax - x).hypot(ay - y)
            })
            .fold(f64::INFINITY, f64::min);
        if distance > 0.15 {
            continue;
        }
        let mut said = line.t.trim().to_owned();
        if clock.day.is_none() {
            let beside = lines.iter().enumerate().find(|(other_index, other)| {
                *other_index != index
                    && besides(&other.b, &line.b)
                    && date_in(&cleaned(&other.t)).is_some()
            });
            if let Some((_, beside)) = beside {
                clock.day = date_in(&cleaned(&beside.t));
                said = format!("{} {said}", beside.t.trim());
            }
        }
        let score = distance - if clock.day.is_some() { 1.0 } else { 0.0 };
        if best.as_ref().is_none_or(|best| score < best.2) {
            best = Some((clock, said, score));
        }
    }
    best.map(|(clock, said, _)| (clock, said))
}

// ── Stretches ──

/// A frame's clock as read.
#[derive(Clone, Debug, PartialEq)]
pub struct Read {
    pub frame: i64,
    pub clock: Clock,
    pub text: String,
}

/// Two reads are one stretch when their clocks are as far apart as the frames are.
pub fn same_stretch(a: &Read, b: &Read, fps: f64) -> bool {
    (between(&a.clock, &b.clock) as f64 - (b.frame - a.frame) as f64 / fps).abs() <= SAME
}

/// The reads (in frame order) as continuous stretches of the clock; a lone read out of step with both neighbours that
/// agree is a misread, dropped.
pub fn stretches_of(reads: &[Read], fps: f64) -> Vec<Vec<Read>> {
    let mut sorted = reads.to_vec();
    sorted.sort_by_key(|read| read.frame);
    let kept: Vec<&Read> = sorted
        .iter()
        .enumerate()
        .filter(|(index, read)| {
            let (Some(before), Some(after)) = (
                index.checked_sub(1).and_then(|at| sorted.get(at)),
                sorted.get(index + 1),
            ) else {
                return true;
            };
            same_stretch(before, read, fps)
                || same_stretch(read, after, fps)
                || !same_stretch(before, after, fps)
        })
        .map(|(_, read)| read)
        .collect();
    let mut out: Vec<Vec<Read>> = Vec::new();
    for read in kept {
        match out.last_mut() {
            Some(last) if last.last().is_some_and(|end| same_stretch(end, read, fps)) => {
                last.push(read.clone());
            }
            _ => out.push(vec![read.clone()]),
        }
    }
    out
}

// ── One file ──

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct State {
    /// The rate its frames are numbered at.
    fps: f64,
    /// Where its clock is (None: it shows none), once looked for.
    anchors: Option<Vec<Anchor>>,
    region: Option<Box4>,
    /// Frame → the words read in `region` there.
    reads: BTreeMap<i64, Vec<Seen>>,
    /// The coarse pass is done.
    coarse: bool,
}

/// What's kept in memory, by file.
static KNOWN: LazyLock<Mutex<HashMap<String, State>>> = LazyLock::new(Mutex::default);
/// One ask of a file at a time.
static BUSY: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

fn state_file(path: &str) -> Option<PathBuf> {
    edit_engine::util::media_cache(Path::new(path)).map(|dir| dir.join(FILE))
}

fn load(media: &Media) -> Option<State> {
    if let Some(hit) = KNOWN.lock().get(&media.path) {
        if hit.fps == media.fps {
            return Some(hit.clone());
        }
    }
    let state: State =
        serde_json::from_slice(&std::fs::read(state_file(&media.path)?).ok()?).ok()?;
    if state.fps != media.fps {
        return None;
    }
    KNOWN.lock().insert(media.path.clone(), state.clone());
    Some(state)
}

fn save(media: &Media, state: &State) {
    KNOWN.lock().insert(media.path.clone(), state.clone());
    let Some(file) = state_file(&media.path) else {
        return;
    };
    let written = file
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| {
            crate::files::write_atomic(
                &file,
                serde_json::to_string(state).unwrap_or_default().as_bytes(),
            )
        });
    if let Err(error) = written {
        diag::warn(
            "media",
            &format!("keeping camera clock reads of {}: {error}", media.name),
        );
    }
}

/// One ask's work on a file: its reads, kept as they come.
struct File {
    media: Media,
    input: PathBuf,
    state: State,
    budget: Arc<AtomicI64>,
    fps: f64,
    frames: i64,
    size: (u32, u32),
}

impl File {
    fn new(media: Media, input: PathBuf, state: State, budget: Arc<AtomicI64>) -> Self {
        let fps = if media.fps > 0.0 { media.fps } else { 30.0 };
        let frames = ((media.duration * fps).floor() as i64).max(1);
        let size = (
            if media.width == 0 { 1920 } else { media.width },
            if media.height == 0 {
                1080
            } else {
                media.height
            },
        );
        Self {
            media,
            input,
            state,
            budget,
            fps,
            frames,
            size,
        }
    }

    fn left(&self) -> i64 {
        self.budget.load(Ordering::Relaxed)
    }

    /// Outer None: not read; inner None: read, no clock.
    fn clock_at(&self, frame: i64) -> Option<Option<Read>> {
        let lines = self.state.reads.get(&frame)?;
        Some(
            clock_in(lines, self.state.anchors.as_deref().unwrap_or(&[]))
                .map(|(clock, text)| Read { frame, clock, text }),
        )
    }

    /// Reads `frames` not read yet (within the ask's budget).
    async fn read(&mut self, frames: &[i64]) -> Result<(), String> {
        let mut wanted: Vec<i64> = Vec::new();
        for frame in frames {
            let frame = (*frame).clamp(0, self.frames - 1);
            if !wanted.contains(&frame) && !self.state.reads.contains_key(&frame) {
                wanted.push(frame);
            }
        }
        let now: Vec<i64> = wanted
            .into_iter()
            .take(usize::try_from(self.left().max(0)).unwrap_or(0))
            .collect();
        let Some(region) = self.state.region else {
            return Ok(());
        };
        if now.is_empty() {
            return Ok(());
        }
        self.budget.fetch_sub(now.len() as i64, Ordering::Relaxed);
        // A quarter into each frame, so a time on its edge can't land on its neighbour.
        let times: Vec<f64> = now
            .iter()
            .map(|frame| (*frame as f64 + 0.25) / self.fps)
            .collect();
        let (input, size, fps) = (self.input.clone(), self.size, self.fps);
        let lines =
            tokio::task::spawn_blocking(move || reads().read_at(&input, size, fps, region, &times))
                .await
                .map_err(|error| {
                    format!("reading the clock crashed ({error}); this is a bug in Edit")
                })??;
        for (index, frame) in now.iter().enumerate() {
            self.state
                .reads
                .insert(*frame, lines.get(index).cloned().unwrap_or_default());
        }
        self.save().await;
        Ok(())
    }

    async fn save(&self) {
        let (media, state) = (self.media.clone(), self.state.clone());
        let _ = tokio::task::spawn_blocking(move || save(&media, &state)).await;
    }

    fn reads(&self) -> Vec<Read> {
        self.state
            .reads
            .keys()
            .filter_map(|frame| self.clock_at(*frame).flatten())
            .collect()
    }
}

/// Finds where the file's clock is: from screen_text's words kept with it, else a few frames read now.
async fn locate(file: &mut File) -> Result<(), String> {
    if file.state.anchors.is_some() || file.state.region.is_some() {
        return Ok(());
    }
    let duration = file.media.duration;
    let (input, size, fps) = (file.input.clone(), file.size, file.fps);
    let anchors = tokio::task::spawn_blocking(move || -> Result<Vec<Anchor>, String> {
        let reader = reads();
        let kept = reader.cached(&input).unwrap_or_default();
        let mut frames: Vec<Vec<Seen>> = kept
            .into_values()
            .filter(|lines| {
                lines
                    .iter()
                    .any(|line| parse_clock(&line.t, false).is_some())
            })
            .collect();
        if frames.len() < 2 {
            let seconds: BTreeSet<i64> = LOCATE_AT
                .iter()
                .map(|share| (duration * share).floor() as i64)
                .filter(|second| *second >= 0 && (*second as f64) < duration)
                .collect();
            frames.extend(reader.detect(&input, size, &seconds)?.into_values());
        }
        let mut anchors = anchors_of(&frames);
        if anchors.is_empty() && duration > 0.0 {
            // Too small for the 960-wide read: the picture's top and bottom bands at the file's own size.
            let times: Vec<f64> = [0.2, 0.5, 0.8]
                .iter()
                .map(|share| (duration * share * fps).floor() / fps)
                .collect();
            let mut bands: Vec<Vec<Vec<Seen>>> = Vec::new();
            for band in BANDS {
                bands.push(reader.read_at(&input, size, fps, band, &times)?);
            }
            let frames: Vec<Vec<Seen>> = (0..times.len())
                .map(|index| {
                    bands
                        .iter()
                        .flat_map(|band| band.get(index).cloned().unwrap_or_default())
                        .collect()
                })
                .collect();
            anchors = anchors_of(&frames);
        }
        Ok(anchors)
    })
    .await
    .map_err(|error| format!("finding the clock crashed ({error}); this is a bug in Edit"))??;
    file.state.region = (!anchors.is_empty()).then(|| region_of(&anchors));
    file.state.anchors = Some(anchors);
    file.save().await;
    diag::info(
        "media",
        &format!(
            "{}: camera clock {}",
            file.media.name,
            file.state.region.map_or_else(
                || "none".to_owned(),
                |region| format!("at {}", region.map(|one| one.to_string()).join(" "))
            )
        ),
    );
    Ok(())
}

/// The coarse pass: frames spread over the file.
async fn coarse(file: &mut File) -> Result<(), String> {
    if file.state.coarse || file.state.region.is_none() {
        return Ok(());
    }
    let duration = file.media.duration;
    let step = COARSE_LEAST_STEP.max(duration / COARSE_MOST);
    let mut frames: Vec<i64> = Vec::new();
    let mut at = step / 2.0;
    while at < duration {
        frames.push((at * file.fps).floor() as i64);
        at += step;
    }
    file.read(&frames).await?;
    // Done only once it's all read (an ask out of reads leaves the rest to the next).
    file.state.coarse = frames.iter().all(|frame| {
        file.state
            .reads
            .contains_key(&(*frame).min(file.frames - 1))
    });
    file.save().await;
    Ok(())
}

/// Where an asked time is in a file.
#[derive(Clone, Debug)]
struct Hit {
    media: String,
    name: String,
    at: f64,
    until: Option<f64>,
    clock: String,
    within: i64,
}

impl Hit {
    fn json(&self) -> Value {
        json!({
            "media": self.media, "name": self.name, "at": js(self.at),
            "until": self.until.map(js), "clock": self.clock, "within": self.within,
        })
    }
}

/// A stretch of a file's clock, for saying what it does have.
#[derive(Clone, Debug)]
struct Span {
    media: String,
    name: String,
    from: f64,
    to: f64,
    clock_from: String,
    clock_to: String,
    away: i64,
}

impl Span {
    fn json(&self) -> Value {
        json!({
            "media": self.media, "name": self.name, "from": js(self.from), "to": js(self.to),
            "clock_from": self.clock_from, "clock_to": self.clock_to, "away": self.away,
        })
    }
}

/// Before the asked second, at or past it, another stretch's clock, no clock read there, or not read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Before,
    At,
    Other,
    None,
    Unknown,
}

fn away(side: Side) -> bool {
    matches!(side, Side::Other | Side::None)
}

/// How `frame` stands to `asked` in `stretch`'s clock.
fn side_of(file: &File, stretch: &Read, asked: &Clock, frame: i64) -> Side {
    match file.clock_at(frame) {
        None => Side::Unknown,
        Some(None) => Side::None,
        Some(Some(read)) => {
            if !same_stretch(stretch, &read, file.fps) {
                Side::Other
            } else if between(asked, &read.clock) >= 0 {
                Side::At
            } else {
                Side::Before
            }
        }
    }
}

/// What a narrowing asks of a frame.
#[derive(Clone, Copy)]
enum Test<'a> {
    /// Within the stretch: another's frames, or a frame whose clock didn't read, are no help either way.
    Within(&'a Read, &'a Clock),
    /// Where the stretch starts: no clock or another's is before it.
    Opening(&'a Read, &'a Clock),
    /// Where the asked second's shot ends: no clock or another's is past it.
    Ending(&'a Read, &'a Clock),
}

fn test(file: &File, how: Test<'_>, frame: i64) -> Side {
    match how {
        Test::Within(stretch, asked) => match side_of(file, stretch, asked, frame) {
            Side::Other | Side::None => Side::Unknown,
            side => side,
        },
        Test::Opening(stretch, asked) => match side_of(file, stretch, asked, frame) {
            side if away(side) => Side::Before,
            Side::Unknown => Side::Unknown,
            _ => Side::At,
        },
        Test::Ending(stretch, asked) => match side_of(file, stretch, asked, frame) {
            side if away(side) => Side::At,
            Side::Unknown => Side::Unknown,
            _ => Side::Before,
        },
    }
}

/// Narrows (lo, hi] to the first frame where the test says At: lo is Before, hi At, frames read NARROW at a time.
async fn narrow(
    file: &mut File,
    mut lo: i64,
    mut hi: i64,
    how: Test<'_>,
) -> Result<(i64, i64), String> {
    while hi - lo > 1 {
        let count = NARROW.min(hi - lo - 1);
        let mut inside: Vec<i64> = Vec::new();
        for index in 0..count {
            let frame = (lo as f64 + ((index + 1) * (hi - lo)) as f64 / (count + 1) as f64 + 0.5)
                .floor() as i64;
            if !inside.contains(&frame) {
                inside.push(frame);
            }
        }
        file.read(&inside).await?;
        let (mut new_lo, mut new_hi) = (lo, hi);
        for frame in &inside {
            match test(file, how, *frame) {
                Side::Before => new_lo = new_lo.max(*frame),
                Side::At => {
                    new_hi = *frame;
                    break;
                }
                _ => {}
            }
        }
        if new_lo == lo && new_hi == hi {
            break;
        }
        (lo, hi) = (new_lo, new_hi);
    }
    Ok((lo, hi))
}

/// The first frame showing `asked` in the stretch `stretch` belongs to, near `estimate` (source seconds), or None when
/// the stretch doesn't hold it.
async fn first_showing(
    file: &mut File,
    stretch: &Read,
    asked: &Clock,
    estimate: f64,
) -> Result<Option<(i64, i64)>, String> {
    let fps = file.fps;
    let side = |file: &File, frame: i64| side_of(file, stretch, asked, frame);
    let within = Test::Within(stretch, asked);
    let mut from = ((estimate - 1.2) * fps).floor() as i64;
    let mut to = ((estimate + 1.2) * fps).ceil() as i64;
    // What's read already may hold it: narrowed from there.
    let read: Vec<i64> = file
        .state
        .reads
        .keys()
        .copied()
        .filter(|frame| *frame as f64 >= from as f64 - fps && *frame as f64 <= to as f64 + fps)
        .collect();
    let known_at = read
        .iter()
        .copied()
        .find(|frame| side(file, *frame) == Side::At);
    if let Some(known_at) = known_at {
        let known_before = read
            .iter()
            .copied()
            .rfind(|frame| *frame < known_at && side(file, *frame) == Side::Before);
        if let Some(known_before) = known_before {
            if !read
                .iter()
                .any(|frame| *frame > known_before && *frame < known_at && away(side(file, *frame)))
            {
                let (lo, hi) = narrow(file, known_before, known_at, within).await?;
                return Ok(Some((hi, hi - lo - 1)));
            }
        }
    }
    for _ in 0..3 {
        let mut points: Vec<i64> = Vec::new();
        for index in 0..NARROW {
            let frame = (from as f64 + (index * (to - from)) as f64 / (NARROW - 1) as f64 + 0.5)
                .floor() as i64;
            if frame >= 0 && frame < file.frames && !points.contains(&frame) {
                points.push(frame);
            }
        }
        file.read(&points).await?;
        let sides: Vec<(i64, Side)> = points
            .iter()
            .map(|frame| (*frame, side(file, *frame)))
            .collect();
        let first_at = sides.iter().copied().find(|(_, now)| *now == Side::At);
        let last_before = sides.iter().rev().copied().find(|(frame, now)| {
            *now == Side::Before && first_at.is_none_or(|(at, _)| *frame < at)
        });
        if let (Some(first_at), Some(last_before)) = (first_at, last_before) {
            let (lo, hi) = narrow(file, last_before.0, first_at.0, within).await?;
            return Ok(Some((hi, hi - lo - 1)));
        }
        if let Some(first_at) = first_at {
            let other_before = sides
                .iter()
                .rev()
                .copied()
                .find(|(frame, now)| away(*now) && *frame < first_at.0);
            if other_before.is_none() && first_at.0 > 0 {
                // The second began before the window.
                from -= fps.round() as i64;
                to = first_at.0;
                continue;
            }
            // A cut into the stretch before it: where the stretch starts.
            let mut start = first_at.0;
            if let Some(other_before) = other_before {
                let (_, hi) = narrow(
                    file,
                    other_before.0,
                    first_at.0,
                    Test::Opening(stretch, asked),
                )
                .await?;
                start = hi;
            }
            if side(file, start) == Side::Before {
                let (lo, hi) = narrow(file, start, first_at.0, within).await?;
                return Ok(Some((hi, hi - lo - 1)));
            }
            // The stretch opens past the asked second: it was cut out.
            return Ok(match file.clock_at(start).flatten() {
                Some(read) if between(asked, &read.clock) <= 0 => Some((start, 0)),
                _ => None,
            });
        }
        if let Some(last_before) = last_before {
            // All before it: it's later, unless the stretch ends in the window (the second cut out).
            if sides
                .iter()
                .any(|(frame, now)| away(*now) && *frame > last_before.0)
            {
                return Ok(None);
            }
            from = last_before.0;
            to += fps.round() as i64;
            continue;
        }
        return Ok(None);
    }
    Ok(None)
}

fn round3(value: f64) -> f64 {
    (value * 1000.0 + 0.5).floor() / 1000.0
}

/// Where the asked second ends after `from`: the first frame of the next second, or where its shot ends.
async fn until_next(
    file: &mut File,
    at: &Read,
    asked: &Clock,
    from: i64,
) -> Result<Option<i64>, String> {
    let next = Clock {
        day: asked.day.map(|day| day + i64::from(asked.second == 86_399)),
        second: (asked.second + 1) % 86_400,
        seconds: true,
    };
    let found = first_showing(file, at, &next, from as f64 / file.fps + 1.0).await?;
    if let Some((frame, _)) = found {
        if frame > from {
            return Ok(Some(frame));
        }
    }
    let other = file
        .state
        .reads
        .keys()
        .copied()
        .filter(|frame| *frame > from && *frame as f64 <= from as f64 + 1.5 * file.fps)
        .find(|frame| away(side_of(file, at, &next, *frame)));
    let Some(other) = other else {
        return Ok(None);
    };
    let (_, cut) = narrow(file, from, other, Test::Ending(at, &next)).await?;
    Ok(Some(cut))
}

fn span_of(file: &File, stretch: &[Read], asked: &Clock) -> Option<Span> {
    let (first, last) = (stretch.first()?, stretch.last()?);
    let before = between(asked, &last.clock);
    let after = between(asked, &first.clock);
    Some(Span {
        media: file.media.id.clone(),
        name: file.media.name.clone(),
        from: round3(first.frame as f64 / file.fps),
        to: round3(last.frame as f64 / file.fps),
        clock_from: clock_text(&first.clock),
        clock_to: clock_text(&last.clock),
        away: if before < 0 {
            before
        } else if after > 0 {
            after
        } else {
            0
        },
    })
}

/// Every place `asked` shows in `file`, and its stretches.
async fn search(file: &mut File, asked: &Clock) -> Result<(Vec<Hit>, Vec<Span>), String> {
    let fps = file.fps;
    let mut tried: BTreeSet<(i64, i64)> = BTreeSet::new();
    let mut hits: Vec<Hit> = Vec::new();
    let spans = |file: &File| -> Vec<Span> {
        stretches_of(&file.reads(), fps)
            .iter()
            .filter_map(|stretch| span_of(file, stretch, asked))
            .collect()
    };
    let mut pass = 0;
    loop {
        let all = file.reads();
        let stretches = stretches_of(&all, fps);
        for (index, stretch) in stretches.iter().enumerate() {
            let Some(mut nearest) = stretch.first() else {
                continue;
            };
            for read in stretch {
                if between(&read.clock, asked).abs() < between(&nearest.clock, asked).abs() {
                    nearest = read;
                }
            }
            let estimate = nearest.frame as f64 / fps + between(&nearest.clock, asked) as f64 - 0.5;
            let lo = index
                .checked_sub(1)
                .and_then(|at| stretches.get(at))
                .and_then(|one| one.last())
                .map_or(-1, |read| read.frame);
            let hi = stretches
                .get(index + 1)
                .and_then(|one| one.first())
                .map_or(file.frames, |read| read.frame);
            if estimate * fps < lo as f64 - fps || estimate * fps > hi as f64 + fps {
                continue;
            }
            let key = (
                stretch.first().map_or(-1, |read| read.frame),
                (estimate + 0.5).floor() as i64,
            );
            if !tried.insert(key) {
                continue;
            }
            let nearest = nearest.clone();
            let Some((frame, within)) = first_showing(file, &nearest, asked, estimate).await?
            else {
                continue;
            };
            if hits
                .iter()
                .any(|hit| (hit.at * fps - frame as f64).abs() < fps)
            {
                continue;
            }
            let Some(read) = file.clock_at(frame).flatten() else {
                continue;
            };
            let end = until_next(file, &read, asked, frame).await?;
            hits.push(Hit {
                media: file.media.id.clone(),
                name: file.media.name.clone(),
                at: round3(frame as f64 / fps),
                until: end.map(|end| round3(end as f64 / fps)),
                clock: clock_text(&read.clock),
                within,
            });
        }
        if !hits.is_empty() || pass >= FILL_ROUNDS || file.left() <= 0 {
            return Ok((hits, spans(file)));
        }
        // Not in a stretch read so far: fill in the gaps an unread one could be in.
        let frames: Vec<i64> = file.state.reads.keys().copied().collect();
        let mut gaps: Vec<i64> = Vec::new();
        for (a, b) in frames.iter().zip(frames.iter().skip(1)) {
            let (a, b) = (*a, *b);
            if (b - a) as f64 <= 2.0 * fps {
                continue;
            }
            let (x, y) = (file.clock_at(a).flatten(), file.clock_at(b).flatten());
            match (&x, &y) {
                (None, None) => continue,
                (Some(x), Some(y)) if same_stretch(x, y, fps) => continue,
                _ => gaps.push(((a + b) as f64 / 2.0 + 0.5).floor() as i64),
            }
        }
        if gaps.is_empty() {
            return Ok((hits, spans(file)));
        }
        gaps.truncate(FILL_MOST);
        file.read(&gaps).await?;
        pass += 1;
    }
}

fn file_lock(path: &str) -> Arc<tokio::sync::Mutex<()>> {
    Arc::clone(BUSY.lock().entry(path.to_owned()).or_default())
}

/// The file's state, its clock found and its coarse pass read.
async fn opened(media: &Media, budget: &Arc<AtomicI64>) -> Result<File, String> {
    let lock = file_lock(&media.path);
    let _held = lock.lock().await;
    let fresh = State {
        fps: media.fps,
        ..State::default()
    };
    let wanted = media.clone();
    let state = tokio::task::spawn_blocking(move || load(&wanted))
        .await
        .ok()
        .flatten()
        .unwrap_or(fresh);
    let input = edit_engine::media::analysis_input(Path::new(&media.path));
    let mut file = File::new(media.clone(), input, state, Arc::clone(budget));
    locate(&mut file).await?;
    coarse(&mut file).await?;
    Ok(file)
}

/// Where each of `times` (as the person wrote them) shows on the clocks of `media` (each video in order): the first
/// frame of that second, exact to the frame.
pub async fn find(media: &[Media], times: &[String]) -> Result<Value, String> {
    let mut asked: Vec<(String, Clock)> = Vec::new();
    for said in times {
        let clock = parse_clock(said, true).ok_or_else(|| {
            format!("\"{said}\" isn't a time: give it as the clock shows it (\"14:32:05\", \"2:32:05 PM\", \"2023-05-14 14:32:05\")")
        })?;
        asked.push((said.clone(), clock));
    }
    let budget = Arc::new(AtomicI64::new(READ_MOST));
    let mut files: Vec<File> = Vec::new();
    let mut no_clock: Vec<String> = Vec::new();
    let mut not_searched: Vec<String> = Vec::new();
    for one in media
        .iter()
        .filter(|one| one.kind == MediaKind::Video && one.duration > 0.0)
    {
        if budget.load(Ordering::Relaxed) <= 0 {
            not_searched.push(one.name.clone());
            continue;
        }
        match opened(one, &budget).await {
            Ok(file) if file.state.region.is_none() => no_clock.push(one.name.clone()),
            Ok(file) => files.push(file),
            Err(error) => {
                diag::warn(
                    "media",
                    &format!("reading {}'s camera clock: {error}", one.name),
                );
                no_clock.push(format!("{} (couldn't be read: {error})", one.name));
            }
        }
    }
    let mut results: Vec<Value> = Vec::new();
    for (said, clock) in &asked {
        let mut found: Vec<Hit> = Vec::new();
        let mut spans: Vec<Span> = Vec::new();
        for file in &mut files {
            let lock = file_lock(&file.media.path);
            let _held = lock.lock().await;
            let (hits, near) = search(file, clock).await?;
            found.extend(hits);
            spans.extend(near);
        }
        let mut result = Map::new();
        result.insert("time".to_owned(), json!(said));
        result.insert(
            "found".to_owned(),
            Value::Array(found.iter().map(Hit::json).collect()),
        );
        let mut note: Option<String> = None;
        if found.is_empty() && files.is_empty() {
            note = Some("none of the footage searched shows a clock Edit can read".to_owned());
        }
        if found.is_empty() && !files.is_empty() {
            spans.sort_by_key(|span| span.away.abs());
            result.insert(
                "nearest".to_owned(),
                Value::Array(spans.iter().take(3).map(Span::json).collect()),
            );
            note = Some(format!("{said} isn't on the clock of the footage read: the nearest stretches it shows are in nearest (source seconds from–to, the clock there)"));
        }
        if !clock.seconds {
            let minute = "to the minute: the frame its :00 begins";
            note = Some(match note {
                Some(note) => format!("{note}; {minute}"),
                None => minute.to_owned(),
            });
        }
        if let Some(note) = note {
            result.insert("note".to_owned(), json!(note));
        }
        results.push(Value::Object(result));
    }
    let mut answer = Map::new();
    answer.insert("results".to_owned(), Value::Array(results));
    answer.insert("no_clock".to_owned(), json!(no_clock));
    if !not_searched.is_empty() {
        answer.insert("not_searched".to_owned(), json!(not_searched));
    }
    Ok(Value::Object(answer))
}

/// The videos to search in `project`: `ids` when given, else every video, the ones on the timeline first.
pub fn footage_of(project: &Project, ids: Option<&[String]>) -> Result<Vec<Media>, String> {
    // A sparse cleaned copy is filler where it isn't clean: its clock is read in its original's file, under its own
    // id (edit-core cleaned.rs).
    let read = |media: Media| match project
        .media(&media.id)
        .and_then(|own| project.picture_through(own, 0.0, own.duration))
    {
        Some(shown) if shown.id != media.id => Media {
            id: media.id,
            name: media.name,
            ..shown.clone()
        },
        _ => media,
    };
    footage_listed(project, ids).map(|all| all.into_iter().map(read).collect())
}

fn footage_listed(project: &Project, ids: Option<&[String]>) -> Result<Vec<Media>, String> {
    if let Some(ids) = ids {
        return ids
            .iter()
            .map(|id| {
                let media = project.media(id).ok_or_else(|| format!("no media {id}"))?;
                if media.kind != MediaKind::Video {
                    return Err(format!("{} isn't a video", media.name));
                }
                Ok(media.clone())
            })
            .collect();
    }
    let used: BTreeSet<&str> = project
        .clips
        .iter()
        .filter_map(|clip| clip.media_id())
        .collect();
    let videos = project
        .media
        .iter()
        .filter(|media| media.kind == MediaKind::Video);
    Ok(videos
        .clone()
        .filter(|media| used.contains(media.id.as_str()))
        .chain(videos.filter(|media| !used.contains(media.id.as_str())))
        .cloned()
        .collect())
}

/// How serde_json names a value it didn't expect.
fn unexpected(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(one) => format!("boolean `{one}`"),
        Value::Number(number) => match number.as_i64() {
            Some(whole) => format!("integer `{whole}`"),
            None => format!("floating point `{}`", number.as_f64().unwrap_or(0.0)),
        },
        Value::String(text) => format!("string {}", Value::String(text.clone())),
        Value::Array(_) => "sequence".to_owned(),
        Value::Object(_) => "map".to_owned(),
    }
}

fn strings(name: &str, value: Option<&Value>) -> Result<Vec<String>, String> {
    let value = value.unwrap_or(&Value::Null);
    let list = value.as_array().ok_or_else(|| {
        format!(
            "{name}: invalid type: {}, expected a sequence",
            unexpected(value)
        )
    })?;
    list.iter()
        .map(|one| {
            one.as_str().map(str::to_owned).ok_or_else(|| {
                format!(
                    "{name}: invalid type: {}, expected a string",
                    unexpected(one)
                )
            })
        })
        .collect()
}

/// `find_camera_time {times, media_ids?}`.
pub async fn find_camera_time_tool(call: ToolCall) -> ToolAnswer {
    let project = call
        .app
        .store
        .get(&call.project)
        .map(|live| live.project)
        .ok_or("project vanished")?;
    let times = strings("times", call.args.get("times"))?;
    if times.is_empty() || times.len() > 12 {
        return Err("give 1 to 12 times".into());
    }
    let ids = match call.args.get("media_ids") {
        None | Some(Value::Null) => None,
        given => Some(strings("media_ids", given)?),
    };
    let media = footage_of(&project, ids.as_deref())?;
    let answer = find(&media, &times).await?;
    Ok(text(stable_stringify(&answer)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clocks_are_read_as_cameras_show_them() {
        let axon = parse_clock("2023-05-14 T14:32:05 Z AXON BODY 3 X81234567", false).unwrap();
        assert_eq!(clock_text(&axon), "2023-05-14 14:32:05");
        let room = parse_clock("Room 1 05/04/22 12:03:42", false).unwrap();
        assert_eq!(clock_text(&room), "2022-05-04 12:03:42");
        let pm = parse_clock("2:32:05 PM", false).unwrap();
        assert_eq!(clock_text(&pm), "14:32:05");
        let loose = parse_clock("T14..32..02", false).unwrap();
        assert_eq!(clock_text(&loose), "14:32:02");
        let ocr = parse_clock("14:3O:l5", false).unwrap();
        assert_eq!(clock_text(&ocr), "14:30:15");
        assert!(parse_clock("14:32", false).is_none());
        assert!(!parse_clock("14:32", true).unwrap().seconds);
        let dotted = parse_clock("14.05.2023 09:00:01", false).unwrap();
        assert_eq!(clock_text(&dotted), "2023-05-14 09:00:01");
        let named = parse_clock("14 MAY 2023 09:00:01", false).unwrap();
        assert_eq!(clock_text(&named), "2023-05-14 09:00:01");
        let (a, b) = (
            parse_clock("23:59:59", false).unwrap(),
            parse_clock("00:00:01", false).unwrap(),
        );
        assert_eq!(between(&a, &b), 2);
        assert_eq!(between(&b, &a), -2);
    }

    #[test]
    fn reads_make_stretches() {
        let read = |frame: i64, second: i64| Read {
            frame,
            clock: Clock {
                day: None,
                second,
                seconds: true,
            },
            text: String::new(),
        };
        let reads = vec![
            read(0, 100),
            read(90, 103),
            read(180, 106),
            read(270, 500),
            read(360, 503),
        ];
        let found = stretches_of(&reads, 30.0);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].len(), 3);
        let anchors = anchors_of(&[vec![Seen {
            b: [0.7, 0.02, 0.98, 0.06],
            t: "2023-05-14 T14:32:05 Z".to_owned(),
        }]]);
        assert_eq!(anchors.len(), 1);
        assert!(anchors[0].dated);
        let region = region_of(&anchors);
        assert!(region[0] < 0.7 && region[2] <= 1.0 && region[1] == 0.0);
    }
}
