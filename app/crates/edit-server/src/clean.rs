//! Overlay, subtitle and watermark detection and chunked removal of a project's footage (apps/server/src/clean.ts),
//! run in-process by `edit_engine::clean` (no addon hop).
//!
//! Each footage source keeps its cached detections and active removal options in `<mediaCache>/clean-v2.json` and its
//! per-chunk MP4 cache in `<cache>/clean-chunks/<source>/` (a cloud source, by what it is: `chunk_dir_of`) or
//! `<mediaCache>/clean-chunks/`. Re-cleaning with a targeted tweak always reads from the untouched original
//! (`Media::cleaned_from`) and re-renders only the chunks it touches.
//!
//! A project's footage is cleaned only where its clips play it (`used_ranges`, #61), the first played first; the rest
//! of the file is copied as it is so the cleaned media keeps the source's clock and says where it's clean
//! (`Media::cleaned_ranges`, read by `clean_through`). Only clips it's clean through move onto it: one cut in past it
//! while the clean ran stays where it was and the footage goes again for it (`MOST_PASSES`). The job shows chunks done
//! of those to clean and time left (jobs.rs `chunk_progress`).
//!
//! Only what the edit shows is cleaned (#66, clean_view.rs): a stretch a clip above wholly covers isn't played, and a
//! detection or added box no clip ever shows is left out of that run, said in its notes; the saved options are as
//! asked. What was made from the footage counts too (#63, `derived_of`): stretches given to an effect (its folder's
//! `.sources.json`) and frames grabbed as stills (named with their source: stills.rs) are cleaned with what the clips
//! play. As the clean ends, each such still is grabbed again from the cleaned copy and its clips moved onto it; an
//! effect's file from before the clean is said in the notes to be given again. As the copy lands, the removed
//! detections are sampled against the original (`reappeared_notes`): one still essentially unchanged inside its box is
//! said in the notes. Every repaired frame is also checked as it's made (`Found`, kept with its chunk), so the notes
//! say when each guide's mark was removed, when anything could still be read, and which brief lettering was left alone
//! because it may be part of the scene (`found_notes`, `unsure_notes`, #235, #236).
//!
//! A clean cut off by a restart carries on by itself (#72, `resume_here`): its job row keeps what it was asked, each
//! footage's options as first worked out and the footage finished, so it goes on under the same ticket and the engine
//! reuses every chunk it finished. What's asked is saved as a run starts (#90), a run writes only its own job row
//! (`args.run`), and a cancel says its cause. Cleans asked while one runs wait in its row's `queue` (#168) and start in
//! order as it ends (`drain_clean_queue`). One clean runs at a time on this machine (`scheduler::Scheduler::clean`).
//! One the disk is too full for waits, those behind it too, and goes on the same way once there's room (#276).
//!
//! A cleaned copy that takes the place of an earlier one keeps the earlier one's id (`Media::replaced`, #110), and a
//! clip a clean moved and put back on the original since stays there (#91, `put_back`).
//!
//! Source files and reusable chunks are pinned through the job and counted
//! before detection. File-level room checks run again before the encoder.
//! Detections are local measurements. A partial scan records its source windows,
//! so a trim into an unexamined part extends the scan before any clip moves.
//! Keep the cache filename for cloud transfer. Refit both old OCR boxes and
//! partial caption outlines while inheriting the user's cleanup settings.

pub(crate) mod prepare;
mod reuse;
mod room;
mod strokes;
pub(crate) mod watermark;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Weak};
use std::time::Duration;

use edit_core::{Clip, ClipContent, Media, MediaKind, Project, ScriptBlock};
use edit_engine::clean::{self as engine, CleanOutput, CleanRequest};
use edit_engine::render::RgbaImage;
use parking_lot::Mutex;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::clean_view::{
    covers_of, pieces_of, share_of, unseen, views_of, Rect, Seen, Unseen, View, WHOLE,
};
use crate::cloud_media::local_first::wait_for_masters;
use crate::events::Severity;
use crate::files::now_ms;
use crate::jobs::{key_of, Cancelled, Job, Resume, Resumers, Settled, State};
use crate::stills::to_fixed;
use crate::{diag, stills, App};

/// Stop blocking media work when its HTTP request or agent tool call goes away.
pub(crate) struct CancelOnDrop(pub Option<Arc<AtomicBool>>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(flag) = self.0.take() {
            flag.store(true, Ordering::Release);
        }
    }
}

const STATE_FILE: &str = "clean-v2.json";
const SCAN_VERSION: u32 = 6;
const CHUNKS_DIR: &str = "clean-chunks";
/// `only`'s manual-regions selector: hand boxes are always added beside selected detections.
pub const BOXES_SELECTOR: &str = "boxes";
/// Seconds either side of a played range the engine cleans too (clean.rs `USED_MARGIN_SECONDS`).
const USED_MARGIN: f64 = 2.0;
/// Times a footage is cleaned again in one job because clips were cut in past what it cleaned while it ran.
const MOST_PASSES: u64 = 3;
/// How long a project's saves settle before footage cut in past a clean is cleaned (a trim is several saves).
const FOLLOW_SETTLE: Duration = Duration::from_secs(60);
/// The old removal's tracked blurs over their text, its footage clip's id after it (clean_strips.ts `TRACKED`).
const TRACKED: &str = "Text blur";
const SHEET_SIDE: u32 = 320;

/// A removal's options (`CleanRemoveOptions`), as JSON: what's given is kept as given, and saved so.
pub type Options = Map<String, Value>;
/// A clean's ask (`CleanProjectArgs`): media, only, keep, method, overrides, ranges, add, smooth, subsExpand, guides, removeTimestamp,
/// threads, device, encoder, reset, chunkSeconds.
pub type Args = Map<String, Value>;

static KINDS: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^(?:logo|moving_logo|subs|text|custom)\d*$").ok());
static HASHES: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^(?:[0-9a-f]{3,8}|[sc][0-9a-f]{3})$").ok());
static NOT_FOOTAGE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^(desktop|map|frame|board|paper)-").ok());
static REUSE_CASE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^Reuse \(case (\d+)\)$").ok());
static QUEUED_STEP: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r" · \d+ queued cleans?$").ok());

/// Whether a fixed pattern matches `text`.
fn found(pattern: &LazyLock<Option<Regex>>, text: &str) -> bool {
    pattern
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(text))
}

fn uuid() -> String {
    let mut bytes = [0_u8; 16];
    let _ = getrandom::fill(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut out = String::with_capacity(36);
    for (at, byte) in bytes.iter().enumerate() {
        if matches!(at, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// A number as JavaScript writes it in text (`50`, `50.5`).
fn js_text(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

fn plural(count: usize) -> &'static str {
    if count == 1 {
        ""
    } else {
        "s"
    }
}

/// A `json!` object as its map (anything else: empty).
fn obj(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn arr<'a>(map: &'a Map<String, Value>, key: &str) -> &'a [Value] {
    map.get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn strings(map: &Map<String, Value>, key: &str) -> Vec<String> {
    arr(map, key)
        .iter()
        .filter_map(|one| one.as_str().map(str::to_owned))
        .collect()
}

fn arg_str(args: &Args, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn arg_f64(args: &Args, key: &str) -> Option<f64> {
    args.get(key).and_then(Value::as_f64)
}

fn arg_true(args: &Args, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool) == Some(true)
}

// ---------------------------------------------------------------------------
// Detections and selectors

/// What a clean reads of a detection (`edit_clean::Detection`; the rest is kept as it came).
#[derive(Clone, Debug, Deserialize)]
pub struct Det {
    pub id: String,
    pub hash: String,
    pub kind: String,
    #[serde(default)]
    pub text: String,
    pub bbox: [f64; 4],
    pub frame: [f64; 2],
    #[serde(default)]
    pub spans: Vec<DetSpan>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct DetSpan {
    #[serde(default)]
    pub opaque: bool,
    pub start: f64,
    pub end: f64,
    pub bbox: [f64; 4],
}

impl Det {
    fn scaled_box(&self, area: [f64; 4], (w, h): (u32, u32)) -> [f64; 4] {
        let [x, y] = self.frame;
        if x <= 0. || y <= 0. {
            return area;
        }
        let (sx, sy) = (f64::from(w) / x, f64::from(h) / y);
        [area[0] * sx, area[1] * sy, area[2] * sx, area[3] * sy]
    }
}

/// The detections of a state or an engine's answer, read.
pub fn dets(values: &[Value]) -> Vec<Det> {
    values
        .iter()
        .filter_map(|one| Det::deserialize(one).ok())
        .collect()
}

/// Whether `selector` names `detection` (its id, hash, or kind), as the engine's `matches_selector`.
pub fn selector_matches(detection: &Det, selector: &str) -> bool {
    let s = selector.trim().to_lowercase();
    detection.id.to_lowercase() == s
        || detection.hash.to_lowercase() == s
        || detection.kind.to_lowercase() == s
}

/// Exactly as the engine's `Detection::matches` (no trimming, no case).
fn detection_matches(one: &Det, selector: &str) -> bool {
    selector == one.id || selector == one.hash || selector == one.kind
}

/// The selectors `detections` offer, with `boxes` for hand regions (`--only boxes`).
pub fn selector_choices(detections: &[Det]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |one: &str| {
        if !one.is_empty()
            && !out
                .iter()
                .any(|had| had.to_lowercase() == one.to_lowercase())
        {
            out.push(one.to_owned());
        }
    };
    for one in detections {
        add(&one.id);
        add(&one.hash);
        add(&one.kind);
    }
    add(BOXES_SELECTOR);
    out
}

fn overrides(options: &Options) -> Vec<(String, String)> {
    arr(options, "overrides")
        .iter()
        .filter_map(|pair| {
            let pair = pair.as_array()?;
            Some((
                pair.first()?.as_str()?.to_owned(),
                pair.get(1)?.as_str()?.to_owned(),
            ))
        })
        .collect()
}

struct RangeOverride {
    start: f64,
    end: f64,
    selector: Option<String>,
    method: String,
}

fn range_overrides(options: &Options) -> Vec<RangeOverride> {
    arr(options, "range_overrides")
        .iter()
        .filter_map(|range| {
            Some(RangeOverride {
                start: range.get("start")?.as_f64()?,
                // `end` (infinity) is written as null.
                end: range
                    .get("end")
                    .and_then(Value::as_f64)
                    .unwrap_or(f64::INFINITY),
                selector: range
                    .get("selector")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                method: range
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("auto")
                    .to_owned(),
            })
        })
        .collect()
}

/// A hand region (`CleanCustomRegion`), as a clean reads it.
struct Region {
    id: Option<String>,
    bbox: Vec<f64>,
    start: Option<f64>,
    end: Option<f64>,
}

fn regions(options: &Options) -> Vec<(Region, Value)> {
    arr(options, "custom_regions")
        .iter()
        .map(|one| {
            let region = Region {
                id: one.get("id").and_then(Value::as_str).map(str::to_owned),
                bbox: one
                    .get("bbox")
                    .and_then(Value::as_array)
                    .map(|values| values.iter().filter_map(Value::as_f64).collect())
                    .unwrap_or_default(),
                start: one.get("start").and_then(Value::as_f64),
                end: one.get("end").and_then(Value::as_f64),
            };
            (region, one.clone())
        })
        .collect()
}

/// Why `options`' selectors don't hold against `detections` (`None`: they do), before a clean starts. `boxes` is valid
/// only in `only` and names every manual region; detection selectors are matched exactly as the engine matches them.
pub fn selector_refusal(options: &Options, detections: &[Det]) -> Option<String> {
    if arg_true(options, "reselect") {
        return selector_shape_refusal(options);
    }
    let choices = selector_choices(detections);
    let valid = format!(" (valid selectors: {})", choices.join(", "));
    let matches = |selector: &str| detections.iter().any(|one| selector_matches(one, selector));
    for selector in strings(options, "only") {
        if selector.trim().to_lowercase() == BOXES_SELECTOR {
            if !has_requests(options)
                && options.get("remove_timestamp") != Some(&Value::Bool(false))
            {
                return Some("'boxes' names manual regions, and none were given: add one with --add, --guide or --add-file".to_owned());
            }
            continue;
        }
        if !matches(&selector) {
            return Some(format!("nothing matches '{selector}'{valid}"));
        }
    }
    for selector in strings(options, "keep") {
        if selector.trim().to_lowercase() == BOXES_SELECTOR {
            return Some(
                "'boxes' is only for --only; manual regions are already the ones you asked for"
                    .to_owned(),
            );
        }
        if !matches(&selector) {
            return Some(format!("nothing matches '{selector}'{valid}"));
        }
    }
    // Overrides and range overrides apply after only/keep has selected the detections, as the engine's build_plan.
    let selected = selected_detections(options, detections);
    let selected_matches =
        |selector: &str| selected.iter().any(|one| selector_matches(one, selector));
    for (selector, _) in overrides(options) {
        if !selected_matches(&selector) {
            return Some(format!(
                "override '{selector}': nothing matches it among the detections being cleaned{valid}"
            ));
        }
    }
    for range in range_overrides(options) {
        if let Some(selector) = range.selector {
            if !selected_matches(&selector) {
                return Some(format!("range override '{selector}': nothing matches it among the detections being cleaned{valid}"));
            }
        }
    }
    None
}

/// A selector that can't name anything whatever is found ("none", a typo), or `None` (#168).
pub fn selector_shape_refusal(options: &Options) -> Option<String> {
    if arg_true(options, "reselect") {
        return Some("A saved overlay ID changed. Run clean detect again, then use reset with the new selections. Your existing edit hasn't changed.".to_owned());
    }
    let own: HashSet<String> = regions(options)
        .into_iter()
        .filter_map(|(region, _)| region.id.map(|id| id.trim().to_lowercase()))
        .filter(|id| !id.is_empty())
        .collect();
    let mut named = strings(options, "only");
    named.extend(strings(options, "keep"));
    named.extend(overrides(options).into_iter().map(|(selector, _)| selector));
    named.extend(
        range_overrides(options)
            .into_iter()
            .filter_map(|range| range.selector),
    );
    for selector in named {
        let s = selector.trim().to_lowercase();
        if s == BOXES_SELECTOR || own.contains(&s) || found(&KINDS, &s) || found(&HASHES, &s) {
            continue;
        }
        return Some(format!("'{selector}' isn't a selector: use a kind (subs, text, logo, moving_logo), an id from edit clean detect (subs2, logo1), a hash, or boxes"));
    }
    None
}

/// The detections `options` selects, exactly as the engine's only/keep filtering (`boxes` selects no detection).
pub fn selected_detections<'a>(options: &Options, detections: &'a [Det]) -> Vec<&'a Det> {
    let only = strings(options, "only");
    let keep = strings(options, "keep");
    detections
        .iter()
        .filter(|one| {
            let wanted = only.is_empty()
                || only.iter().any(|selector| {
                    selector.trim().to_lowercase() != BOXES_SELECTOR
                        && selector_matches(one, selector)
                });
            wanted && !keep.iter().any(|selector| selector_matches(one, selector))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Options

fn given(map: &Map<String, Value>, key: &str) -> Option<Value> {
    map.get(key).filter(|value| !value.is_null()).cloned()
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

fn joined(a: &[Value], b: &[Value]) -> Value {
    Value::Array(a.iter().chain(b).cloned().collect())
}

/// The options a clean runs with: `next` over what was saved (`prev`), or `next` alone when asked to `reset`.
pub fn merge_options(prev: Option<&Options>, next: &Args) -> Options {
    let mut out = Map::new();
    let reset = arg_true(next, "reset");
    if !reset && prev.is_some_and(|p| arg_true(p, "reselect")) {
        out.insert("reselect".into(), json!(true));
    }
    match prev {
        Some(prev) if !reset => {
            for key in ["only", "keep"] {
                out.insert(
                    key.to_owned(),
                    given(next, key)
                        .or_else(|| given(prev, key))
                        .unwrap_or_else(|| json!([])),
                );
            }
            out.insert(
                "method".to_owned(),
                given(next, "method")
                    .or_else(|| given(prev, "method"))
                    .unwrap_or_else(|| json!("auto")),
            );
            out.insert(
                "overrides".to_owned(),
                joined(arr(prev, "overrides"), arr(next, "overrides")),
            );
            out.insert(
                "range_overrides".to_owned(),
                joined(arr(prev, "range_overrides"), arr(next, "ranges")),
            );
            out.insert(
                "custom_regions".to_owned(),
                joined(arr(prev, "custom_regions"), arr(next, "add")),
            );
            let mut smooth = prev
                .get("smooth")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            if let Some(more) = next.get("smooth").and_then(Value::as_object) {
                smooth.extend(more.clone());
            }
            out.insert("smooth".to_owned(), Value::Object(smooth));
            if let Some(value) = next.get("subsExpand") {
                out.insert("subs_expand".to_owned(), value.clone());
            } else if let Some(value) = prev.get("subs_expand") {
                out.insert("subs_expand".to_owned(), value.clone());
            }
            out.insert(
                "threads".to_owned(),
                match next.get("threads") {
                    Some(value) => value.clone(),
                    None => given(prev, "threads").unwrap_or_else(|| json!(0)),
                },
            );
            if let Some(value) = next.get("device").or_else(|| prev.get("device")) {
                out.insert("device".to_owned(), value.clone());
            }
        }
        _ => {
            out.insert(
                "only".to_owned(),
                given(next, "only").unwrap_or_else(|| json!([])),
            );
            out.insert(
                "keep".to_owned(),
                given(next, "keep").unwrap_or_else(|| json!([])),
            );
            out.insert(
                "method".to_owned(),
                given(next, "method").unwrap_or_else(|| json!("auto")),
            );
            out.insert(
                "overrides".to_owned(),
                given(next, "overrides").unwrap_or_else(|| json!([])),
            );
            out.insert(
                "range_overrides".to_owned(),
                given(next, "ranges").unwrap_or_else(|| json!([])),
            );
            out.insert(
                "custom_regions".to_owned(),
                given(next, "add").unwrap_or_else(|| json!([])),
            );
            if let Some(smooth) = next.get("smooth").filter(|value| truthy(value)) {
                out.insert("smooth".to_owned(), smooth.clone());
            }
            for (from, to) in [
                ("subsExpand", "subs_expand"),
                ("threads", "threads"),
                ("device", "device"),
            ] {
                if let Some(value) = next.get(from) {
                    out.insert(to.to_owned(), value.clone());
                }
            }
        }
    }
    let prior = prev.filter(|_| !reset);
    let mut guides = prior.map_or_else(Vec::new, |p| arr(p, "guides").to_vec());
    for guide in arr(next, "guides") {
        if !guides.contains(guide) {
            guides.push(guide.clone());
        }
    }
    if !guides.is_empty() {
        out.insert("guides".into(), Value::Array(guides));
    }
    if let Some(v) = next
        .get("removeTimestamp")
        .or_else(|| prior.and_then(|p| p.get("remove_timestamp")))
    {
        out.insert("remove_timestamp".into(), v.clone());
    }
    normalize_methods(&mut out);
    out
}

fn validate_guidance(args: &Args, targets: &[Media]) -> Result<(), String> {
    if !args.contains_key("guides") && !args.contains_key("removeTimestamp") {
        return Ok(());
    }
    let settings: engine::overlays::Options = serde_json::from_value(json!({
        "guides": args.get("guides").cloned().unwrap_or_else(|| json!([])),
        "removeTimestamp": args.get("removeTimestamp").cloned().unwrap_or(json!(false))
    }))
    .map_err(|err| format!("Invalid overlay settings. {err}"))?;
    if settings.guides.is_empty() && !args.contains_key("removeTimestamp") {
        return Ok(());
    }
    let [media] = targets else {
        return Err("Name one media item for guides or a camera clock change".into());
    };
    if arg_str(args, "media").is_none_or(|s| s.trim().is_empty()) {
        return Err("Name one media item for guides or a camera clock change".into());
    }
    settings.validate_source(if media.duration > 0. {
        media.duration
    } else {
        f64::MAX
    })
}

/// Migrate the method everywhere it could be saved, including an interrupted
/// job's per-source settings. Preserve explicit keeps, timing and hand boxes.
fn normalize_methods(options: &mut Options) {
    options.remove("model");
    let upgrade = |v: &mut Value| {
        if matches!(v.as_str(), Some("inpaint" | "neural")) {
            *v = json!("auto");
        }
    };
    if let Some(method) = options.get_mut("method") {
        upgrade(method);
    }
    for key in ["overrides", "range_overrides", "custom_regions"] {
        if let Some(rows) = options.get_mut(key).and_then(Value::as_array_mut) {
            for row in rows {
                let method = if key == "overrides" {
                    row.get_mut(1)
                } else {
                    row.get_mut("method")
                };
                if let Some(m) = method {
                    upgrade(m);
                }
            }
        }
    }
}

/// A numeric ID or short hash can refer to entirely different ink after
/// replacing the detector. Retain the old settings for inspection and require
/// a new selection before changing footage. Kinds and hand boxes still work.
fn migrate_selectors(options: &mut Options) {
    let mut names = strings(options, "only");
    names.extend(strings(options, "keep"));
    names.extend(overrides(options).into_iter().map(|(s, _)| s));
    names.extend(
        range_overrides(options)
            .into_iter()
            .filter_map(|r| r.selector),
    );
    if names.iter().any(|s| {
        !matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "boxes" | "logo" | "subs" | "text" | "moving_logo"
        )
    }) {
        options.insert("reselect".into(), json!(true));
    }
}

/// A follow-up pass's ask: only how its chunks are made.
fn follow_up(args: &Args) -> Args {
    let mut out = Map::new();
    for key in ["chunkSeconds", "encoder"] {
        if let Some(value) = args.get(key) {
            out.insert(key.to_owned(), value.clone());
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Cache persistence (`<mediaCache>/clean-v2.json`)

/// A footage's saved clean (`CleanState`).
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CleanState {
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: engine::Coverage,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration: f64,
    pub detections: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Options>,
    /// A shared recording may appear in several edits. Share measured
    /// strokes and chunks, never permission to erase a clock in another edit.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub projects: BTreeMap<String, Options>,
    /// Brief lettering the scan left alone, as it may be part of the scene.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unsure: Vec<engine::Unsure>,
    #[serde(default, rename = "lastStats", skip_serializing_if = "Option::is_none")]
    pub last_stats: Option<Value>,
}

impl CleanState {
    fn settings(&self, project: &str) -> Option<&Options> {
        // Prior releases kept one selection for the recording.
        self.projects.get(project).or(self.options.as_ref())
    }
}

fn state_path(app: &App, source: &str) -> PathBuf {
    app.media.media_dir(source).join(STATE_FILE)
}

/// The saved clean of `source` (a file here), or `None`.
pub fn read_state(app: &App, source: &str) -> Option<CleanState> {
    let text = std::fs::read_to_string(state_path(app, source)).ok()?;
    let mut state: CleanState = serde_json::from_str(&text).ok()?;
    for options in state.options.iter_mut().chain(state.projects.values_mut()) {
        normalize_methods(options);
        if state.version != SCAN_VERSION {
            migrate_selectors(options);
        }
    }
    matches!(state.version, 2..=SCAN_VERSION).then_some(state)
}

pub fn write_state(app: &App, source: &str, state: &CleanState) {
    let file = state_path(app, source);
    let written = (|| -> Result<(), String> {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
        }
        let text = serde_json::to_string_pretty(state).map_err(|error| error.to_string())?;
        crate::files::write_atomic(&file, text.as_bytes()).map_err(|error| error.to_string())
    })();
    if let Err(error) = written {
        diag::warn(
            "clean",
            &format!("saving clean state for {}: {error}", diag::scrub(source)),
        );
    }
}

/// Where a project footage's chunks are kept, and what names them (#72): a cloud source by what it is, in
/// `<cache>/clean-chunks/<16 hex of its sha256>/`; footage only here in its media folder, named by its file.
pub fn chunk_dir_of(app: &App, media: &Media, source: &str) -> (PathBuf, Option<String>) {
    if let Some(id) = media
        .cloud
        .as_ref()
        .map(|cloud| cloud.source.as_str())
        .filter(|id| !id.is_empty())
    {
        return (
            app.store
                .cache_dir()
                .join(CHUNKS_DIR)
                .join(source_folder(id)),
            Some(id.to_owned()),
        );
    }
    (work_dir_for(app, source), None)
}

/// A source's chunk folder name: 16 hex of its id's SHA-256 (ledger.ts `cleanChunksFolder`).
pub fn source_folder(source: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(source.as_bytes());
    digest
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn work_dir_for(app: &App, source: &str) -> PathBuf {
    app.media.media_dir(source).join(CHUNKS_DIR)
}

// ---------------------------------------------------------------------------
// Files

/// What a detection found in a file.
#[derive(Clone, Debug)]
pub struct Detected {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration: f64,
    pub detections: Vec<Value>,
}

/// The cache can cover a different cut in another project. Only report spans
/// in this edit, without trimming the cache or changing selector identities.
/// A forced detection and an unplaced original still examine the whole file.
fn inspect_file(
    app: &App,
    path: &str,
    force: bool,
    cancel: Option<&AtomicBool>,
    ranges: Option<&[[f64; 2]]>,
    progress: impl Fn(f64) + Sync,
) -> Result<Detected, String> {
    let (mut found, _) = scan_file(app, path, force, cancel, ranges, progress)?;
    if let Some(ranges) = ranges {
        found.detections.retain_mut(|item| {
            let Ok(det) = Det::deserialize(&*item) else {
                return false;
            };
            let spans = intersections(&det, ranges);
            let Some(mut bounds) = spans.first().map(|s| s.bbox) else {
                return false;
            };
            for s in &spans {
                let [l, t, r, b] = s.bbox;
                bounds = [
                    bounds[0].min(l),
                    bounds[1].min(t),
                    bounds[2].max(r),
                    bounds[3].max(b),
                ];
            }
            // Keep the pixel coordinates integral, as in the original detection.
            let pixels = |b: [f64; 4]| b.map(|x| x as usize);
            item["bbox"] = json!(pixels(bounds));
            item["spans"] = Value::Array(
                spans
                    .into_iter()
                    .map(|s| {
                        json!({
                            "start": s.start, "end": s.end, "bbox": pixels(s.bbox), "opaque": s.opaque
                        })
                    })
                    .collect(),
            );
            true
        });
    }
    Ok(found)
}

fn intersections(det: &Det, ranges: &[[f64; 2]]) -> Vec<DetSpan> {
    let mut out = Vec::new();
    for &[from, to] in ranges {
        if det.spans.is_empty() && to > from {
            out.push(DetSpan {
                opaque: false,
                start: from,
                end: to,
                bbox: det.bbox,
            });
        }
        for span in &det.spans {
            let (start, end) = (from.max(span.start), to.min(span.end));
            if end > start {
                out.push(DetSpan {
                    start,
                    end,
                    ..*span
                });
            }
        }
    }
    out.sort_by(|a, b| a.start.total_cmp(&b.start));
    out
}

fn scan_file(
    app: &App,
    path: &str,
    force: bool,
    cancel: Option<&AtomicBool>,
    used: Option<&[[f64; 2]]>,
    progress: impl Fn(f64) + Sync,
) -> Result<(Detected, Option<engine::Prepared>), String> {
    let scan = app.cleans.scan(state_path(app, path));
    let _guard = loop {
        if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err("cancelled".to_owned());
        }
        if let Some(guard) = scan.try_lock_for(Duration::from_millis(200)) {
            break guard;
        }
    };
    let mut existing = read_state(app, path);
    let previous = existing
        .as_ref()
        .filter(|state| !force && state.version == SCAN_VERSION);
    if let Some(cached) =
        previous.filter(|s| engine::Prepared::covered(&s.coverage, s.fps, s.duration, used))
    {
        return Ok((
            Detected {
                width: cached.width,
                height: cached.height,
                fps: cached.fps,
                duration: cached.duration,
                detections: cached.detections.clone(),
            },
            None,
        ));
    }
    let mut unsure = previous.map_or_else(Vec::new, |state| state.unsure.clone());
    let previous = previous.and_then(|state| {
        Some((
            serde_json::from_value(Value::Array(state.detections.clone())).ok()?,
            state.coverage.clone()?,
        ))
    });
    let (out, prepared, coverage) = edit_engine::util::catch("detecting overlays", || {
        engine::detect_ranges(Path::new(path), used, previous, cancel, progress)
    })
    .and_then(|done| done)?;
    unsure.extend(&out.unsure);
    unsure.sort_by(|a, b| a.start.total_cmp(&b.start));
    let detections = match serde_json::to_value(&out.detections) {
        Ok(Value::Array(all)) => all,
        _ => Vec::new(),
    };
    // A forced scan starts in source order. A partial scan may originally
    // have seen the lower-right mark first. Never silently move a keep or
    // method override onto another mark when the IDs change.
    if let Some(old) = existing
        .as_mut()
        .filter(|s| force && s.version == SCAN_VERSION)
    {
        let changed = old.detections.iter().any(|d| {
            !detections
                .iter()
                .any(|found| d["id"] == found["id"] && d["hash"] == found["hash"])
        });
        if changed {
            for settings in old.options.iter_mut().chain(old.projects.values_mut()) {
                migrate_selectors(settings);
            }
        }
    }
    write_state(
        app,
        path,
        &CleanState {
            version: SCAN_VERSION,
            coverage,
            width: out.width,
            height: out.height,
            fps: out.fps,
            duration: out.duration,
            detections: detections.clone(),
            projects: existing
                .as_ref()
                .map(|one| one.projects.clone())
                .unwrap_or_default(),
            options: existing.as_ref().and_then(|one| one.options.clone()),
            unsure,
            last_stats: existing.and_then(|one| one.last_stats),
        },
    );
    Ok((
        Detected {
            width: out.width,
            height: out.height,
            fps: out.fps,
            duration: out.duration,
            detections,
        },
        Some(prepared),
    ))
}

/// How a clean of a file runs beside its options (`cleanFile`'s `extra`).
#[derive(Default)]
pub struct CleanExtra<'a> {
    pub project: Option<&'a str>,
    pub detections: Option<Vec<Value>>,
    pub prepared: Option<&'a engine::Prepared>,
    pub work_dir: Option<PathBuf>,
    /// What the source is, whichever copy is read (`chunk_dir_of`): its chunks are named by it.
    pub source_id: Option<String>,
    pub chunk_seconds: Option<f64>,
    pub encoder: Option<String>,
    pub cancel: Option<&'a AtomicBool>,
    pub used: Option<Vec<[f64; 2]>>,
    /// The options saved for next time when the run's own differ (what the edit doesn't show left out of it).
    pub saved: Option<Options>,
    /// A preview: its one-stretch ask is never saved as the footage's settings.
    pub preview: bool,
}

/// Cleans `input` into `output` (blocking), and saves what was found and asked.
pub fn clean_file(
    app: &App,
    input: &str,
    output: &Path,
    options: &Options,
    extra: CleanExtra<'_>,
    progress: impl Fn(f64, Option<(usize, usize)>) + Sync,
) -> Result<CleanOutput, String> {
    let scan = if extra.detections.is_none() {
        Some(scan_file(
            app,
            input,
            false,
            extra.cancel,
            extra.used.as_deref(),
            |p| progress(p * 0.1, None),
        )?)
    } else {
        None
    };
    let cached = extra
        .detections
        .as_ref()
        .or_else(|| scan.as_ref().map(|(d, _)| &d.detections));
    let prepared = extra
        .prepared
        .or_else(|| scan.as_ref().and_then(|(_, p)| p.as_ref()));
    if let Some(found) = cached {
        if let Some(refused) = selector_refusal(options, &dets(found)) {
            return Err(refused);
        }
    }
    let work_dir = extra
        .work_dir
        .clone()
        .unwrap_or_else(|| work_dir_for(app, input));
    let mut request = obj(json!({
        "input": input,
        "output": output,
        "work_dir": work_dir,
        "detections": cached,
        "options": options,
        "chunk_seconds": extra.chunk_seconds,
    }));
    if let Some(encoder) = extra.encoder.as_ref().filter(|one| !one.is_empty()) {
        request.insert("encoder".to_owned(), json!(encoder));
    }
    if let Some(used) = &extra.used {
        request.insert("used".to_owned(), json!(used));
    }
    if let Some(source) = &extra.source_id {
        request.insert("source_id".to_owned(), json!(source));
    }
    let request: CleanRequest = serde_json::from_value(Value::Object(request))
        .map_err(|error| format!("clean request: {error}"))?;
    let out = edit_engine::util::catch("cleaning video", || {
        engine::clean_prepared(&request, prepared, extra.cancel, |at| {
            if at.waiting_for_encoder {
                // A cached effect page can outlive the entire hardware wait.
                // Only release it under actual contention for the first slot.
                app.effects.looks.release_gpu_page();
            }
            progress(
                at.fraction,
                (!at.waiting_for_encoder).then_some((at.chunks_done, at.chunks_total)),
            );
        })
    })
    .and_then(|done| done)?;
    if !extra.preview {
        // A scan can have covered additional windows during encoding. Update
        // only our settings and stats, leaving that newer measurement intact.
        let scan = app.cleans.scan(state_path(app, input));
        let _guard = scan.lock();
        let mut state = read_state(app, input).unwrap_or_else(|| CleanState {
            version: SCAN_VERSION,
            coverage: Some(Vec::new()),
            width: out.width,
            height: out.height,
            fps: out.fps,
            duration: out.duration,
            detections: Vec::new(),
            options: None,
            projects: BTreeMap::new(),
            unsure: Vec::new(),
            last_stats: None,
        });
        let mut settings = extra.saved.unwrap_or_else(|| options.clone());
        forget_unmatched(&mut settings, options, &out.unmatched);
        if let Some(project) = extra.project {
            state.projects.insert(project.to_owned(), settings);
        } else {
            state.options = Some(settings);
        }
        state.last_stats = serde_json::to_value(&out.stats).ok();
        write_state(app, input, &state);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Before/after verification sheets (`edit clean verify`, `remove --preview`)

/// Seconds as m:ss.s.
pub fn clock(seconds: f64) -> String {
    let minutes = (seconds / 60.0).floor();
    format!(
        "{}:{:0>4}",
        minutes as i64,
        to_fixed(seconds - minutes * 60.0, 1)
    )
}

/// Up to four times to show before and after: where detections were, else four even samples; inside `within` when
/// only that stretch was cleaned (a preview).
pub fn verification_times(detections: &[Det], duration: f64, within: Option<[f64; 2]>) -> Vec<f64> {
    // A range running past the end is read to the end.
    let to = within.map_or(duration, |span| span[1]).min(duration);
    let from = within.map_or(0.0, |span| span[0]).min(to).max(0.0);
    let mut times: Vec<f64> = Vec::new();
    let add = |times: &mut Vec<f64>, time: f64| {
        let at = time.min(to - 0.05).max(from);
        if !times.iter().any(|one| (one - at).abs() < 0.2) {
            times.push(at);
        }
    };
    // Leave room for the end of a subtitle sequence. One tracked logo can
    // otherwise claim every comparison with its first four positions.
    for detection in detections.iter().filter(|d| d.kind == "subs") {
        let spans = intersections(detection, &[[from, to]]);
        if let Some(last) = spans.len().checked_sub(1) {
            for i in [0, last / 2, last] {
                if let Some(span) = spans.get(i) {
                    add(&mut times, (span.start + span.end) * 0.5);
                }
            }
        }
    }
    for detection in detections {
        if detection.spans.is_empty() {
            add(&mut times, (from + to) / 2.0);
        }
        for span in &detection.spans {
            if times.len() >= 4 {
                break;
            }
            let start = span.start.max(from);
            let end = span.end.min(to);
            if end > start {
                add(&mut times, (start + end) / 2.0);
            }
        }
    }
    if times.is_empty() {
        for share in [0.2, 0.4, 0.6, 0.8] {
            add(&mut times, from + (to - from) * share);
        }
    }
    times.truncate(4);
    times
}

fn scaled(width: u32, height: u32) -> (u32, u32) {
    sheet_size(width, height, SHEET_SIDE)
}

fn sheet_size(width: u32, height: u32, side: u32) -> (u32, u32) {
    let even = |value: f64| ((value / 2.0).floor() * 2.0).max(2.0) as u32;
    let (w, h) = (f64::from(width), f64::from(height));
    if width >= height {
        (side, even(f64::from(side) * h / w.max(1.0)))
    } else {
        (even(f64::from(side) * w / h.max(1.0)), side)
    }
}

fn ffmpeg_argv(rest: &[&str]) -> Vec<String> {
    let mut argv = vec![edit_engine::util::ffmpeg().to_string_lossy().into_owned()];
    argv.extend(rest.iter().map(|one| (*one).to_owned()));
    argv
}

/// One frame of `path` at `time`, scaled for a sheet.
pub(crate) fn raw_frame(
    path: &str,
    time: f64,
    width: u32,
    height: u32,
) -> Result<RgbaImage, String> {
    sheet_frame(path, time, scaled(width, height))
}

fn sheet_frame(path: &str, time: f64, (w, h): (u32, u32)) -> Result<RgbaImage, String> {
    let at = format!("{time:.3}");
    let filter = format!("scale={w}:{h},format=rgba");
    let mut args = vec!["-v", "error"];
    // Never a seek to the start: FFmpeg gives nothing of a still picture it's asked to seek in.
    if time > 0.0 {
        args.extend(["-ss", &at]);
    }
    args.extend([
        "-i",
        path,
        "-frames:v",
        "1",
        "-vf",
        &filter,
        "-f",
        "rawvideo",
        "-",
    ]);
    let argv = ffmpeg_argv(&args);
    let out = crate::process::run(&argv, Duration::from_secs(60))
        .map_err(|error| format!("couldn't read a frame at {} ({error})", clock(time)))?;
    if out.stdout.len() != (w * h * 4) as usize {
        return Err(format!("couldn't read a frame at {}", clock(time)));
    }
    Ok(RgbaImage {
        width: w,
        height: h,
        pixels: out.stdout,
    })
}

/// A window the detector still finds in a cleaned copy.
#[derive(Clone, Debug, Serialize)]
pub struct Window {
    pub id: String,
    pub kind: String,
    pub from: f64,
    pub to: f64,
    pub text: String,
}

/// A before/after sheet and what's still found.
#[derive(Clone, Debug, Serialize)]
pub struct Verification {
    pub sheet: String,
    pub windows: Vec<Window>,
}

/// Verifies `cleaned` against `input` (blocking): a PNG sheet at `sheet` with before/after pairs at the detections'
/// times, and the windows the detector still finds in the cleaned copy (`scan`; else `info`: its size and length).
#[allow(clippy::too_many_arguments)]
pub fn verify_files(
    app: &App,
    input: &str,
    cleaned: &str,
    sheet: &Path,
    detections: &[Det],
    scan: bool,
    info: Option<(u32, u32, f64)>,
    ranges: Option<&[[f64; 2]]>,
) -> Result<Verification, String> {
    let after = if scan {
        inspect_file(app, cleaned, true, None, ranges, |_| {})?
    } else {
        let (width, height, duration) = info.ok_or(
            "verifyFiles without a detector scan needs the cleaned copy's size and duration",
        )?;
        Detected {
            width,
            height,
            fps: 0.0,
            duration,
            detections: Vec::new(),
        }
    };
    let times = match ranges {
        Some(ranges) if !ranges.is_empty() => {
            // First show a sample from each cut. Use remaining space for
            // additional examples in those cuts, never an uncleaned stretch.
            let cuts = ranges
                .iter()
                .filter(|r| r[0] < after.duration && r[1] > r[0])
                .take(4)
                .map(|&r| verification_times(detections, after.duration, Some(r)))
                .collect::<Vec<_>>();
            let times = (0..4)
                .flat_map(|i| cuts.iter().filter_map(move |c| c.get(i).copied()))
                .take(4)
                .collect::<Vec<_>>();
            if times.is_empty() {
                return Err("No readable cleaned interval to verify".into());
            }
            times
        }
        _ => verification_times(detections, after.duration, None),
    };
    let mut images = Vec::new();
    let mut labels = Vec::new();
    let mut remnants = Vec::new();
    let subtitles = detections
        .iter()
        .filter(|d| scan && d.kind == "subs")
        .collect::<Vec<_>>();
    let size = if subtitles.is_empty() {
        scaled(after.width, after.height)
    } else {
        // At thumbnail size a thin outline can shrink below one pixel.
        // Read each frame just once for the comparison and the sheet.
        sheet_size(
            after.width,
            after.height,
            after.width.max(after.height).clamp(SHEET_SIDE, 960),
        )
    };
    for time in times {
        let a = sheet_frame(input, time, size)?;
        let b = sheet_frame(cleaned, time, size)?;
        let cut = ranges
            .and_then(|rs| rs.iter().find(|r| time >= r[0] && time < r[1]))
            .copied()
            .unwrap_or([0., after.duration]);
        for line in &subtitles {
            for span in intersections(line, &[cut])
                .into_iter()
                .filter(|s| time >= s.start && time < s.end)
            {
                if strokes::retained::<4>(
                    &a.pixels,
                    &b.pixels,
                    (size.0 as usize, size.1 as usize),
                    line.scaled_box(span.bbox, size),
                ) {
                    remnants.push(Window {
                        id: line.id.clone(),
                        kind: line.kind.clone(),
                        from: span.start,
                        to: span.end,
                        text: "Possible remaining letters".to_owned(),
                    });
                }
            }
        }
        images.extend([a, b]);
        labels.push(format!("{} before", clock(time)));
        labels.push(format!("{} after", clock(time)));
    }
    let shape = images.iter().fold((1, 1), |(w, h), image| {
        (w.max(image.width), h.max(image.height))
    });
    let plan = edit_engine::sheet::plan(
        images.len(),
        shape,
        edit_engine::sheet::budget_for(images.len(), true),
        Some(2),
        false,
    );
    let composed = edit_engine::sheet::compose(&images, &labels, None, &plan);
    let png = edit_engine::render::encode_png(&composed)?;
    if let Some(dir) = sheet.parent() {
        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    }
    std::fs::write(sheet, png).map_err(|error| error.to_string())?;
    let mut windows: Vec<Window> = dets(&after.detections)
        .into_iter()
        .flat_map(|one| {
            let spans: Vec<(f64, f64)> = if one.spans.is_empty() {
                vec![(0.0, after.duration)]
            } else {
                one.spans
                    .iter()
                    .map(|span| (span.start, span.end))
                    .collect()
            };
            spans
                .into_iter()
                .map(|(from, to)| Window {
                    id: one.id.clone(),
                    kind: one.kind.clone(),
                    from,
                    to,
                    text: one.text.clone(),
                })
                .collect::<Vec<_>>()
        })
        .collect();
    for remnant in remnants {
        if !windows
            .iter()
            .any(|one| one.kind == remnant.kind && one.from < remnant.to && remnant.from < one.to)
        {
            windows.push(remnant);
        }
    }
    Ok(Verification {
        sheet: sheet.to_string_lossy().into_owned(),
        windows,
    })
}

/// Verify each cleaned copy against its original. A source with no overlays
/// in the scanned cuts has no copy. Never let it hide the other sheets, or
/// treat a missing scan, an explicit selection or a new cut as a successful check.
pub fn verify_project_media(
    app: &App,
    id: &str,
    selector: Option<&str>,
) -> Result<Vec<Value>, String> {
    let live = app.store.get(id).ok_or("no such project")?;
    let targets = target_project_media(&live.project, selector)?;
    let mut out = Vec::new();
    let mut unmarked = None;
    for original in targets {
        let played = inspection_ranges(&live.project, &original.id, false);
        if played.as_ref().is_some_and(Vec::is_empty) {
            if selector.is_some() {
                return Err(format!(
                    "{} is completely covered in the edit",
                    original.name
                ));
            }
            continue;
        }
        let Some(copy) = live
            .project
            .media
            .iter()
            .rev()
            .find(|one| one.cleaned_from.as_deref() == Some(original.id.as_str()))
        else {
            if selector.is_none()
                && read_state(app, &state_path_of(app, &original)).is_some_and(|state| {
                    state.version == SCAN_VERSION
                        && state.detections.is_empty()
                        && engine::Prepared::covered(
                            &state.coverage,
                            state.fps,
                            state.duration,
                            played.as_deref(),
                        )
                })
            {
                unmarked.get_or_insert(original.name);
                continue;
            }
            return Err(format!("{} has no cleaned copy yet", original.name));
        };
        let before = local_original_path(app, &original)?;
        let after = local_original_path(app, copy)?;
        let sheet = app
            .store
            .cache_dir()
            .join("clean-verify")
            .join(id)
            .join(format!("{}.png", original.id));
        let detections = read_state(app, &before)
            .map(|state| dets(&state.detections))
            .unwrap_or_default();
        let ranges = if let Some(played) = &played {
            if played.iter().any(|[a, b]| !clean_through(copy, *a, *b)) {
                return Err(format!("{} has new cuts outside the cleaned ranges. Clean this footage again to verify them.", original.name));
            }
            Some(played.as_slice())
        } else {
            copy.cleaned_ranges.as_deref()
        };
        let verified = verify_files(
            app,
            &before,
            &after,
            &sheet,
            &detections,
            true,
            None,
            ranges,
        )?;
        out.push(json!({
            "sheet": verified.sheet,
            "windows": verified.windows,
            "mediaId": original.id,
            "cleanedMediaId": copy.id,
            "name": original.name,
        }));
    }
    if out.is_empty() {
        if let Some(name) = unmarked {
            return Err(format!("{name} has no cleaned copy yet"));
        }
    }
    Ok(out)
}

/// `edit clean remove <project> --preview --range a-b`: a copy cleaned only in that stretch, plus its before/after
/// sheet. The project's media is never replaced or even changed.
pub fn preview_project_clean(
    app: &App,
    id: &str,
    args: &Args,
    span: [f64; 2],
) -> Result<Value, String> {
    let live = app.store.get(id).ok_or("no such project")?;
    let targets = target_project_media(&live.project, arg_str(args, "media").as_deref())?;
    let [original] = targets.as_slice() else {
        return Err("--preview cleans one footage item: name it with --media".to_owned());
    };
    if original.duration > 0.0 && span[0] >= original.duration {
        return Err(format!(
            "the preview range starts at {}, past the footage's end ({})",
            clock(span[0]),
            clock(original.duration)
        ));
    }
    let input = local_original_path(app, original)?;
    validate_guidance(args, &targets)?;
    let state = read_state(app, &input);
    let options = merge_options(state.as_ref().and_then(|s| s.settings(id)), args);
    let dir = app.store.clean_previews(id)?;
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    // An imported preview has its own copy beside the project.
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(&format!("{}-", original.id))
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    let stamp = crate::wyhash::radix36(now_ms());
    let file = dir.join(format!("{}-{stamp}.mp4", original.id));
    let cleaned = clean_file(
        app,
        &input,
        &file,
        &options,
        CleanExtra {
            used: Some(vec![span]),
            chunk_seconds: arg_f64(args, "chunkSeconds"),
            encoder: arg_str(args, "encoder"),
            preview: true,
            ..CleanExtra::default()
        },
        |_, _| {},
    )?;
    let sheet = dir.join(format!("{}-{stamp}.png", original.id));
    let detections = read_state(app, &input)
        .map(|state| dets(&state.detections))
        .unwrap_or_default();
    verify_files(
        app,
        &input,
        &file.to_string_lossy(),
        &sheet,
        &detections,
        false,
        Some((cleaned.width, cleaned.height, cleaned.duration)),
        Some(&[span]),
    )?;
    Ok(json!({
        "mediaId": original.id,
        "name": original.name,
        "file": file,
        "sheet": sheet,
    }))
}

// ---------------------------------------------------------------------------
// The project's footage

/// The media a script plays as one of our finished videos (project.ts `reusedMedia`).
pub(crate) fn reused_media(project: &Project) -> HashSet<String> {
    let mut out = HashSet::new();
    for block in project.script.iter().flat_map(|script| &script.blocks) {
        if let ScriptBlock::Footage {
            label,
            media: Some(media),
            ..
        } = block
        {
            if label == "Reuse (the whole video)" || found(&REUSE_CASE, label) {
                out.insert(media.clone());
            }
        }
    }
    out
}

fn is_footage_video(media: &Media, reused: &HashSet<String>) -> bool {
    media.kind == MediaKind::Video
        && media.duration >= 0.5
        && media.cleans.is_none()
        && media.effect.is_none()
        && !found(&NOT_FOOTAGE, &media.name)
        && !reused.contains(&media.id)
}

/// The untouched original for `selector` (an id, a name, a part of one, or an already-cleaned copy).
fn resolve_original_media<'a>(project: &'a Project, selector: &str) -> Result<&'a Media, String> {
    let lower = selector.to_lowercase();
    let found = project
        .media(selector)
        .or_else(|| project.media.iter().find(|one| one.name == selector))
        .or_else(|| {
            project
                .media
                .iter()
                .find(|one| one.name.to_lowercase().contains(&lower))
        })
        .ok_or_else(|| format!("no media matching '{selector}' in project"))?;
    if let Some(original) = found
        .cleaned_from
        .as_deref()
        .and_then(|id| project.media(id))
    {
        return Ok(original);
    }
    Ok(found)
}

/// The footage a clean of the project takes: every original its video clips play, or the one `selector` names.
pub fn target_project_media(
    project: &Project,
    selector: Option<&str>,
) -> Result<Vec<Media>, String> {
    if let Some(selector) = selector.map(str::trim).filter(|one| !one.is_empty()) {
        return Ok(vec![resolve_original_media(project, selector)?.clone()]);
    }
    let reused = reused_media(project);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for clip in &project.clips {
        let ClipContent::Video { media, .. } = &clip.content else {
            continue;
        };
        let Some(one) = project.media(media) else {
            continue;
        };
        let original = one
            .cleaned_from
            .as_deref()
            .and_then(|id| project.media(id))
            .unwrap_or(one);
        if is_footage_video(original, &reused) && seen.insert(original.id.clone()) {
            out.push(original.clone());
        }
    }
    Ok(out)
}

/// Look up the same recording for detection, cleaning and space estimates.
/// A playback URL or a cached proxy must never become the input to a repair.
fn recording(app: &App, media: &Media) -> Result<Option<PathBuf>, String> {
    let path = Path::new(&media.path);
    let Some(cloud) = media.cloud.as_ref().filter(|c| !c.original.is_empty()) else {
        return Ok(Some(if path.is_file() {
            path.to_owned()
        } else {
            edit_engine::media::analysis_input(path)
        }));
    };
    let cache = app.media.cache();
    if !crate::cloud::valid_key(&cloud.original) {
        return Err(format!("{} has an invalid original key", media.name));
    }
    if let Some(file) =
        crate::cloud_media::original_here(cache, &cloud.original, cloud.size, false)?
    {
        return Ok(Some(file));
    }
    // Older local projects also keep a direct source path.
    Ok((!crate::media::is_local_copy(cache, &media.path)
        && crate::media::playback_key(&media.path).is_none()
        && crate::drives::metadata_blocking(path).is_ok_and(|m| {
            m.is_file() && m.len() > 0 && (cloud.size == 0 || m.len() == cloud.size)
        }))
    .then(|| path.to_owned()))
}

pub fn state_path_of(app: &App, media: &Media) -> String {
    recording(app, media)
        .ok()
        .flatten()
        .or_else(|| {
            let original = &media.cloud.as_ref()?.original;
            crate::cloud::valid_key(original)
                .then(|| crate::cloud_media::local_path(app.media.cache(), original))
        })
        .map_or_else(|| media.path.clone(), |p| p.to_string_lossy().into_owned())
}

pub fn local_original_path(app: &App, media: &Media) -> Result<String, String> {
    if let Some(path) = recording(app, media)? {
        return Ok(path.to_string_lossy().into_owned());
    }
    if media
        .cloud
        .as_ref()
        .is_some_and(|c| crate::cloud_media::local_first::master_coming(app, &c.original))
    {
        return Err(format!(
            "{} only just came in and its original is still being made, ask again in a few minutes",
            media.name
        ));
    }
    Err(format!(
        "{}'s original isn't on this computer yet, and fetching it needs Edit's cloud connection",
        media.name
    ))
}

/// What a detection of one footage found (`ProjectDetectSummary`).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectSummary {
    pub media_id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub played_ranges: Vec<[f64; 2]>,
    pub width: u32,
    pub height: u32,
    pub duration: f64,
    pub detections: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_options: Option<Options>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_stats: Option<Value>,
}

/// One showing of something a clean was to remove: where (shares of the picture) and when (source seconds).
#[derive(Clone, Debug, PartialEq)]
pub struct Looked {
    pub name: String,
    pub area: [f64; 4],
    pub from: f64,
    pub to: f64,
}

/// What `project`'s clean of `media` (an original) was to remove: each thing found and not kept, showing by showing,
/// and each box drawn by hand. Its results are read against these (mcp/tools/results.rs).
pub fn looked_for(app: &App, project: &str, media: &Media) -> Vec<Looked> {
    let Some(state) = read_state(app, &state_path_of(app, media)) else {
        return Vec::new();
    };
    let Some(settings) = state.settings(project) else {
        return Vec::new();
    };
    let (only, keep) = (strings(settings, "only"), strings(settings, "keep"));
    let named = |one: &Det, list: &[String]| list.iter().any(|name| selector_matches(one, name));
    let mut out = Vec::new();
    for one in dets(&state.detections) {
        let [wide, high] = one.frame;
        if named(&one, &keep)
            || !(only.is_empty() || named(&one, &only))
            || wide <= 0.0
            || high <= 0.0
        {
            continue;
        }
        let said = if one.text.is_empty() {
            &one.kind
        } else {
            &one.text
        };
        for span in &one.spans {
            let [a, b, c, d] = span.bbox;
            out.push(Looked {
                name: format!("{} \"{said}\"", one.id),
                area: [a / wide, b / high, c / wide, d / high],
                from: span.start,
                to: span.end,
            });
        }
    }
    for (at, guide) in arr(settings, "guides").iter().enumerate() {
        if let Ok(guide) = engine::overlays::Guide::deserialize(guide) {
            out.push(Looked {
                name: format!("your guide {}", at + 1),
                area: guide.bounds,
                from: guide.start,
                to: guide.end,
            });
        }
    }
    out
}

/// Detects overlays in the project's footage (blocking), under a job row of its own (`clean:<project>:detect`, #98).
pub fn detect_project_media(
    app: &App,
    id: &str,
    media: Option<&str>,
    force: bool,
) -> Result<Vec<DetectSummary>, String> {
    let live = app.store.get(id).ok_or("no such project")?;
    let targets = target_project_media(&live.project, media)?;
    let count = targets.len();
    let key = app.jobs.begin(
        "clean",
        id,
        obj(json!({"files": count, "detect": true})),
        "detect",
        Some(&format!("detecting in {count} file{}", plural(count))),
    );
    let flag = Arc::new(AtomicBool::new(false));
    let run = uuid();
    app.cleans.register(&key, &run, &flag);
    let result = (|| -> Result<Vec<DetectSummary>, String> {
        let mut out = Vec::new();
        let mut targets = targets.clone();
        let stopped = || flag.load(Ordering::Acquire);
        wait_for_masters(app, id, &mut targets, &stopped, &|why| {
            app.jobs.step(&key, why, Map::new())
        });
        for (at, media) in targets.iter().enumerate() {
            app.jobs.step(
                &key,
                &format!("detecting file {} of {count}: {}", at + 1, media.name),
                obj(json!({
                    "file_index": at + 1,
                    "file_count": count,
                    "fraction": 0,
                    "percent": (at * 100) / count.max(1),
                })),
            );
            let source = local_original_path(app, media)?;
            let said = Mutex::new(-1_i64);
            let played_ranges = inspection_ranges(&live.project, &media.id, force);
            let scope = played_ranges.as_deref();
            let found = inspect_file(app, &source, force, Some(&flag), scope, |fraction| {
                let percent =
                    (((at as f64 + fraction) / count.max(1) as f64) * 100.0).floor() as i64;
                let mut last = said.lock();
                if percent != *last {
                    *last = percent;
                    app.jobs
                        .patch(&key, obj(json!({"fraction": fraction, "percent": percent})));
                }
                app.jobs.progressed(&key);
            })?;
            let state = read_state(app, &source);
            out.push(DetectSummary {
                media_id: media.id.clone(),
                played_ranges: played_ranges.unwrap_or_default(),
                name: media.name.clone(),
                width: found.width,
                height: found.height,
                duration: found.duration,
                detections: found.detections,
                saved_options: state.as_ref().and_then(|one| one.settings(id)).cloned(),
                last_stats: state.and_then(|one| one.last_stats),
            });
        }
        Ok(out)
    })();
    app.cleans.unregister(&key, &run);
    match &result {
        Ok(_) => app.jobs.settle_with(
            &key,
            State::Done,
            Settled {
                step: Some(format!("detected in {count} file{}", plural(count))),
                args: obj(json!({"percent": 100, "files": count})),
                ..Settled::default()
            },
        ),
        Err(error) => app.jobs.settle(&key, State::Failed, Some(error), None),
    }
    result
}

// ---------------------------------------------------------------------------
// Where a clean is clean, and what it shows

/// `media` and its cleaned copies.
fn ids_of(project: &Project, media: &str) -> HashSet<String> {
    let mut out: HashSet<String> = project
        .media
        .iter()
        .filter(|one| one.cleaned_from.as_deref() == Some(media))
        .map(|one| one.id.clone())
        .collect();
    out.insert(media.to_owned());
    out
}

/// A named source with no clips can be inspected in full. A clip hidden
/// entirely beneath another has no frames to scan, even on a long original.
fn inspection_ranges(project: &Project, media: &str, force: bool) -> Option<Vec<[f64; 2]>> {
    if force {
        return None;
    }
    let seen = views_of(project, &ids_of(project, media), &covers_of(project));
    (seen.clips > 0).then(|| visible_ranges(&seen, &[]))
}

/// The source seconds of `media` (or a cleaned copy of it) the timeline's picture shows, merged and in the order they
/// first play (#61), then `extra` (what was made from it). Empty when no clip plays it.
pub fn used_ranges(project: &Project, media: &str, extra: &[[f64; 2]]) -> Vec<[f64; 2]> {
    let seen = views_of(project, &ids_of(project, media), &covers_of(project));
    visible_ranges(&seen, extra)
}

fn visible_ranges(seen: &Seen, extra: &[[f64; 2]]) -> Vec<[f64; 2]> {
    let mut played: Vec<(f64, f64, f64)> = seen
        .pieces
        .iter()
        .map(|piece| (piece.from, piece.to, piece.at))
        .collect();
    played.extend(extra.iter().map(|[from, to]| (*from, *to, f64::INFINITY)));
    played.sort_by(|a, b| a.0.total_cmp(&b.0));
    // Overlapping stretches become one, kept at the earliest place either plays.
    let mut merged: Vec<(f64, f64, f64)> = Vec::new();
    for one in played {
        match merged.last_mut() {
            Some(last) if one.0 <= last.1 => {
                last.1 = last.1.max(one.1);
                last.2 = last.2.min(one.2);
            }
            _ => merged.push(one),
        }
    }
    merged.sort_by(|a, b| a.2.total_cmp(&b.2));
    merged.into_iter().map(|(from, to, _)| [from, to]).collect()
}

/// Whether a cleaned copy is clean through source seconds [from, to]: all of it unless `cleaned_ranges` says where.
pub fn clean_through(media: &Media, from: f64, to: f64) -> bool {
    if media.cleaned_from.is_none() {
        return false;
    }
    media.cleaned_ranges.as_ref().is_none_or(|ranges| {
        ranges
            .iter()
            .any(|[a, b]| *a <= from + 0.05 && to <= *b + 0.05)
    })
}

/// The clips of `original` a clean once moved onto a cleaned copy of it, on the original again: put back on purpose
/// (#91).
pub fn put_back(project: &Project, original: &str) -> HashSet<String> {
    let moved: HashSet<&String> = project
        .media
        .iter()
        .filter(|one| one.cleaned_from.as_deref() == Some(original))
        .flat_map(|one| one.moved_clips.iter().flatten())
        .collect();
    project
        .clips
        .iter()
        .filter(|clip| {
            matches!(&clip.content, ClipContent::Video { media, .. } if media == original)
                && moved.contains(&clip.id)
        })
        .map(|clip| clip.id.clone())
        .collect()
}

fn video_media(clip: &Clip) -> Option<&str> {
    match &clip.content {
        ClipContent::Video { media, .. } => Some(media),
        _ => None,
    }
}

/// The originals whose cleaned copy a clip of `project` plays outside where it's clean (`clean_through`).
pub fn played_uncleaned(project: &Project) -> Vec<String> {
    let partly: Vec<&Media> = project
        .media
        .iter()
        .filter(|one| one.cleaned_from.is_some())
        .collect();
    if partly.is_empty() {
        return Vec::new();
    }
    let rate = project.fps();
    let covers = covers_of(project);
    let mut out: Vec<String> = Vec::new();
    // Only what shows counts: a stretch covered by a clip above is no matter until it's uncovered.
    for media in partly {
        let Some(original) = media.cleaned_from.clone() else {
            continue;
        };
        let outside = project.clips.iter().any(|clip| {
            video_media(clip) == Some(media.id.as_str())
                && pieces_of(project, clip, &covers, rate)
                    .iter()
                    .any(|piece| !clean_through(media, piece.from, piece.to))
        });
        // A clip cut in from the original itself since; one put back on it stays there on purpose (#91).
        let back = put_back(project, &original);
        let fresh = project.clips.iter().any(|clip| {
            video_media(clip) == Some(original.as_str())
                && !back.contains(&clip.id)
                && !pieces_of(project, clip, &covers, rate).is_empty()
        });
        if (outside || fresh) && !out.contains(&original) {
            out.push(original);
        }
    }
    out
}

/// `options` for this run with what the edit doesn't show left out (`views`, clean_view.rs): each detection no view
/// sees in any of its spans kept as it is, each added box no view sees dropped; said in `notes`. `size` is the source's.
pub fn unshown(
    options: &Options,
    detections: &[Det],
    views: &[View],
    size: (f64, f64),
    notes: &mut Vec<String>,
) -> Options {
    let why = |seen: Unseen| match seen {
        Unseen::Cropped => "cropped by zoom",
        Unseen::NotShown => "not on screen where it plays",
    };
    let keep = strings(options, "keep");
    let mut left: Vec<String> = Vec::new();
    for one in detections {
        if keep.contains(&one.id) {
            continue;
        }
        let (w, h) = if one.frame[0] > 0.0 && one.frame[1] > 0.0 {
            (one.frame[0], one.frame[1])
        } else {
            size
        };
        let share = |area: [f64; 4]| -> Option<Rect> {
            (w > 0.0 && h > 0.0).then(|| [area[0] / w, area[1] / h, area[2] / w, area[3] / h])
        };
        let spans: Vec<(Option<Rect>, f64, f64)> = if one.spans.is_empty() {
            vec![(share(one.bbox), 0.0, f64::INFINITY)]
        } else {
            one.spans
                .iter()
                .map(|span| (share(span.bbox), span.start, span.end))
                .collect()
        };
        // An unknown size is seen; one span seen is the whole detection seen.
        let each: Vec<Option<Unseen>> = spans
            .iter()
            .map(|(area, from, to)| area.and_then(|area| unseen(views, area, *from, *to)))
            .collect();
        if each.iter().any(Option::is_none) {
            continue;
        }
        left.push(one.id.clone());
        let seen = if each.contains(&Some(Unseen::Cropped)) {
            Unseen::Cropped
        } else {
            Unseen::NotShown
        };
        notes.push(format!(
            "{}: not visible in the edit ({}), skipped",
            one.id,
            why(seen)
        ));
    }
    let all = regions(options);
    let count = all.len();
    let mut kept_regions = Vec::new();
    for (index, (region, raw)) in all.into_iter().enumerate() {
        let seen = share_of(&region.bbox, size.0, size.1).and_then(|area| {
            unseen(
                views,
                area,
                region.start.unwrap_or(0.0),
                region.end.unwrap_or(f64::INFINITY),
            )
        });
        match seen {
            Some(seen) => notes.push(format!(
                "{} ({}): not visible in the edit ({}), skipped",
                region
                    .id
                    .clone()
                    .unwrap_or_else(|| format!("custom{}", index + 1)),
                region
                    .bbox
                    .iter()
                    .map(|value| js_text(*value))
                    .collect::<Vec<_>>()
                    .join(","),
                why(seen)
            )),
            None => kept_regions.push(raw),
        }
    }
    if left.is_empty()
        && kept_regions.len() == count
        && arr(options, "guides").is_empty()
        && !arg_true(options, "remove_timestamp")
    {
        return options.clone();
    }
    let mut out = options.clone();
    let mut keep_all: Vec<String> = Vec::new();
    for one in keep.into_iter().chain(left) {
        if !keep_all.contains(&one) {
            keep_all.push(one);
        }
    }
    out.insert("keep".to_owned(), json!(keep_all));
    out.insert("custom_regions".to_owned(), Value::Array(kept_regions));
    if let Some(Value::Array(guides)) = out.get_mut("guides") {
        guides.retain(|raw| {
            let Ok(g) = serde_json::from_value::<engine::overlays::Guide>(raw.clone()) else {
                return true; // Let validation report a malformed request.
            };
            if let Some(reason) = unseen(views, g.bounds, g.start, g.end) {
                notes.push(format!(
                    "Guided region at {} skipped ({})",
                    clock(g.start),
                    why(reason)
                ));
                return false;
            }
            true
        });
    }
    if arg_true(&out, "remove_timestamp")
        && unseen(views, [0.5, 0., 1., 1. / 6.], 0., f64::INFINITY).is_some()
    {
        out.remove("remove_timestamp");
        notes.push("Camera clock outside the visible edit, skipped".into());
    }
    out
}

/// A guide retained from a previous cut may now be off screen. Check only
/// what this call explicitly requested, before skipping an empty selection.
fn require_visible_requests(given: &Args, visible: &Options) -> Result<(), String> {
    if arr(given, "guides")
        .iter()
        .any(|g| !arr(visible, "guides").contains(g))
        || arg_true(given, "removeTimestamp") && !arg_true(visible, "remove_timestamp")
    {
        return Err("The requested overlay is outside the visible edit. Choose a visible region and source time.".into());
    }
    Ok(())
}

fn has_requests(options: &Options) -> bool {
    !arr(options, "custom_regions").is_empty()
        || !arr(options, "guides").is_empty()
        || arg_true(options, "remove_timestamp")
}

/// Whether the selected detections and additional requests leave anything to remove.
pub fn nothing_left(options: &Options, detections: &[Det]) -> bool {
    if has_requests(options) {
        return false;
    }
    let only = strings(options, "only");
    let keep = strings(options, "keep");
    detections.iter().all(|one| {
        keep.iter().any(|selector| detection_matches(one, selector))
            || (!only.is_empty() && !only.iter().any(|selector| detection_matches(one, selector)))
    })
}

/// Something made from a footage (or a cleaned copy of it): a still grabbed from it, or a file given to an effect.
#[derive(Clone, Debug)]
pub struct Derived {
    /// The project media it is (the still, or the effect's media).
    pub media: String,
    /// The footage it was made from.
    pub from: String,
    pub start: f64,
    pub end: f64,
    pub what: DerivedKind,
}

#[derive(Clone, Debug)]
pub enum DerivedKind {
    Still(stills::StillSource),
    /// The effect's folder and the file in it.
    Effect {
        effect: String,
        file: String,
    },
}

/// What of a project was made from `ids`, and the stills on the timeline with no record of where they're from.
#[derive(Clone, Debug, Default)]
pub struct DerivedOf {
    pub made: Vec<Derived>,
    pub unknown: Vec<String>,
}

/// What a file handed to an effect was made from (effect_kept.ts `Source`).
#[derive(Clone, Debug, Deserialize)]
struct EffectSource {
    media: String,
    from: f64,
    to: f64,
}

fn effect_sources(dir: &Path) -> Vec<(String, EffectSource)> {
    let Ok(text) = std::fs::read_to_string(dir.join(".sources.json")) else {
        return Vec::new();
    };
    let Ok(Value::Object(read)) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    read.into_iter()
        .filter_map(|(file, one)| Some((file, EffectSource::deserialize(&one).ok()?)))
        .collect()
}

/// What of `project` was made from `ids` (a footage and its cleaned copies): stills by their names, effects by their
/// folders' notes; `unknown`: stills on the timeline grabbed before their names said where from.
pub fn derived_of(
    app: &App,
    project_id: &str,
    project: &Project,
    ids: &HashSet<String>,
) -> DerivedOf {
    let mut out = DerivedOf::default();
    let played: HashSet<&str> = project.clips.iter().filter_map(Clip::media_id).collect();
    let mut folders: Vec<(String, String)> = Vec::new();
    for media in &project.media {
        if let Some(effect) = media.effect.as_deref().filter(|one| !one.is_empty()) {
            if !folders.iter().any(|(had, _)| had == effect) {
                folders.push((effect.to_owned(), media.id.clone()));
            }
        } else if media.kind == MediaKind::Image {
            let Some(still) = stills::still_source(&media.name) else {
                continue;
            };
            match still.from.clone() {
                None => {
                    if played.contains(media.id.as_str()) {
                        out.unknown.push(media.id.clone());
                    }
                }
                Some(from) if ids.contains(&from) => out.made.push(Derived {
                    media: media.id.clone(),
                    from,
                    start: (still.time - 0.05).max(0.0),
                    end: still.time + 0.05,
                    what: DerivedKind::Still(still),
                }),
                Some(_) => {}
            }
        }
    }
    let root = app.store.uploads_dir(project_id).join("effects");
    for (effect, media) in folders {
        for (file, source) in effect_sources(&root.join(&effect)) {
            if ids.contains(&source.media) {
                out.made.push(Derived {
                    media: media.clone(),
                    from: source.media,
                    start: source.from,
                    end: source.to,
                    what: DerivedKind::Effect {
                        effect: effect.clone(),
                        file,
                    },
                });
            }
        }
    }
    out
}

/// How like the original a cleaned frame still is inside a removed mark's box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reappearance {
    pub reappears: bool,
    pub mean_diff: f64,
    pub changed_share: f64,
}

/// Whether `cleaned` is still essentially `original` inside `bbox` (RGB24 frames of the same size). Compression noise
/// is small; a removed overlay makes a measurable share of the box differ.
pub fn frame_reappears(
    original: &[u8],
    cleaned: &[u8],
    width: usize,
    height: usize,
    bbox: [f64; 4],
) -> Reappearance {
    let x0 = bbox[0].floor().max(0.0) as usize;
    let y0 = bbox[1].floor().max(0.0) as usize;
    let x1 = (bbox[2].ceil().max(0.0) as usize).min(width);
    let y1 = (bbox[3].ceil().max(0.0) as usize).min(height);
    let pixels = x1.saturating_sub(x0) * y1.saturating_sub(y0);
    let need = width * height * 3;
    if pixels == 0 || original.len() < need || cleaned.len() < need {
        return Reappearance {
            reappears: false,
            mean_diff: 0.0,
            changed_share: 1.0,
        };
    }
    // At most about four thousand positions, spread over the box.
    let step = (pixels / 4096).max(1);
    let (mut total, mut changed, mut count) = (0.0, 0_usize, 0_usize);
    let mut diffs: Vec<f64> = Vec::new();
    let mut at = 0_usize;
    for y in y0..y1 {
        for x in x0..x1 {
            let take = at.is_multiple_of(step);
            at += 1;
            if !take {
                continue;
            }
            let i = (y * width + x) * 3;
            let channel = |k: usize| {
                let (a, b) = (original.get(i + k), cleaned.get(i + k));
                f64::from(a.copied().unwrap_or(0).abs_diff(b.copied().unwrap_or(0)))
            };
            let diff = (channel(0) + channel(1) + channel(2)) / 3.0;
            total += diff;
            diffs.push(diff);
            if diff >= 24.0 {
                changed += 1;
            }
            count += 1;
        }
    }
    let mean_diff = total / count.max(1) as f64;
    let changed_share = changed as f64 / count.max(1) as f64;
    diffs.sort_by(|a, b| b.total_cmp(a));
    let top = diffs
        .get(..diffs.len().div_ceil(100).max(1).min(diffs.len()))
        .unwrap_or(&[]);
    let top_mean = top.iter().sum::<f64>() / top.len().max(1) as f64;
    // The top percentile catches thin letters and small marks that never reach 2% of their box.
    Reappearance {
        reappears: mean_diff < 7.0 && changed_share < 0.02 && top_mean < 18.0,
        mean_diff,
        changed_share,
    }
}

/// `options`' method for `one` at `t`, enough for the post-clean check.
fn clean_method_at(options: &Options, one: &Det, t: f64) -> String {
    let mut method = options
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("auto")
        .to_owned();
    for (selector, given) in overrides(options) {
        if detection_matches(one, &selector) {
            method = given;
        }
    }
    for range in range_overrides(options) {
        let named = range
            .selector
            .as_deref()
            .is_none_or(|selector| detection_matches(one, selector));
        if named && range.start <= t && t < range.end {
            method = range.method;
        }
    }
    method
}

/// The detections `options` still removes somewhere.
fn removed_detections<'a>(options: &Options, detections: &'a [Det]) -> Vec<&'a Det> {
    if options.get("method").and_then(Value::as_str) == Some("keep") {
        return Vec::new();
    }
    let only = strings(options, "only");
    let keep = strings(options, "keep");
    detections
        .iter()
        .filter(|one| {
            !keep.iter().any(|selector| detection_matches(one, selector))
                && (only.is_empty() || only.iter().any(|selector| detection_matches(one, selector)))
        })
        .collect()
}

/// One RGB24 frame of `path` at `time`, read by FFmpeg at low priority; `None` when it can't be read.
fn rgb_frame(path: &str, width: usize, height: usize, time: f64) -> Option<Vec<u8>> {
    let at = format!("{time:.3}");
    let argv = ffmpeg_argv(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-ss",
        &at,
        "-i",
        path,
        "-map",
        "0:v:0",
        "-frames:v",
        "1",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "pipe:1",
    ]);
    let out = crate::process::run(
        &crate::process::low_priority(&argv),
        Duration::from_secs(10),
    )
    .ok()?;
    (out.stdout.len() >= width * height * 3).then_some(out.stdout)
}

/// A shared scan may include unused footage or cuts from an earlier version.
/// Neither a quality warning nor a still for comparison should refer to them.
fn review_spans(one: &Det, options: &Options, used: &[[f64; 2]]) -> Vec<DetSpan> {
    let mut spans = intersections(one, used);
    spans.retain(|s| clean_method_at(options, one, (s.start + s.end) * 0.5) != "keep");
    spans
}

/// After a clean, the removed detections sampled against the original at their times: where the removed pixels are
/// still there (#63). At most eight samples.
#[allow(clippy::too_many_arguments)]
pub fn reappeared_notes(
    input: &str,
    output: &str,
    detections: &[Det],
    options: &Options,
    used: &[[f64; 2]],
    width: u32,
    height: u32,
    duration: f64,
) -> Vec<String> {
    let (w, h) = (width as usize, height as usize);
    let mut samples = Vec::new();
    let mut notes = Vec::new();
    let whole = [[0., duration]];
    let scope = if used.is_empty() { &whole[..] } else { used };
    for one in removed_detections(options, detections) {
        let spans = review_spans(one, options, scope);
        let Some(last) = spans.len().checked_sub(1) else {
            continue;
        };
        if let Some(span) = spans.iter().find(|s| s.opaque) {
            notes.push(format!(
                "Check motion and edges around {} at source time {}. An opaque overlay hid the scene, so the repair is an estimate.",
                one.id, clock((span.start + span.end) * 0.5)
            ));
        }
        let mut picked = vec![0, last / 2, last];
        picked.dedup();
        for index in picked {
            if let Some(span) = spans.get(index) {
                samples.push((
                    one,
                    (span.start + span.end) * 0.5,
                    one.scaled_box(span.bbox, (width, height)),
                ));
            }
        }
    }
    for (one, time, area) in samples.into_iter().take(8) {
        let (before, after) = std::thread::scope(|scope| {
            let before = scope.spawn(|| rgb_frame(input, w, h, time));
            let after = rgb_frame(output, w, h, time);
            (before.join().ok().flatten(), after)
        });
        let (Some(before), Some(after)) = (before, after) else {
            continue;
        };
        let score = frame_reappears(&before, &after, w, h, area);
        let id = &one.id;
        if score.reappears {
            notes.push(format!("{id}: still visible at {} s in the cleaned copy (mean pixel difference {}): check that removal", to_fixed(time, 1), to_fixed(score.mean_diff, 1)));
        } else if one.kind == "subs" && strokes::retained::<3>(&before, &after, (w, h), area) {
            notes.push(format!(
                "Check {id} at source time {} for letters that may still be visible.",
                clock(time)
            ));
        }
    }
    notes
}

/// Why old tracked blurs (`Text blur · <clip>`) are now covering clean picture (#178): their footage clips moved onto
/// the cleaned copy while the blur still overlaps them.
pub fn tracked_blur_notes(project: Option<&Project>, moved: &[String]) -> Vec<String> {
    let Some(project) = project.filter(|_| !moved.is_empty()) else {
        return Vec::new();
    };
    let prefix = format!("{TRACKED} · ");
    let mut notes = Vec::new();
    for blur in &project.clips {
        if !matches!(blur.content, ClipContent::Adjustment { .. }) {
            continue;
        }
        let Some(owner) = blur
            .name
            .as_deref()
            .and_then(|name| name.strip_prefix(&prefix))
        else {
            continue;
        };
        if !moved.iter().any(|id| id == owner) {
            continue;
        }
        let Some(owner) = project.clips.iter().find(|clip| clip.id == owner) else {
            continue;
        };
        if blur.start < owner.end() && owner.start < blur.end() {
            notes.push(format!(
                "\"{}\" covers frames now clean; remove it or narrow it to what remains",
                blur.name.as_deref().unwrap_or("")
            ));
        }
    }
    notes
}

fn clip_media_mut(clip: &mut Clip) -> Option<&mut String> {
    match &mut clip.content {
        ClipContent::Video { media, .. } | ClipContent::Audio { media, .. } => Some(media),
        _ => None,
    }
}

/// As a clean of `original` ends with its copy `cleaned_id` (its file `cleaned_path` here): each still grabbed from the
/// footage before grabbed again from the copy, its clips moved onto it and the old one dropped when nothing plays it;
/// the rest that's stale said. Its notes.
pub fn after_clean(
    app: &App,
    project_id: &str,
    original: &Media,
    cleaned_id: &str,
    cleaned_path: &Path,
    derived: &DerivedOf,
) -> Vec<String> {
    let mut notes = Vec::new();
    let Some(now) = app.store.get(project_id).map(|live| live.project) else {
        return notes;
    };
    let Some(copy) = now.media(cleaned_id).cloned() else {
        return notes;
    };
    for one in &derived.made {
        if one.from == cleaned_id {
            continue;
        }
        match &one.what {
            DerivedKind::Effect { effect, file } => {
                let picture = one.start == one.end;
                let stem = Path::new(file)
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_else(|| file.clone());
                let at = if picture {
                    format!("at {}", clock(one.start))
                } else {
                    format!("{}–{}", clock(one.start), clock(one.end))
                };
                let how = if picture {
                    format!("effect_picture, time {}", to_fixed(one.start, 2))
                } else {
                    format!(
                        "effect_footage, start {}, end {}",
                        to_fixed(one.start, 2),
                        to_fixed(one.end, 2)
                    )
                };
                notes.push(format!(
                    "effect {effect} ({}): its {file} is {} {at} from before the clean, still showing what was removed: give it again from {cleaned_id} ({how}, as {}) and render it",
                    one.media,
                    one.from,
                    Value::String(stem)
                ));
            }
            DerivedKind::Still(still) => {
                let Some(media) = now.media(&one.media) else {
                    continue;
                };
                if !clean_through(&copy, still.time, still.time) {
                    notes.push(format!(
                        "{} \"{}\": grabbed from {} before the clean, and {cleaned_id} isn't clean at {} s: clean it there, then still_frame it again",
                        one.media, media.name, one.from, to_fixed(still.time, 2)
                    ));
                    continue;
                }
                let mut source = copy.clone();
                if cleaned_path.exists() {
                    source.path = cleaned_path.to_string_lossy().into_owned();
                }
                let grabbed = stills::grab_still(
                    app,
                    project_id,
                    &source,
                    still.time,
                    &still.label,
                    still.crop,
                    "clean",
                )
                .and_then(|fresh| {
                    let old = one.media.clone();
                    let new = fresh.clone();
                    app.store
                        .update(project_id, "clean", move |project| {
                            let mut moved = 0;
                            for clip in &mut project.clips {
                                if let Some(media) = clip_media_mut(clip) {
                                    if *media == old {
                                        *media = new.clone();
                                        moved += 1;
                                    }
                                }
                            }
                            if !project
                                .clips
                                .iter()
                                .any(|clip| clip.media_id() == Some(old.as_str()))
                            {
                                let gone = project
                                    .media
                                    .iter()
                                    .find(|one| one.id == old)
                                    .and_then(|one| one.replaced.clone())
                                    .unwrap_or_default();
                                project.media.retain(|one| one.id != old);
                                // The still taking its place answers to its id (#110).
                                if let Some(taking) =
                                    project.media.iter_mut().find(|one| one.id == new)
                                {
                                    let mut all = taking.replaced.clone().unwrap_or_default();
                                    for id in gone.into_iter().chain([old.clone()]) {
                                        if !all.contains(&id) {
                                            all.push(id);
                                        }
                                    }
                                    taking.replaced = Some(all);
                                }
                            }
                            Ok(moved)
                        })
                        .map(|(_, moved)| (fresh, moved))
                });
                match grabbed {
                    Ok((fresh, moved)) => notes.push(format!(
                        "{} \"{}\": grabbed again from the cleaned footage as {fresh}{}",
                        one.media,
                        media.name,
                        if moved > 0 {
                            format!(", its {moved} clip{} moved onto it", plural(moved))
                        } else {
                            String::new()
                        }
                    )),
                    Err(error) => notes.push(format!(
                        "{} \"{}\": grabbed from {} before the clean and couldn't be grabbed again ({error}): still_frame it again from {cleaned_id} at {} s",
                        one.media, media.name, one.from, to_fixed(still.time, 2)
                    )),
                }
            }
        }
    }
    for id in &derived.unknown {
        let Some(media) = now.media(id) else {
            continue;
        };
        let Some(still) = stills::still_source(&media.name) else {
            continue;
        };
        if still.time > original.duration + 0.5 {
            continue;
        }
        notes.push(format!(
            "{} \"{}\": a still on the timeline with no record of the footage it's from; if it's from {}, still_frame it again from {cleaned_id} at {} s and put it in its place",
            media.id, media.name, original.id, to_fixed(still.time, 2)
        ));
    }
    notes
}

/// What adopting a cleaned copy did.
#[derive(Clone, Debug, Default)]
pub struct Adopted {
    pub imported_id: String,
    pub clips_updated: usize,
    pub not_covered: usize,
    pub moved: Vec<String>,
    pub stayed: Vec<String>,
}

// Import assigns a playback URL in shared edits. Inherit the words at
// that final address, never at a temporary encoder output path.
fn inherit_words(app: &App, original: &Media, file: &str, copy: &Media) {
    let target = app.media.paths(&copy.path).transcript;
    if target.exists() {
        return;
    }
    let Some(words) = [original.path.as_str(), file]
        .into_iter()
        .find_map(|path| std::fs::read(app.media.paths(path).transcript).ok())
    else {
        return;
    };
    if let Some(dir) = target.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if crate::files::write_atomic(&target, &words).is_ok() {
        app.media.set(&copy.path, |s| {
            s.transcript = crate::media::Stage::Ready;
            s.transcript_error = None;
            s.transcript_retry_at = None;
        });
    }
}

/// A cleaned copy of `original` into the project, as a clean ends: imported, marked where it's clean (`used` with the
/// engine's margin; none: all of it), and only the video clips it's clean through moved onto it; earlier cleaned
/// copies no clip plays any more are dropped. Its original's transcript (`transcript_of`'s) is kept on it.
pub fn adopt_cleaned(
    app: &App,
    project_id: &str,
    original: &Media,
    cleaned_path: &Path,
    used: &[[f64; 2]],
    transcript_of: &str,
) -> Result<Adopted, String> {
    let out_dir = app.store.uploads_dir(project_id).join("cleaned");
    let cleaned_text = cleaned_path.to_string_lossy().into_owned();
    let imported = crate::import::import_paths(
        app,
        project_id,
        std::slice::from_ref(&cleaned_text),
        false,
        "clean",
    )?;
    let imported_id = imported.added.first().cloned().ok_or_else(|| {
        imported
            .errors
            .first()
            .cloned()
            .unwrap_or_else(|| format!("failed to import cleaned video {cleaned_text}"))
    })?;
    // Where it's clean: what played as it began, with the engine's margin (none given: all of it).
    let cleaned_in: Option<Vec<[f64; 2]>> = (!used.is_empty()).then(|| {
        used.iter()
            .map(|[from, to]| [(from - USED_MARGIN).max(0.0), to + USED_MARGIN])
            .collect()
    });
    let original_id = original.id.clone();
    let new_id = imported_id.clone();
    let out_prefix = out_dir.clone();
    let (live, (adopted, dropped, obsolete)) =
        app.store.update(project_id, "clean", move |project| {
            let mut adopted = Adopted {
                imported_id: new_id.clone(),
                ..Adopted::default()
            };
            if let Some(copy) = project.media.iter_mut().find(|one| one.id == new_id) {
                copy.cleaned_from = Some(original_id.clone());
                copy.cleaned_ranges = cleaned_in.clone();
            }
            let rate = project.fps();
            let covers = covers_of(project);
            let prior: Vec<Media> = project
                .media
                .iter()
                .filter(|one| {
                    one.cleaned_from.as_deref() == Some(original_id.as_str()) && one.id != new_id
                })
                .cloned()
                .collect();
            let mut replaceable: HashSet<String> = prior.iter().map(|one| one.id.clone()).collect();
            replaceable.insert(original_id.clone());
            // A clip put back on the original after a clean moved it off stays on it (#91), and is said.
            let back = put_back(project, &original_id);
            adopted.stayed = project
                .clips
                .iter()
                .filter(|clip| back.contains(&clip.id))
                .map(|clip| clip.id.clone())
                .collect();
            // Only a clip the new copy is clean through where it shows moves onto it; a stretch a clip above covers
            // doesn't count.
            let mut moves: Vec<(usize, bool)> = Vec::new();
            for (at, clip) in project.clips.iter().enumerate() {
                let Some(media) = video_media(clip) else {
                    continue;
                };
                if !replaceable.contains(media) || back.contains(&clip.id) {
                    continue;
                }
                let pieces = pieces_of(project, clip, &covers, rate);
                let through = cleaned_in.as_ref().is_none_or(|ranges| {
                    pieces.iter().all(|piece| {
                        ranges
                            .iter()
                            .any(|[a, b]| *a <= piece.from + 0.05 && piece.to <= *b + 0.05)
                    })
                });
                moves.push((at, through));
            }
            for (at, through) in moves {
                if !through {
                    adopted.not_covered += 1;
                    continue;
                }
                if let Some(clip) = project.clips.get_mut(at) {
                    if let Some(media) = clip_media_mut(clip) {
                        *media = new_id.clone();
                    }
                    adopted.clips_updated += 1;
                    adopted.moved.push(clip.id.clone());
                }
            }
            // What it moved, with what earlier copies did: a clip of them on the original again was put back on purpose.
            let mut all: Vec<String> = Vec::new();
            for id in prior
                .iter()
                .flat_map(|one| one.moved_clips.iter().flatten())
                .chain(adopted.moved.iter())
            {
                if !all.contains(id) && project.clips.iter().any(|clip| clip.id == *id) {
                    all.push(id.clone());
                }
            }
            if !all.is_empty() {
                if let Some(copy) = project.media.iter_mut().find(|one| one.id == new_id) {
                    copy.moved_clips = Some(all);
                }
            }
            // Superseded prior copies no clip plays any more are dropped, so the disk stays bounded.
            let still_used: HashSet<String> = project
                .clips
                .iter()
                .filter_map(|clip| clip.media_id().map(str::to_owned))
                .collect();
            let mut dropped: Vec<String> = Vec::new();
            let mut obsolete: Vec<String> = Vec::new();
            for old in &prior {
                if !still_used.contains(&old.id) {
                    dropped.push(old.id.clone());
                    if Path::new(&old.path).starts_with(&out_prefix) {
                        obsolete.push(old.path.clone());
                    }
                }
            }
            if !dropped.is_empty() {
                project.media.retain(|one| !dropped.contains(&one.id));
                // Kept on the copy taking their place, with what they had taken the place of (#110).
                if let Some(copy) = project.media.iter_mut().find(|one| one.id == new_id) {
                    let mut replaced = copy.replaced.clone().unwrap_or_default();
                    for old in prior.iter().filter(|one| dropped.contains(&one.id)) {
                        for id in old.replaced.iter().flatten().chain([&old.id]) {
                            if !replaced.contains(id) {
                                replaced.push(id.clone());
                            }
                        }
                    }
                    copy.replaced = Some(replaced);
                }
            }
            Ok((adopted, dropped, obsolete))
        })?;
    if let Some(copy) = live.project.media(&adopted.imported_id) {
        inherit_words(app, original, transcript_of, copy);
    }
    // Said where everyone watching hears it (`edit events`): its clips play another media id now.
    let moved = adopted.moved.len();
    let text = format!(
        "{} cleaned{}{}",
        original.id,
        if dropped.is_empty() {
            format!(": {imported_id}")
        } else {
            format!(" again: {} → {imported_id}", dropped.join(", "))
        },
        if moved > 0 {
            format!(", {moved} clip{} moved onto it", plural(moved))
        } else {
            String::new()
        }
    );
    app.feed.publish_about(
        "clean",
        &text,
        Some(project_id),
        Severity::Info,
        Some(json!({"original": original.id, "media": imported_id, "replaced": dropped, "moved": moved})),
    );
    for file in obsolete {
        let _ = std::fs::remove_file(file);
    }
    Ok(adopted)
}

/// What a clean says of the clips it moved and those it left on the original (#91).
pub fn moved_notes(original: &str, copy: &str, moved: &[String], stayed: &[String]) -> Vec<String> {
    let list = |ids: &[String]| {
        if ids.len() <= 12 {
            ids.join(", ")
        } else {
            format!(
                "{} and {} more",
                ids.get(..12).unwrap_or(ids).join(", "),
                ids.len() - 12
            )
        }
    };
    let mut out = Vec::new();
    if !moved.is_empty() {
        out.push(format!("moved onto {copy}: {}", list(moved)));
    }
    if !stayed.is_empty() {
        out.push(format!("left on {original} as they were put back on it after an earlier clean: {} (point them at {copy} for the cleaned picture)", list(stayed)));
    }
    out
}

// ---------------------------------------------------------------------------
// Runs

/// What a clean of one footage came to (`CleanProjectItemResult`).
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub original_media_id: String,
    pub cleaned_media_id: String,
    pub name: String,
    pub clips_updated: u64,
    pub detections: Vec<Value>,
    pub stats: Value,
    pub chunks_total: u64,
    pub chunks_reused: u64,
    pub chunks_cleaned: u64,
    pub chunks_copied: u64,
    /// Chunks with something to remove that no clip plays, left as they are (#61).
    #[serde(default)]
    pub chunks_unused: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoder: Option<String>,
    /// What the clean left out as the edit doesn't show it, stills grabbed again, and what's stale (#63, #66).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<Vec<String>>,
}

/// What a clean cut off by a restart carries on with (`resume_here`).
#[derive(Clone, Debug, Default)]
pub struct Carried {
    /// Each footage's options as it first worked them out.
    pub plan: Map<String, Value>,
    pub items: Vec<Item>,
    /// The footage done with, every pass of it.
    pub done: Vec<String>,
    /// How many more passes each footage has had (`MOST_PASSES`), and those still to go.
    pub passes: BTreeMap<String, u64>,
    pub again: Vec<String>,
}

/// How a run is asked for beside what it cleans.
#[derive(Default)]
pub struct RunAsk {
    /// `/clean/start`'s ticket: its row keeps what a restart needs.
    pub ticket: Option<String>,
    pub carried: Option<Carried>,
    /// Cleans waiting behind it, carried into its row.
    pub queued: Vec<Value>,
    /// How the cleans before it under the row went.
    pub ended_before: Vec<Value>,
    /// Its cancel, when its caller holds one (a request that may go away).
    pub flag: Option<Arc<AtomicBool>>,
    /// Told once its job row is begun; dropped unsent when it ends before (`spawn_begun`).
    pub begun: Option<std::sync::mpsc::Sender<()>>,
    /// Measured time remaining for a caller deciding whether to wait for this run.
    pub remaining: Option<tokio::sync::watch::Sender<Option<Duration>>>,
}

/// The runs under one job's key: each one's id and its cancel.
type Held = Vec<(String, Arc<AtomicBool>)>;

/// The cleans running in this server: each run's cancel by its job's key, why one was cancelled, and the machine's
/// one turn.
#[derive(Default)]
pub struct Cleans {
    // Foreground detection shares an in-flight scan of a queued edit.
    scans: Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>,
    preparing: Mutex<HashSet<String>>,
    runs: Mutex<HashMap<String, Held>>,
    causes: Mutex<HashMap<String, String>>,
    turn: Mutex<Option<String>>,
}

/// The machine's clean turn, held while a clean runs.
struct Turn<'a>(&'a Cleans, crate::scheduler::Lease);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        *self.0.turn.lock() = None;
    }
}

impl Cleans {
    fn scan(&self, key: PathBuf) -> Arc<Mutex<()>> {
        let mut scans = self.scans.lock();
        scans.retain(|_, scan| scan.strong_count() != 0);
        let gate = scans.entry(key).or_default();
        if let Some(pending) = gate.upgrade() {
            return pending;
        }
        let pending = Arc::new(Mutex::new(()));
        *gate = Arc::downgrade(&pending);
        pending
    }

    fn register(&self, key: &str, run: &str, flag: &Arc<AtomicBool>) {
        self.runs
            .lock()
            .entry(key.to_owned())
            .or_default()
            .push((run.to_owned(), Arc::clone(flag)));
    }

    fn unregister(&self, key: &str, run: &str) {
        let mut runs = self.runs.lock();
        if let Some(list) = runs.get_mut(key) {
            list.retain(|(one, _)| one != run);
            if list.is_empty() {
                runs.remove(key);
            }
        }
    }

    /// Cancels every run of `key` (but `except`); whether there was one.
    fn abort_except(&self, key: &str, except: Option<&str>) -> bool {
        let runs = self.runs.lock();
        let mut any = false;
        for (run, flag) in runs.get(key).into_iter().flatten() {
            if except != Some(run.as_str()) {
                flag.store(true, Ordering::Release);
                any = true;
            }
        }
        any
    }

    /// Cancels every run of `key` (a clean's or a detection's); whether there was one.
    pub fn cancel(&self, key: &str) -> bool {
        self.abort_except(key, None)
    }

    /// How many runs of `key` are under way here.
    pub fn running(&self, key: &str) -> usize {
        self.runs.lock().get(key).map_or(0, Vec::len)
    }

    /// Cancels every run of `key`, each noted as cancelled for `cause` (an agent's newer ask); whether there was one.
    pub fn cancel_because(&self, key: &str, cause: &str) -> bool {
        let runs: Vec<String> = self
            .runs
            .lock()
            .get(key)
            .map(|list| list.iter().map(|(run, _)| run.clone()).collect())
            .unwrap_or_default();
        let mut causes = self.causes.lock();
        for run in &runs {
            causes.insert(run.clone(), cause.to_owned());
        }
        drop(causes);
        self.abort_except(key, None)
    }

    /// The clean holding the machine's turn, by its project's name.
    pub fn ahead(&self) -> Option<String> {
        self.turn.lock().clone()
    }
}

/// A run's hold on its job row: only the run whose row it is writes to it (#90).
struct Run<'a> {
    app: &'a App,
    key: String,
    id: String,
    most: AtomicU64,
    remaining: Option<tokio::sync::watch::Sender<Option<Duration>>>,
}

impl Run<'_> {
    fn my_job(&self) -> Option<Job> {
        self.app
            .jobs
            .get(&self.key)
            .filter(|job| job.args.get("run").and_then(Value::as_str) == Some(self.id.as_str()))
    }

    fn mine(&self) -> bool {
        self.my_job().is_some()
    }

    fn note(&self, fields: Map<String, Value>) {
        if self.mine() {
            self.app.jobs.patch(&self.key, fields);
        }
    }

    fn step(&self, text: &str, fields: Map<String, Value>) {
        if self.mine() {
            self.app.jobs.step(&self.key, text, fields);
        }
    }

    fn progressed(&self) {
        if let Some(job) = self.my_job() {
            if let Some(remaining) = &self.remaining {
                let estimate = crate::jobs::chunk_progress(&job, now_ms())
                    .and_then(|progress| progress.eta_s)
                    .map(Duration::from_secs);
                remaining.send_if_modified(|last| {
                    let changed = *last != estimate;
                    *last = estimate;
                    changed
                });
            }
            self.app.jobs.progressed(&self.key);
        }
    }

    /// Percentages only ever rise: the engine's fraction starts again at 0 for each pass, and a follow-up pass can make
    /// the queue longer.
    fn percent_at(&self, value: f64) -> u64 {
        let percent = value.floor().max(0.0) as u64;
        self.most.fetch_max(percent, Ordering::AcqRel).max(percent)
    }
}

fn options_of(plan: &Map<String, Value>, id: &str) -> Options {
    let mut options = plan
        .get(id)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    normalize_methods(&mut options);
    options
}

/// A queued job carries unverified guides across restarts. Only successful
/// repairs can make those guides or an opt-in clock request persistent.
fn remember_selection(app: &App, src: &str, id: &str, merged: &Options, given: &Args) {
    if !arr(given, "guides").is_empty() || arg_true(given, "removeTimestamp") {
        return;
    }
    let scan = app.cleans.scan(state_path(app, src));
    let _guard = scan.lock();
    if let Some(mut state) = read_state(app, src) {
        if state.settings(id) != Some(merged) {
            state.projects.insert(id.to_owned(), merged.clone());
            write_state(app, src, &state);
        }
    }
}

/// A guide is saved only once it has matched: one that didn't isn't looked for in the next clean.
fn forget_unmatched(settings: &mut Options, asked: &Options, unmatched: &[usize]) {
    if unmatched.contains(&0) {
        settings.insert("remove_timestamp".to_owned(), json!(false));
    }
    let missed: Vec<Value> = unmatched
        .iter()
        .filter_map(|one| arr(asked, "guides").get(one.checked_sub(1)?).cloned())
        .collect();
    if let Some(guides) = settings.get_mut("guides").and_then(Value::as_array_mut) {
        guides.retain(|guide| !missed.contains(guide));
    }
}

fn guide_name(guide: &Value) -> String {
    let time = |key: &str| guide.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    format!(
        "the {} guide at {}–{} s",
        guide.get("kind").and_then(Value::as_str).unwrap_or("mark"),
        to_fixed(time("start"), 2),
        to_fixed(time("end"), 2),
    )
}

/// What a clean says of the guides that matched nothing while the others went in (#225).
fn unmatched_notes(asked: &Options, unmatched: &[usize]) -> Vec<String> {
    unmatched
        .iter()
        .filter_map(|one| {
            let Some(at) = one.checked_sub(1) else {
                return Some("NOT REMOVED: the camera clock. Its ticking digits couldn't be told apart, so it's as it was.".to_owned());
            };
            let guide = arr(asked, "guides").get(at)?;
            Some(format!(
                "NOT REMOVED: {}, {}. Nothing there matched, or it covers the camera's own text. The other guides were applied. This one wasn't saved: check it with preview_overlays on that stretch, then give only its corrected guide.",
                guide_name(guide),
                guide.get("bounds").map(Value::to_string).unwrap_or_default(),
            ))
        })
        .collect()
}

/// How many places a note names before it only counts the rest.
const NAMED: usize = 12;

/// `12.40–12.53 s`, the first few of them.
fn times(all: impl IntoIterator<Item = [f64; 2]>) -> String {
    let mut all = all.into_iter();
    let named = all.by_ref().take(NAMED);
    let named = named.map(|[start, end]| {
        let (start, end) = (to_fixed(start, 2), to_fixed(end, 2));
        if start == end {
            format!("{start} s")
        } else {
            format!("{start}–{end} s")
        }
    });
    let named = named.collect::<Vec<_>>().join(", ");
    match all.count() {
        0 => named,
        more => format!("{named} and {more} more"),
    }
}

/// What every repaired frame showed afterwards, so nobody has to look at them one by one (#235, #236).
/// `gone` is whether the finished copy showed nothing again (`reappeared_notes`).
fn found_notes(asked: &Options, found: &engine::Found, gone: bool) -> Vec<String> {
    let name = |id: &str| {
        let number = id.strip_prefix("guide ").and_then(|n| n.parse().ok());
        let guide = number.and_then(|n: usize| arr(asked, "guides").get(n.checked_sub(1)?));
        guide.map_or_else(|| id.to_owned(), guide_name)
    };
    let seconds = |all: &engine::Times| {
        let all = all.iter().map(|one| one.map(|ms| ms as f64 / 1000.));
        times(all.collect::<Vec<_>>())
    };
    let mut notes = Vec::new();
    if !found.guided.is_empty() {
        let each = found.guided.iter();
        let each = each
            .map(|(guide, all)| format!("{}: {}", name(&format!("guide {guide}")), seconds(all)));
        notes.push(format!(
            "Removed, frame for frame in source time. {}.",
            each.collect::<Vec<_>>().join("; ")
        ));
    }
    if found.left.is_empty() && gone {
        let boxes = if arr(asked, "add").is_empty() {
            ""
        } else {
            " Only the hand-drawn boxes aren't checked: look at those."
        };
        notes.push(format!("Every repaired frame was checked: nothing removed can still be read, so none of them needs a look for that.{boxes}"));
    } else if !found.left.is_empty() {
        let each = found.left.iter();
        let each = each.map(|(id, all)| format!("{}: {}", name(id), seconds(all)));
        notes.push(format!(
            "STILL READABLE after the repair, in source time: {}. Look at those. Nothing else that was removed can be read.",
            each.collect::<Vec<_>>().join("; ")
        ));
    }
    notes
}

/// The brief lettering that was left alone in what's played, with its place, unless a guide or a box took it.
fn unsure_notes(
    unsure: &[engine::Unsure],
    asked: &Options,
    used: &[[f64; 2]],
    (width, height): (u32, u32),
) -> Option<String> {
    let place = |b: (usize, usize, usize, usize)| {
        let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
        [
            b.0 as f64 / w,
            b.1 as f64 / h,
            b.2 as f64 / w,
            b.3 as f64 / h,
        ]
    };
    let guides = arr(asked, "guides");
    let guided = |one: &engine::Unsure| {
        guides.iter().any(|guide| {
            let at = |key: &str| guide.get(key).and_then(Value::as_f64).unwrap_or(0.0);
            let bounds = guide.get("bounds").and_then(Value::as_array);
            let [l, t, r, b] = place(one.bbox);
            at("start") < one.end
                && at("end") > one.start
                && bounds.is_some_and(|area| {
                    let edge = |i: usize| area.get(i).and_then(Value::as_f64).unwrap_or(0.0);
                    edge(0) < r && edge(2) > l && edge(1) < b && edge(3) > t
                })
        })
    };
    let left = unsure
        .iter()
        .filter(|one| used.is_empty() || used.iter().any(|r| one.start < r[1] && one.end > r[0]))
        .filter(|one| !guided(one))
        .collect::<Vec<_>>();
    if left.is_empty() {
        return None;
    }
    let each = left.iter().take(NAMED).map(|one| {
        let place = place(one.bbox).map(|share| to_fixed(share, 2)).join(",");
        format!("{} [{place}]", times([[one.start, one.end]]))
    });
    let more = match left.len().saturating_sub(NAMED) {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    Some(format!(
        "Left alone, as it may be part of the scene: lettering on screen for under a second at {}{more}. Look at those, and guide the ones that are captions.",
        each.collect::<Vec<_>>().join("; ")
    ))
}

fn skipped(original: &Media, detections: Vec<Value>, notes: Vec<String>) -> Item {
    Item {
        original_media_id: original.id.clone(),
        cleaned_media_id: original.id.clone(),
        name: original.name.clone(),
        clips_updated: 0,
        detections,
        stats: zero_stats(),
        chunks_total: 0,
        chunks_reused: 0,
        chunks_cleaned: 0,
        chunks_copied: 0,
        chunks_unused: 0,
        backend: None,
        encoder: None,
        notes: Some(notes),
    }
}

fn zero_stats() -> Value {
    json!({"math": 0, "texture": 0, "smooth": 0, "kept": 0})
}

/// Cleans the project's footage (blocking), under its job row `clean:<project>`: each footage detected, its options
/// worked out and saved as it starts, cleaned where the edit shows it, and adopted. Its items.
pub fn clean_project_media(
    app: &Arc<App>,
    project_id: &str,
    args: &Args,
    ask: RunAsk,
) -> Result<Vec<Item>, String> {
    let live = app.store.get(project_id).ok_or("no such project")?;
    let targets = target_project_media(&live.project, arg_str(args, "media").as_deref())?;
    validate_guidance(args, &targets)?;
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    let RunAsk {
        ticket,
        carried,
        queued,
        ended_before,
        flag,
        begun: told,
        remaining,
    } = ask;
    let follow_args = follow_up(args);

    // The pass's settings are fixed before its first frame of work, saved ones winning over its sparse follow-up
    // asks. A restart whose saved settings are gone stops rather than quietly cleaning everything by default (#170).
    let mut plan = carried
        .as_ref()
        .map(|one| one.plan.clone())
        .unwrap_or_default();
    for original in &targets {
        if plan.contains_key(&original.id) {
            continue;
        }
        let followup = carried
            .as_ref()
            .is_some_and(|one| one.again.contains(&original.id));
        let initial = if followup { &follow_args } else { args };
        let state = read_state(app, &state_path_of(app, original));
        let saved = state.as_ref().and_then(|s| s.settings(project_id));
        if carried.is_some() && saved.is_none() && !arg_true(args, "reset") {
            return Err(format!("can't carry on the clean: {} has no saved settings from before the restart. Ask for the clean again with the settings to use.", original.name));
        }
        plan.insert(
            original.id.clone(),
            Value::Object(merge_options(saved, initial)),
        );
    }
    // Selectors are checked for the whole job before any of it runs (#168).
    for original in &targets {
        let mut options = options_of(&plan, &original.id);
        if carried
            .as_ref()
            .is_some_and(|ask| ask.plan.contains_key(&original.id))
            && read_state(app, &state_path_of(app, original))
                .is_some_and(|s| s.version != SCAN_VERSION)
        {
            migrate_selectors(&mut options);
        }
        if let Some(shape) = selector_shape_refusal(&options) {
            return Err(shape);
        }
        if let Some(state) = read_state(app, &state_path_of(app, original))
            .filter(|s| s.version == SCAN_VERSION && s.coverage.is_none())
        {
            if let Some(refused) = selector_refusal(&options, &dets(&state.detections)) {
                return Err(format!("{}: {refused}", original.name));
            }
        }
    }
    let carried = carried.unwrap_or_default();
    let mut done = carried.done.clone();
    let mut passes = carried.passes.clone();
    let mut again = carried.again.clone();
    let run_id = ticket.clone().unwrap_or_else(uuid);
    let mut begun = obj(json!({"files": targets.len(), "run": run_id}));
    if let Some(ticket) = &ticket {
        begun.insert("ticket".to_owned(), json!(ticket));
        begun.insert("request".to_owned(), Value::Object(args.clone()));
        begun.insert("plan".to_owned(), Value::Object(plan.clone()));
        begun.insert("items".to_owned(), json!(carried.items));
        begun.insert("done".to_owned(), json!(done));
        begun.insert("passes".to_owned(), json!(passes));
        begun.insert("again".to_owned(), json!(again));
        begun.insert("queue".to_owned(), Value::Array(queued.clone()));
        if let Some(last) = ended_before.last() {
            begun.insert("ended".to_owned(), Value::Array(ended_before.clone()));
            // The newest only, all an `edit clean --wait` from before Dec 10 reads.
            begun.insert("previous".to_owned(), last.clone());
        }
    }
    let count = targets.len();
    // What waited behind a clean that waits for room goes behind the one taking its row.
    let asleep = app.jobs.get(&key_of("clean", project_id, ""));
    let behind = queued_cleans(asleep.filter(Job::asleep).as_ref());
    if queued.is_empty() && !behind.is_empty() {
        begun.insert("queue".to_owned(), Value::Array(behind));
    }
    let key = app.jobs.begin(
        "clean",
        project_id,
        begun,
        "",
        Some(&format!("cleaning {count} file{}", plural(count))),
    );
    if let Some(told) = told {
        let _ = told.send(());
    }
    let run = Run {
        app,
        key: key.clone(),
        id: run_id.clone(),
        most: AtomicU64::new(0),
        remaining,
    };
    let flag = flag.unwrap_or_default();
    app.cleans.register(&key, &run_id, &flag);
    let weak: Weak<App> = Arc::downgrade(app);
    let (asked_key, asked_run) = (key.clone(), run_id.clone());
    let cancel_id = app.jobs.cancels(move |asked| {
        if asked != asked_key {
            return None;
        }
        let app = weak.upgrade()?;
        // The project's clean queue is the person's too: stopping the clean stops what waited behind it.
        let mine = app.jobs.get(&asked_key).is_some_and(|job| {
            job.args.get("run").and_then(Value::as_str) == Some(asked_run.as_str())
        });
        if mine {
            app.jobs.patch(&asked_key, obj(json!({"queue": []})));
        }
        app.cleans.cancel(&asked_key);
        Some(Cancelled::default())
    });
    let aborted = || flag.load(Ordering::Acquire);

    let outcome = (|| -> Result<Vec<Item>, crate::failure::Failure> {
        let mut results: Vec<Item> = carried.items.clone();
        // A second run under this key replaces the one before it.
        app.cleans.abort_except(&key, Some(&run_id));
        let mut targets = targets.clone();
        wait_for_masters(app, project_id, &mut targets, &aborted, &|why| {
            run.step(why, Map::new())
        });
        if let Some(ahead) = app.cleans.ahead() {
            run.step(
                &format!("waiting for the clean of {ahead} to end"),
                Map::new(),
            );
        }
        let lease = app
            .scheduler
            .clean(app, project_id, &live.project.name, &flag, |why| {
                run.step(why, Map::new())
            })?;
        *app.cleans.turn.lock() = Some(live.project.name.clone());
        let turn = Turn(&app.cleans, lease);
        if aborted() {
            return Err("cancelled".into());
        }
        run.step(
            &format!("cleaning {count} file{}", plural(count)),
            Map::new(),
        );
        // A footage whose clips were cut in past what its clean covered while it ran goes again (`passes`), its
        // options as saved; carried on after a restart, the footage done with stays done.
        let mut queue: Vec<(Media, Args)> = targets
            .iter()
            .filter(|one| !done.contains(&one.id) && !again.contains(&one.id))
            .map(|one| (one.clone(), args.clone()))
            .collect();
        queue.extend(
            targets
                .iter()
                .filter(|one| again.contains(&one.id))
                .map(|one| (one.clone(), follow_args.clone())),
        );
        let _pins = crate::file_pins::pin(queue.iter().flat_map(|(media, _)| {
            let source = state_path_of(app, media);
            let (work, _) = chunk_dir_of(app, media, &source);
            [PathBuf::from(source), work]
        }));
        room::job(app, &live.project, queue.iter().map(|(media, _)| media))?;
        let before = done.len();
        let finish = |done: &mut Vec<String>, id: &str, total: usize| {
            if !done.iter().any(|one| one == id) {
                done.push(id.to_owned());
            }
            turn.1.progress(done.len() as f64 / total.max(1) as f64);
            // Files skipped for having nothing to remove never get engine progress: their end is progress too (#123).
            run.note(obj(json!({
                "percent": run.percent_at(100.0 * done.len() as f64 / total.max(1) as f64)
            })));
            if ticket.is_some() {
                run.note(obj(json!({"done": done})));
            }
        };
        let mut i = 0;
        while i < queue.len() {
            if aborted() {
                return Err("cancelled".into());
            }
            let Some((original, given)) = queue.get(i).cloned() else {
                break;
            };
            let total = before + queue.len();
            let src = local_original_path(app, &original)?;
            let prev_state = read_state(app, &src);
            let merged = options_of(&plan, &original.id);
            if ticket.is_some() {
                run.note(obj(json!({"media": original.id, "plan": plan})));
            }
            run.step(
                &format!(
                    "detecting file {} of {}: {}",
                    i + 1,
                    queue.len(),
                    original.name
                ),
                obj(json!({
                    "file_index": i + 1,
                    "file_count": queue.len(),
                    "percent": run.percent_at(100.0 * (before + i) as f64 / total as f64),
                })),
            );
            // What the edit shows of it, and what was made from it (see the top).
            let now = app
                .store
                .get(project_id)
                .map_or_else(|| Arc::clone(&live.project), |one| one.project);
            let ids = ids_of(&now, &original.id);
            let derived = derived_of(app, project_id, &now, &ids);
            let seen = views_of(&now, &ids, &covers_of(&now));
            let extra: Vec<[f64; 2]> = derived
                .made
                .iter()
                .map(|one| [one.start, one.end])
                .collect();
            let used = visible_ranges(&seen, &extra);

            // Empty used ranges normally mean "whole source" for an
            // explicitly named media item. Fully occluded clips are different.
            if seen.clips > 0 && used.is_empty() {
                require_visible_requests(&given, &Options::new())?;
                remember_selection(app, &src, project_id, &merged, &given);
                results.push(skipped(
                    &original,
                    vec![],
                    vec!["Every clip is covered by another clip. Nothing was cleaned.".into()],
                ));
                finish(&mut done, &original.id, total);
                i += 1;
                continue;
            }
            let said = Mutex::new(-1_i64);
            let (detected, prepared) = scan_file(
                app,
                &src,
                false,
                Some(&flag),
                (!used.is_empty()).then_some(used.as_slice()),
                |fraction| {
                    let percent = run
                        .percent_at(100. * ((before + i) as f64 + fraction / 10.) / total as f64);
                    let mut last = said.lock();
                    if percent as i64 != *last {
                        *last = percent as i64;
                        run.note(obj(json!({"fraction":fraction,"percent":percent})));
                    }
                    run.progressed();
                },
            )?;
            let detections = detected.detections;
            run.step(
                &format!(
                    "cleaning file {} of {}: {}",
                    i + 1,
                    queue.len(),
                    original.name
                ),
                obj(json!({"media_seconds": original.duration})),
            );
            let found = dets(&detections);
            if let Some(refused) = selector_refusal(&merged, &found) {
                return Err(refused.into());
            }
            // What's asked is saved as it starts, not only as it ends (#90).
            // Save a new guide or clock opt-in only once it has matched.
            // The job itself already carries the request across restarts.
            // Keeping the last mark or clearing a guide or clock can be the sole change. Build
            // from the original even if no automatic mark remains in this cut.
            let restore = (!arr(&given, "keep").is_empty()
                || merged.get("remove_timestamp") == Some(&Value::Bool(false))
                || arg_true(&given, "reset"))
                && now
                    .clips
                    .iter()
                    .filter_map(video_media)
                    .any(|id| id != original.id && ids.contains(id));
            if selected_detections(&merged, &found).is_empty() && !has_requests(&merged) && !restore
            {
                remember_selection(app, &src, project_id, &merged, &given);
                finish(&mut done, &original.id, total);
                i += 1;
                continue;
            }

            let mut notes: Vec<String> = Vec::new();
            let mut run_options = merged.clone();
            if seen.clips > 0 {
                let mut views = seen.views.clone();
                views.extend(derived.made.iter().map(|one| View {
                    from: one.start,
                    to: one.end,
                    rect: WHOLE,
                }));
                let size = prev_state.as_ref().map_or(
                    (f64::from(original.width), f64::from(original.height)),
                    |state| (f64::from(state.width), f64::from(state.height)),
                );
                run_options = unshown(&merged, &found, &views, size, &mut notes);
                require_visible_requests(&given, &run_options)?;
                if nothing_left(&run_options, &found) && !restore {
                    remember_selection(app, &src, project_id, &merged, &given);
                    notes.push(
                        if views.is_empty() {
                            "nothing of it shows in the edit (every clip is covered by one above): not cleaned"
                        } else {
                            "nothing to remove shows in the edit: not cleaned"
                        }
                        .to_owned(),
                    );
                    for note in &notes {
                        diag::info("clean", &format!("{project_id} {}: {note}", original.id));
                    }
                    results.push(skipped(&original, detections, notes));
                    finish(&mut done, &original.id, total);
                    i += 1;
                    continue;
                }
            }

            remember_selection(app, &src, project_id, &merged, &given);
            let (work_dir, source_id) = chunk_dir_of(app, &original, &src);
            let _pinned = crate::file_pins::pin([Path::new(&src), work_dir.as_path()]);
            let receipt = if derived.made.is_empty() && derived.unknown.is_empty() {
                reuse::Receipt::for_request(
                    &work_dir,
                    project_id,
                    &original,
                    Path::new(&src),
                    &given,
                    &run_options,
                    &detections,
                    &used,
                )
            } else {
                None
            };
            if let Some(item) = receipt
                .as_ref()
                .and_then(|r| r.current(app, &now, &original, &ids, &used, &detections))
            {
                results.push(item);
                again.retain(|id| id != &original.id);
                if ticket.is_some() {
                    run.note(obj(json!({"items":results,"again":again})));
                }
                finish(&mut done, &original.id, total);
                i += 1;
                continue;
            }
            room::check(app, &original, &src, &work_dir, &used)?;
            // Its chunk folder marked used now, so a run that only reuses chunks counts as a clean writing there.
            let _ = std::fs::create_dir_all(&work_dir);
            if let Ok(folder) = std::fs::File::open(&work_dir) {
                let _ = folder.set_modified(std::time::SystemTime::now());
            }
            let out_dir = app.store.uploads_dir(project_id).join("cleaned");
            std::fs::create_dir_all(&out_dir).map_err(|error| error.to_string())?;
            let stem = Path::new(&original.name)
                .file_stem()
                .map(|stem| stem.to_string_lossy().replace('/', "-"))
                .unwrap_or_else(|| original.name.replace('/', "-"));
            let out_path = out_dir.join(format!(
                "{stem} (cleaned {}).mp4",
                crate::wyhash::radix36(now_ms())
            ));
            // This file's progress starts afresh (jobs.rs `chunk_progress`): none of the last file's counts carried over.
            run.note(obj(json!({
                "fraction": null,
                "chunks_done": null,
                "chunks_total": null,
                "chunks_since_ms": null,
                "chunks_from": null,
            })));
            let said = Mutex::new((-1_i64, -1_i64, false));
            let waiting = AtomicBool::new(false);
            let cleaned = clean_file(
                app,
                &src,
                &out_path,
                &run_options,
                CleanExtra {
                    project: Some(project_id),
                    saved: (run_options != merged).then(|| merged.clone()),
                    detections: Some(detections.clone()),
                    prepared: prepared.as_ref(),
                    work_dir: Some(work_dir),
                    source_id,
                    chunk_seconds: arg_f64(&given, "chunkSeconds"),
                    encoder: arg_str(&given, "encoder"),
                    cancel: Some(&flag),
                    used: (!used.is_empty()).then(|| used.clone()),
                    preview: false,
                },
                |fraction, chunks| {
                    // Detection has already finished here. A pulse with no
                    // counters means an export still holds the encoder.
                    if chunks.is_none() {
                        if !waiting.swap(true, Ordering::Relaxed) {
                            run.step("Waiting for a video encoder. Switching to CPU if still busy after at most 90s.",Map::new());
                        }
                        run.progressed();
                        return;
                    }
                    if waiting.swap(false, Ordering::Relaxed) {
                        run.step(
                            &format!(
                                "cleaning file {} of {}: {}",
                                i + 1,
                                queue.len(),
                                original.name
                            ),
                            Map::new(),
                        );
                    }
                    let percent =
                        run.percent_at(100.0 * ((before + i) as f64 + fraction) / total as f64);
                    let mut fields = Map::new();
                    let mut last = said.lock();
                    // The engine's first word comes as its chunks start: time left is measured from there.
                    let starting = !last.2;
                    last.2 = true;
                    if starting {
                        fields.insert("chunks_since_ms".to_owned(), json!(now_ms()));
                        fields.insert("chunks_from".to_owned(), json!(fraction));
                    }
                    let chunk_moved = chunks.is_some_and(|(made, _)| made as i64 != last.1);
                    if percent as i64 != last.0 || chunk_moved || starting {
                        last.0 = percent as i64;
                        if let Some((made, of)) = chunks {
                            last.1 = made as i64;
                            fields.insert("chunks_done".to_owned(), json!(made));
                            fields.insert("chunks_total".to_owned(), json!(of));
                        }
                        turn.1.progress(percent as f64 / 100.);
                        fields.insert("percent".to_owned(), json!(percent));
                        fields.insert("fraction".to_owned(), json!(fraction));
                        run.note(fields);
                    }
                    drop(last);
                    run.progressed();
                },
            )?;

            // A copy that didn't go in is no one's: gone with the failure, not left in `cleaned/`.
            let adopted =
                match adopt_cleaned(app, project_id, &original, &cleaned.output, &used, &src) {
                    Ok(adopted) => adopted,
                    Err(error) => {
                        let held = app.store.get(project_id).is_some_and(|live| {
                            live.project
                                .media
                                .iter()
                                .any(|one| Path::new(&one.path) == cleaned.output)
                        });
                        if !held {
                            let _ = std::fs::remove_file(&cleaned.output);
                        }
                        return Err(error.into());
                    }
                };
            notes.extend(unmatched_notes(&run_options, &cleaned.unmatched));
            let unsure = read_state(app, &src).map_or_else(Vec::new, |state| state.unsure);
            let size = (cleaned.width, cleaned.height);
            notes.extend(unsure_notes(&unsure, &run_options, &used, size));
            let seen_again = reappeared_notes(
                &src,
                &cleaned.output.to_string_lossy(),
                &found,
                &run_options,
                &used,
                cleaned.width,
                cleaned.height,
                cleaned.duration,
            );
            if cleaned.chunks_cleaned + cleaned.chunks_reused > 0 {
                notes.extend(found_notes(
                    &run_options,
                    &cleaned.stats.found,
                    seen_again.is_empty(),
                ));
            }
            notes.extend(seen_again);
            notes.extend(tracked_blur_notes(
                app.store
                    .get(project_id)
                    .map(|live| live.project)
                    .as_deref(),
                &adopted.moved,
            ));
            notes.extend(after_clean(
                app,
                project_id,
                &original,
                &adopted.imported_id,
                &cleaned.output,
                &derived,
            ));
            for note in &notes {
                diag::info("clean", &format!("{project_id} {}: {note}", original.id));
            }
            again.retain(|one| *one != original.id);
            if adopted.not_covered > 0
                && passes.get(&original.id).copied().unwrap_or(0) < MOST_PASSES
            {
                *passes.entry(original.id.clone()).or_default() += 1;
                again.push(original.id.clone());
                queue.push((original.clone(), follow_up(&given)));
            }
            reuse::finish(app, project_id, &adopted, &cleaned, receipt, &notes);
            notes.extend(moved_notes(
                &original.id,
                &adopted.imported_id,
                &adopted.moved,
                &adopted.stayed,
            ));
            results.push(Item {
                original_media_id: original.id.clone(),
                cleaned_media_id: adopted.imported_id.clone(),
                name: original.name.clone(),
                clips_updated: adopted.clips_updated as u64,
                detections: match serde_json::to_value(&cleaned.detections) {
                    Ok(Value::Array(all)) => all,
                    _ => Vec::new(),
                },
                stats: serde_json::to_value(&cleaned.stats).unwrap_or_else(|_| zero_stats()),
                chunks_total: cleaned.chunks_total as u64,
                chunks_reused: cleaned.chunks_reused as u64,
                chunks_cleaned: cleaned.chunks_cleaned as u64,
                chunks_copied: cleaned.chunks_copied as u64,
                chunks_unused: cleaned.chunks_unused as u64,
                backend: Some(cleaned.backend.clone()).filter(|one| !one.is_empty()),
                encoder: Some(cleaned.encoder.clone()).filter(|one| !one.is_empty()),
                notes: (!notes.is_empty()).then_some(notes),
            });
            if ticket.is_some() {
                run.note(obj(
                    json!({"items": results, "passes": passes, "again": again}),
                ));
            }
            if !again.contains(&original.id) {
                finish(&mut done, &original.id, before + queue.len());
            }
            i += 1;
        }
        drop(turn);
        if run.mine() {
            if ticket.is_some() {
                app.jobs.settle_with(
                    &key,
                    State::Done,
                    Settled {
                        args: obj(json!({"items": results, "percent": 100})),
                        ..Settled::default()
                    },
                );
            } else if !queued_cleans(app.jobs.get(&key).as_ref()).is_empty() {
                // A ticketless run with cleans queued behind it keeps its row ended, not removed: the queue rides in it.
                app.jobs.settle_with(
                    &key,
                    State::Done,
                    Settled {
                        args: obj(json!({"percent": 100})),
                        ..Settled::default()
                    },
                );
            } else {
                app.jobs.end(&key);
            }
        }
        Ok(results)
    })();

    let outcome = outcome.map_err(|mut error| {
        // A cancel says why (a newer ask, or a person's Stop), never a bare "cancelled" (#90).
        if error.message == "cancelled" || aborted() {
            let cause = app.cleans.causes.lock().get(&run_id).cloned();
            error = crate::failure::Failure::new(format!(
                "cancelled: {}",
                cause.as_deref().unwrap_or("stopped")
            ));
        }
        if !run.mine() {
            return error.message;
        }
        // A clean owned by another caller ends with it. A queued clean can resume here.
        let why = error.message.clone();
        let Some(short) = ticket.as_ref().and_then(|_| room::waits(app, error)) else {
            app.jobs.settle(&key, State::Failed, Some(&why), None);
            return why;
        };
        let line = crate::failure::wait_line(crate::failure::Kind::Room, &why, None);
        app.jobs.wait(&key, &short, Some(&line));
        line
    });
    app.cleans.causes.lock().remove(&run_id);
    app.cleans.unregister(&key, &run_id);
    app.jobs.unshow(cancel_id);
    drain_clean_queue(app, project_id);
    outcome
}

/// The cleans queued behind a project's clean under way (its row's `queue`).
fn queued_cleans(job: Option<&Job>) -> Vec<Value> {
    job.and_then(|job| job.args.get("queue"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// Adds `args` behind the project's clean under way (`true`), in first-asked-first-cleaned order (#168).
pub fn queue_clean(app: &App, project_id: &str, args: &Args, ticket: &str) -> bool {
    let key = key_of("clean", project_id, "");
    let Some(job) = app.jobs.get(&key) else {
        return false;
    };
    if !job.live() || !(app.jobs.owned(&key) || job.asleep()) {
        return false;
    }
    let mut queue = queued_cleans(Some(&job));
    queue.push(json!({"ticket": ticket, "request": args, "at": now_ms()}));
    // `edit jobs` reads the row's step: what it's doing, and how many cleans wait behind it.
    let step = job.step.as_deref().unwrap_or("cleaning");
    let doing = QUEUED_STEP.as_ref().map_or_else(
        || step.to_owned(),
        |queued| queued.replace(step, "").into_owned(),
    );
    let count = queue.len();
    let fields = obj(json!({"queue": queue}));
    if job.state == State::Running {
        app.jobs.step(
            &key,
            &format!("{doing} · {count} queued clean{}", plural(count)),
            fields,
        );
    } else {
        app.jobs.patch(&key, fields);
    }
    true
}

/// How the cleans that ended under `job`'s row went, oldest first.
fn ended_of(job: Option<&Job>) -> Vec<Value> {
    let Some(job) = job else {
        return Vec::new();
    };
    if let Some(ended) = job.args.get("ended").and_then(Value::as_array) {
        return ended.clone();
    }
    match job.args.get("previous") {
        Some(previous) if previous.get("ticket").and_then(Value::as_str).is_some() => {
            vec![previous.clone()]
        }
        _ => Vec::new(),
    }
}

/// Each ticket once, where it first appears; the newest eight.
fn ended_list(records: Vec<Value>) -> Vec<Value> {
    let mut seen: HashSet<String> = HashSet::new();
    let unique: Vec<Value> = records
        .into_iter()
        .filter(|one| {
            let ticket = one
                .get("ticket")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            seen.insert(ticket)
        })
        .collect();
    let skip = unique.len().saturating_sub(8);
    unique.into_iter().skip(skip).collect()
}

fn spawn_clean(name: &str, work: impl FnOnce() + Send + 'static) {
    if let Err(error) = std::thread::Builder::new()
        .name(format!("clean-{name}"))
        .spawn(work)
    {
        diag::warn("clean", &format!("starting a clean: {error}"));
    }
}

/// Starts a clean on a thread of its own and returns once its job row is begun, so a `/clean/status` asked right after
/// finds it (Bun's run began its row before its first await). The wait ends when the run begins its row, or when it
/// ends without one (its sender dropped: nothing to clean, refused, or the thread never started).
fn spawn_begun(name: &str, work: impl FnOnce(std::sync::mpsc::Sender<()>) + Send + 'static) {
    let (begun, wait) = std::sync::mpsc::channel();
    spawn_clean(name, move || work(begun));
    let _ = wait.recv();
}

/// Starts the next clean waiting behind the project's one just ended, in order. The queue rides in the job row's args,
/// so a restart keeps it; the run taking it carries the rest into its own row as it begins.
pub fn drain_clean_queue(app: &Arc<App>, project_id: &str) {
    let key = key_of("clean", project_id, "");
    let job = app.jobs.get(&key);
    if job.as_ref().is_some_and(Job::live) {
        return;
    }
    let queue = queued_cleans(job.as_ref());
    let Some(next) = queue.first().cloned() else {
        return;
    };
    let rest: Vec<Value> = queue.get(1..).unwrap_or(&[]).to_vec();
    // How each run that ended here went, newest last, so every `--wait` still reading finds its own.
    let own: Vec<Value> = match job.as_ref().and_then(|job| {
        job.args
            .get("ticket")
            .and_then(Value::as_str)
            .map(|ticket| (job, ticket))
    }) {
        Some((job, ticket)) => {
            let mut one = obj(json!({"ticket": ticket}));
            if let Some(items) = job.args.get("items").filter(|items| items.is_array()) {
                one.insert("items".to_owned(), items.clone());
            }
            if job.state == State::Failed {
                one.insert("state".to_owned(), json!("failed"));
                one.insert(
                    "error".to_owned(),
                    json!(job
                        .error
                        .clone()
                        .unwrap_or_else(|| "the clean failed".to_owned())),
                );
            }
            vec![Value::Object(one)]
        }
        None => Vec::new(),
    };
    let older = job.as_ref().is_some_and(|job| {
        !job.args.contains_key("ended")
            && job.args.get("skipped").and_then(Value::as_bool) == Some(true)
    });
    let previous = if older {
        ended_list(own.into_iter().chain(ended_of(job.as_ref())).collect())
    } else {
        ended_list(ended_of(job.as_ref()).into_iter().chain(own).collect())
    };
    let ticket = next
        .get("ticket")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let request = next
        .get("request")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let app = Arc::clone(app);
    let project = project_id.to_owned();
    spawn_begun(project_id, move |begun| {
        let result = if app.store.get(&project).is_none() {
            drop(begun);
            Err("no such project".to_owned())
        } else {
            clean_project_media(
                &app,
                &project,
                &request,
                RunAsk {
                    ticket: Some(ticket.clone()),
                    queued: rest.clone(),
                    ended_before: previous.clone(),
                    begun: Some(begun),
                    ..RunAsk::default()
                },
            )
            .map(|_| ())
        };
        // One that ends without taking the row (nothing left to clean, or refused before it began) is crossed off with
        // why, and the one behind it starts: never a queue left standing behind a row no run will end again.
        if let Err(error) = &result {
            diag::warn(
                "clean",
                &format!("{project}: starting its next queued clean: {error}"),
            );
        }
        let Some(row) = app.jobs.get(&key) else {
            return;
        };
        if row.live() || row.args.get("run").and_then(Value::as_str) == Some(ticket.as_str()) {
            return;
        }
        let crossed = match &result {
            Ok(()) => json!({"ticket": ticket, "items": []}),
            Err(why) => json!({"ticket": ticket, "items": [], "state": "failed", "error": why}),
        };
        let mut ended = previous;
        ended.push(crossed.clone());
        app.jobs.patch(
            &key,
            obj(json!({"queue": rest, "ended": ended_list(ended), "previous": crossed})),
        );
        drain_clean_queue(&app, &project);
    });
}

/// `/clean/start`: the project's clean started in the background under a ticket, or queued behind the one under way.
pub fn start(app: &Arc<App>, id: &str, mut args: Args) -> Result<Value, String> {
    args.remove("on");
    args.remove("anywhere");
    let key = key_of("clean", id, "");
    let ticket = uuid();
    let live = app.store.get(id).ok_or("no such project")?;
    let targets = target_project_media(&live.project, arg_str(&args, "media").as_deref())?;
    validate_guidance(&args, &targets)?;
    if queue_clean(app, id, &args, &ticket) {
        return Ok(json!({"key": key, "ticket": ticket, "queued": true}));
    }
    if targets.is_empty() {
        return Ok(json!({"key": key, "items": []}));
    }
    let options: Vec<Value> = targets
        .iter()
        .map(|media| {
            let state = read_state(app, &state_path_of(app, media));
            let options = merge_options(state.as_ref().and_then(|s| s.settings(id)), &args);
            if let Some(reason) = selector_shape_refusal(&options) {
                return Err(reason);
            }
            if let Some(s) = state.filter(|s| s.version == SCAN_VERSION && s.coverage.is_none()) {
                if let Some(reason) = selector_refusal(&options, &dets(&s.detections)) {
                    return Err(reason);
                }
            }
            Ok(json!({"media":media.id, "options":options}))
        })
        .collect::<Result<_, String>>()?;
    let app_for = Arc::clone(app);
    let (project, run_ticket) = (id.to_owned(), ticket.clone());
    // The run records its outcome in its job row, begun before this answers.
    spawn_begun(id, move |begun| {
        let asked = RunAsk {
            ticket: Some(run_ticket),
            begun: Some(begun),
            ..RunAsk::default()
        };
        if let Err(error) = clean_project_media(&app_for, &project, &args, asked) {
            diag::warn("clean", &error);
        }
    });
    Ok(json!({"key": key, "ticket": ticket, "options": options}))
}

/// A clean here cut off by a restart, carried on by the job resumer (#72): one started with a ticket goes on in the
/// background as it was asked, under the same job and ticket; one without (a `/clean/remove` request, whose call ended
/// with the restart, or a detection) is crossed off, its chunks reused when asked again.
pub fn resume_here(app: &Arc<App>, job: &Job) -> Result<(), Resume> {
    let live = app
        .store
        .get(&job.project)
        .ok_or_else(|| Resume::Gone("the project is gone".to_owned()))?;
    let ticket = job
        .args
        .get("ticket")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let request = job.args.get("request").and_then(Value::as_object).cloned();
    let (Some(ticket), Some(request)) = (ticket, request) else {
        return Err(Resume::Gone("its caller (`/clean/remove`'s request, or an Edit before Dec 5) ended with the restart; asked again, it reuses every chunk it made".to_owned()));
    };
    let targets = target_project_media(&live.project, arg_str(&request, "media").as_deref())
        .map_err(|error| Resume::Gone(format!("its footage is gone ({error})")))?;
    if targets.is_empty() {
        return Err(Resume::Gone(
            "no clip plays footage it would clean any more".to_owned(),
        ));
    }
    let carried = Carried {
        plan: job
            .args
            .get("plan")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default(),
        items: arr(&job.args, "items")
            .iter()
            .filter_map(|one| Item::deserialize(one).ok())
            .collect(),
        done: strings(&job.args, "done"),
        passes: job
            .args
            .get("passes")
            .and_then(Value::as_object)
            .map(|all| {
                all.iter()
                    .filter_map(|(id, count)| Some((id.clone(), count.as_u64()?)))
                    .collect()
            })
            .unwrap_or_default(),
        again: strings(&job.args, "again"),
    };
    let queued = arr(&job.args, "queue").to_vec();
    let ended = ended_of(Some(job));
    let app = Arc::clone(app);
    let (project, key) = (job.project.clone(), job.key.clone());
    spawn_clean(&project.clone(), move || {
        let asked = RunAsk {
            ticket: Some(ticket.clone()),
            carried: Some(carried),
            queued,
            ended_before: ended,
            ..RunAsk::default()
        };
        if let Err(error) = clean_project_media(&app, &project, &request, asked) {
            diag::warn(
                "clean",
                &format!("{project}: carrying on its clean: {error}"),
            );
            // Ended before its run took the row over: never left running under its ticket. One out of room again waits.
            let row = app.jobs.get(&key);
            if row.is_some_and(|row| {
                row.live()
                    && !row.asleep()
                    && row.args.get("ticket").and_then(Value::as_str) == Some(ticket.as_str())
            }) {
                app.jobs.settle(&key, State::Failed, Some(&error), None);
                drain_clean_queue(&app, &project);
            }
        }
    });
    Ok(())
}

/// What carries a clean on after a restart (`clean`, and a detection's row, crossed off).
pub fn resumers(app: &Arc<App>) -> Resumers {
    crate::jobs::Resumers::from([crate::jobs::handler(app, "clean", |app, job| async move {
        tokio::task::spawn_blocking(move || resume_here(&app, &job))
            .await
            .map_err(|error| Resume::from(format!("its resume crashed ({error})")))?
    })])
}

/// Each original played past where its cleaned copy is clean, cleaned again here (blocking; `follow`).
pub fn clean_played(app: &Arc<App>, id: &str) {
    let Some(live) = app.store.get(id) else {
        return;
    };
    let key = key_of("clean", id, "");
    if app.jobs.owned(&key)
        || app.cleans.running(&key) > 0
        || app.jobs.get(&key).is_some_and(|job| job.asleep())
    {
        return;
    }
    for media in played_uncleaned(&live.project) {
        diag::info(
            "clean",
            &format!(
                "{id}: {media}'s footage is played past where it was cleaned: cleaning it again"
            ),
        );
        app.feed.publish_about(
            "clean",
            &format!("{media} is played past where it was cleaned: cleaning it again by itself"),
            Some(id),
            Severity::Info,
            None,
        );
        let args = obj(json!({"media": media}));
        let asked = RunAsk {
            ticket: Some(uuid()),
            ..RunAsk::default()
        };
        if let Err(error) = clean_project_media(app, id, &args, asked) {
            diag::warn(
                "clean",
                &format!("{id}: cleaning footage cut in since its clean: {error}"),
            );
            return;
        }
    }
}

/// Footage cut in past what its clean covered, cleaned by itself (#61's follow-up): once a project's saves settle
/// (`FOLLOW_SETTLE`), each original whose cleaned copy a clip plays outside where it's clean is cleaned again in the
/// background (its saved options, every chunk made reused), never beside a clean already running there.
pub fn follow(app: &Arc<App>) {
    let weak = Arc::downgrade(app);
    let mut events = app.store.events.subscribe();
    tokio::spawn(async move {
        use tokio::sync::broadcast::error::RecvError;
        let mut waiting: HashMap<String, tokio::time::Instant> = HashMap::new();
        loop {
            // This wait ends when a project is saved or the earliest settle falls due; the loop ends with the store's
            // events (the server stopped).
            let next = waiting.values().min().copied();
            let received = match next {
                Some(at) => tokio::select! {
                    got = events.recv() => Some(got),
                    () = tokio::time::sleep_until(at) => None,
                },
                None => Some(events.recv().await),
            };
            match received {
                Some(Ok(event)) => {
                    let Some(change) = &event.change else {
                        continue;
                    };
                    if change.origin == "clean" || change.origin == "cloud" {
                        continue;
                    }
                    if played_uncleaned(&change.after.project).is_empty() {
                        continue;
                    }
                    waiting.insert(
                        change.id.clone(),
                        tokio::time::Instant::now() + FOLLOW_SETTLE,
                    );
                }
                Some(Err(RecvError::Lagged(_))) => {}
                Some(Err(RecvError::Closed)) => return,
                None => {
                    let now = tokio::time::Instant::now();
                    let due: Vec<String> = waiting
                        .iter()
                        .filter(|(_, at)| **at <= now)
                        .map(|(id, _)| id.clone())
                        .collect();
                    for id in due {
                        waiting.remove(&id);
                        let Some(app) = weak.upgrade() else {
                            return;
                        };
                        spawn_clean(&id.clone(), move || clean_played(&app, &id));
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clean_only_reports_measured_progress_from_its_own_job() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let key = app.jobs.begin(
            "clean",
            "p",
            obj(json!({
                "run":"original", "chunks_since_ms": now_ms() - 10_000, "fraction":0.01
            })),
            "",
            None,
        );
        let (tell, left) = tokio::sync::watch::channel(None);
        let run = Run {
            app: &app,
            key,
            id: "original".into(),
            most: AtomicU64::new(0),
            remaining: Some(tell),
        };
        run.progressed();
        assert!(left.borrow().is_none());
        run.note(obj(json!({"fraction":0.1})));
        run.progressed();
        let measured = *left.borrow();
        assert!(measured.is_some_and(|time| time >= Duration::from_secs(89)));
        app.jobs
            .patch(&run.key, obj(json!({"run":"replacement","fraction":0.99})));
        run.progressed();
        assert_eq!(*left.borrow(), measured);
    }

    fn det(id: &str, kind: &str, hash: &str) -> Det {
        Det {
            id: id.to_owned(),
            hash: hash.to_owned(),
            kind: kind.to_owned(),
            text: String::new(),
            bbox: [100.0, 900.0, 1800.0, 1000.0],
            frame: [1920.0, 1080.0],
            spans: vec![DetSpan {
                opaque: false,
                start: 1.0,
                end: 3.0,
                bbox: [100.0, 900.0, 1800.0, 1000.0],
            }],
        }
    }

    fn options(value: Value) -> Options {
        obj(value)
    }

    #[test]
    fn selectors_are_checked_as_the_engine_matches_them() {
        let found = vec![det("subs1", "subs", "a1b2"), det("logo1", "logo", "c3d4")];
        assert_eq!(
            selector_choices(&found),
            vec!["subs1", "a1b2", "subs", "logo1", "c3d4", "logo", "boxes"]
        );
        assert_eq!(
            selector_refusal(&options(json!({"only": ["SUBS"]})), &found),
            None
        );
        assert_eq!(
            selector_refusal(&options(json!({"only": ["subs9"]})), &found).unwrap(),
            "nothing matches 'subs9' (valid selectors: subs1, a1b2, subs, logo1, c3d4, logo, boxes)"
        );
        assert!(
            selector_refusal(&options(json!({"only": ["boxes"]})), &found)
                .unwrap()
                .starts_with("'boxes' names manual regions")
        );
        assert!(selector_refusal(
            &options(json!({"only": ["subs"], "overrides": [["logo1", "smooth"]]})),
            &found
        )
        .unwrap()
        .starts_with("override 'logo1': nothing matches it among the detections being cleaned"));
        assert_eq!(
            selected_detections(&options(json!({"keep": ["logo"]})), &found).len(),
            1
        );
        assert_eq!(
            selector_shape_refusal(&options(json!({"only": ["subs2", "a1b2", "boxes"]}))),
            None
        );
        assert!(selector_shape_refusal(&options(json!({"only": ["none"]})))
            .unwrap()
            .starts_with("'none' isn't a selector"));
    }

    #[test]
    fn options_merge_with_what_was_saved_unless_reset() {
        let saved = options(json!({
            "only": ["subs"], "keep": [], "method": "smooth",
            "overrides": [["subs1", "inpaint"]], "range_overrides": [], "custom_regions": [],
            "smooth": {"radius": 3}, "model": null, "threads": 0
        }));
        let next = obj(json!({"overrides": [["subs2", "keep"]], "smooth": {"feather": 2}}));
        let merged = merge_options(Some(&saved), &next);
        assert_eq!(merged["only"], json!(["subs"]));
        assert_eq!(merged["method"], json!("smooth"));
        assert_eq!(
            merged["overrides"],
            json!([["subs1", "auto"], ["subs2", "keep"]])
        );
        assert_eq!(merged["smooth"], json!({"radius": 3, "feather": 2}));
        assert_eq!(merged["threads"], json!(0));
        assert!(!merged.contains_key("device"));
        let reset = merge_options(Some(&saved), &obj(json!({"reset": true, "method": "math"})));
        assert_eq!(
            Value::Object(reset),
            json!({"only": [], "keep": [], "method": "math", "overrides": [], "range_overrides": [], "custom_regions": []})
        );
    }

    #[test]
    fn a_guide_that_matched_nothing_is_said_and_not_saved() {
        let guide = |start: f64| json!({"kind":"subtitle","bounds":[0.2,0.1,0.8,0.2],"start":start,"end":start+2.0});
        let asked = options(json!({"guides":[guide(1.0), guide(8.0)], "remove_timestamp": true}));
        let mut saved = asked.clone();
        forget_unmatched(&mut saved, &asked, &[2]);
        assert_eq!(saved.get("guides"), Some(&json!([guide(1.0)])));
        assert_eq!(saved.get("remove_timestamp"), Some(&json!(true)));
        let notes = unmatched_notes(&asked, &[0, 2]);
        assert_eq!(notes.len(), 2);
        assert!(
            notes[1]
                .starts_with("NOT REMOVED: the subtitle guide at 8.00–10.00 s, [0.2,0.1,0.8,0.2]"),
            "{notes:?}"
        );
        forget_unmatched(&mut saved, &asked, &[0]);
        assert_eq!(saved.get("remove_timestamp"), Some(&json!(false)));
    }

    /// #235, #236: the notes stand in for a look at every frame.
    #[test]
    fn a_clean_says_what_each_guide_removed_and_where_to_look() {
        let guide = |start: f64| json!({"kind":"subtitle","bounds":[0.2,0.6,0.8,0.8],"start":start,"end":start+2.0});
        let asked = options(json!({"guides":[guide(1.0), guide(8.0)]}));
        let mut found = engine::Found::default();
        found.guided.insert(2, vec![[8130, 9570], [9900, 9900]]);
        let notes = found_notes(&asked, &found, true);
        assert_eq!(
            notes[0],
            "Removed, frame for frame in source time. the subtitle guide at 8.00–10.00 s: 8.13–9.57 s, 9.90 s."
        );
        assert!(notes[1].starts_with("Every repaired frame was checked"));
        assert_eq!(found_notes(&asked, &found, false).len(), 1);
        found
            .left
            .insert("subs1".to_owned(), vec![[12_400, 12_530]]);
        let notes = found_notes(&asked, &found, true);
        assert!(notes[1]
            .contains("STILL READABLE after the repair, in source time: subs1: 12.40–12.53 s."));

        let brief = |start: f64| engine::Unsure {
            start,
            end: start + 0.1,
            bbox: (576, 756, 1344, 810),
        };
        // In a guide, out of what's played, and one to look at.
        let all = [brief(8.5), brief(70.0), brief(20.0)];
        let note = unsure_notes(&all, &asked, &[[0.0, 60.0]], (1920, 1080)).unwrap();
        assert!(
            note.contains("at 20.00–20.10 s [0.30,0.70,0.70,0.75]. Look"),
            "{note}"
        );
        assert_eq!(
            unsure_notes(&all[..2], &asked, &[[0.0, 60.0]], (1920, 1080)),
            None
        );
    }

    #[test]
    fn saved_requests_belong_to_the_edit_that_approved_them() {
        let mut state: CleanState = serde_json::from_value(json!({
            "version":SCAN_VERSION, "width":1920, "height":1080, "fps":30.,
            "duration":300., "detections":[], "options":{"keep":["logo"]}
        }))
        .unwrap();
        let guide = json!({"kind":"subtitle","bounds":[0.1,0.6,0.9,0.7],"start":61.0,"end":64.0});
        let next = obj(json!({"guides":[guide],"removeTimestamp":true}));
        let merged = merge_options(state.settings("a"), &next);
        state.projects.insert("a".into(), merged);
        let restored: CleanState = serde_json::from_value(json!(state)).unwrap();
        let again = merge_options(restored.settings("a"), &next);
        assert_eq!(arr(&again, "guides").len(), 1);
        assert!(arg_true(&again, "remove_timestamp"));
        let other = merge_options(restored.settings("b"), &Args::new());
        assert!(!has_requests(&other));
        assert_eq!(other["keep"], json!(["logo"]));
        let reset = merge_options(Some(&again), &obj(json!({"reset":true})));
        assert!(!has_requests(&reset));
        let kept = merge_options(Some(&again), &obj(json!({"removeTimestamp":false})));
        assert!(!arg_true(&kept, "remove_timestamp"));
        assert_eq!(arr(&kept, "guides").len(), 1);
    }

    #[test]
    fn detector_upgrade_never_retargets_a_saved_selector_or_loses_an_explicit_keep() {
        let mut old = options(
            json!({"method":"neural", "model":"retired", "keep":["logo"],
            "range_overrides":[{"start":0,"end":2,"selector":"subs","method":"inpaint"}],
            "custom_regions":[{"method":"inpaint"}]}),
        );
        normalize_methods(&mut old);
        migrate_selectors(&mut old);
        assert_eq!(old["method"], "auto");
        assert_eq!(old["range_overrides"][0]["method"], "auto");
        assert_eq!(old["custom_regions"][0]["method"], "auto");
        assert_eq!(old["keep"], json!(["logo"]));
        assert!(!old.contains_key("model"));
        assert!(selector_shape_refusal(&old).is_none());
        old.insert("keep".into(), json!(["logo1", "abcd"]));
        migrate_selectors(&mut old);
        assert!(selector_shape_refusal(&merge_options(Some(&old), &Args::new())).is_some());
        assert!(
            selector_shape_refusal(&merge_options(Some(&old), &obj(json!({"reset":true}))))
                .is_none()
        );
    }

    #[test]
    fn an_off_screen_guide_is_skipped_even_with_no_other_boxes() {
        let views = [View {
            from: 10.,
            to: 25.,
            rect: WHOLE,
        }];
        let asked = obj(json!({"guides":[
            {"kind":"subtitle","bounds":[0.1,0.6,0.9,0.7],"start":61.0,"end":64.0},
            {"kind":"subtitle","bounds":[0.1,0.6,0.9,0.7],"start":11.0,"end":14.0}
        ]}));
        let mut notes = Vec::new();
        let run = unshown(&asked, &[], &views, (1920., 1080.), &mut notes);
        assert_eq!(arr(&run, "guides").len(), 1);
        assert_eq!(run["guides"][0]["start"], 11.);
        assert_eq!(notes.len(), 1);
    }

    #[test]
    fn a_detection_report_does_not_include_frames_outside_the_cut() {
        let mut one = det("subs1", "subs", "e9a3");
        let shown = [[2.6, 5.], [0., 0.45], [1.5, 1.95]];
        let times = |d: &Det| {
            intersections(d, &shown)
                .into_iter()
                .map(|s| [s.start, s.end])
                .collect::<Vec<_>>()
        };
        assert_eq!(times(&one), vec![[1.5, 1.95], [2.6, 3.]]);
        assert!(intersections(&one, &[[0., 1.], [3., 4.]]).is_empty());
        assert_eq!(one.spans.len(), 1);
        one.spans.clear();
        assert_eq!(times(&one), vec![[0., 0.45], [1.5, 1.95], [2.6, 5.]]);
    }

    #[test]
    fn review_checks_only_played_repairs_and_flags_opaque_spans() {
        let mut one = det("logo1", "logo", "a1b2");
        one.spans[0].opaque = true;
        let scope = [[2.0, 2.5], [5.0, 9.0]];
        let shown = review_spans(&one, &Options::new(), &scope);
        assert_eq!(shown.len(), 1);
        assert!(shown[0].opaque);
        assert_eq!((shown[0].start, shown[0].end), (2.0, 2.5));
        assert!(review_spans(&one, &Options::new(), &scope[1..]).is_empty());
        let kept = options(
            json!({"range_overrides": [{"selector":"logo", "start":2.0, "end":3.0,"method":"keep"}]}),
        );
        assert!(review_spans(&one, &kept, &scope).is_empty());
    }

    #[test]
    fn verification_looks_where_detections_were() {
        let found = vec![det("subs1", "subs", "a1b2")];
        assert_eq!(verification_times(&found, 10.0, None), vec![2.0]);
        assert_eq!(
            verification_times(&[], 10.0, None),
            vec![2.0, 4.0, 6.0, 8.0]
        );
        let within = verification_times(&[], 10.0, Some([5.0, 20.0]));
        assert_eq!(within, vec![6.0, 7.0, 8.0, 9.0]);
        assert_eq!(
            verification_times(&found, 10., Some([1.75, 1.78])),
            vec![1.75]
        );
        assert_eq!(clock(61.25), "1:01.3");
        assert_eq!(to_fixed(1.125, 2), "1.13");
        assert_eq!(to_fixed(-0.001, 2), "0.00");
        assert_eq!(clock(5.0), "0:05.0");
        assert_eq!(scaled(1920, 1080), (320, 180));
        assert_eq!(scaled(1080, 1920), (180, 320));
    }

    #[test]
    fn a_frame_unchanged_inside_its_box_reappears() {
        let (w, h) = (40, 20);
        let original = vec![100_u8; w * h * 3];
        let same = frame_reappears(&original, &original, w, h, [0.0, 0.0, 40.0, 20.0]);
        assert!(same.reappears);
        let mut cleaned = original.clone();
        for value in cleaned.iter_mut().take(w * 10 * 3) {
            *value = 200;
        }
        let changed = frame_reappears(&original, &cleaned, w, h, [0.0, 0.0, 40.0, 20.0]);
        assert!(!changed.reappears);
        assert!((changed.changed_share - 0.5).abs() < 0.01);
    }

    #[test]
    fn a_new_guide_must_be_visible_even_if_an_older_guide_was_trimmed_out() {
        let hint = |start: f64| {
            obj(
                json!({"guides":[{"kind":"logo", "start":start, "end":start+2.,
                  "bounds":[0.1,0.7,0.2,0.8]}]}),
            )
        };
        let old = hint(12.);
        let next = hint(2.);
        let merged = merge_options(Some(&old), &next);
        let views = [View {
            from: 0.,
            to: 6.,
            rect: WHOLE,
        }];
        let visible = unshown(&merged, &[], &views, (1920., 1080.), &mut vec![]);
        assert!(require_visible_requests(&next, &visible).is_ok());
        assert!(require_visible_requests(&old, &visible).is_err());
        assert!(require_visible_requests(&next, &Options::new()).is_err());
        assert!(require_visible_requests(&obj(json!({"removeTimestamp":true})), &visible).is_err());
        assert!(require_visible_requests(&Args::new(), &Options::new()).is_ok());
    }

    #[test]
    fn what_the_edit_never_shows_is_left_out() {
        let found = vec![det("subs1", "subs", "a1b2"), det("logo1", "logo", "c3d4")];
        // Only the middle of the picture is seen, from 0 to 10 s.
        let views = vec![View {
            from: 0.0,
            to: 10.0,
            rect: [0.1, 0.1, 0.9, 0.8],
        }];
        let mut notes = Vec::new();
        let asked = options(
            json!({"keep": [], "custom_regions": [{"bbox": [0, 0, 50, 50], "start": 30, "end": 40}]}),
        );
        let run = unshown(&asked, &found, &views, (1920.0, 1080.0), &mut notes);
        assert_eq!(run["keep"], json!(["subs1", "logo1"]));
        assert_eq!(run["custom_regions"], json!([]));
        assert_eq!(
            notes,
            vec![
                "subs1: not visible in the edit (cropped by zoom), skipped",
                "logo1: not visible in the edit (cropped by zoom), skipped",
                "custom1 (0,0,50,50): not visible in the edit (not on screen where it plays), skipped",
            ]
        );
        assert!(nothing_left(&run, &found));
        assert!(!nothing_left(&asked, &found));
    }

    #[test]
    fn moved_clips_are_listed_twelve_at_most() {
        let many: Vec<String> = (1..=14).map(|n| format!("c{n}")).collect();
        let notes = moved_notes("m1", "m2", &many, &["c20".to_owned()]);
        assert_eq!(
            notes[0],
            "moved onto m2: c1, c2, c3, c4, c5, c6, c7, c8, c9, c10, c11, c12 and 2 more"
        );
        assert_eq!(notes[1], "left on m1 as they were put back on it after an earlier clean: c20 (point them at m2 for the cleaned picture)");
    }

    fn project(value: Value) -> Project {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn an_offline_range_can_use_its_local_original_but_not_a_changed_file_or_proxy() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let cache = app.store.cache_dir();
        let key = "edit/originals/sha256/hash/portion.master.mp4";
        let file = home.path().join("downloaded-range.mp4");
        let mut media: Media = serde_json::from_value(json!({
            "id":"m1","name":"portion.mp4","duration":30,"kind":"video","path":"cloud:offline",
            "cloud":{"source":"sha256:hash","original":key}
        }))
        .unwrap();
        std::fs::write(&file, b"local footage").unwrap();
        crate::cloud_media::remember_local_original(&cache, key, &file);
        assert_eq!(
            local_original_path(&app, &media).unwrap(),
            file.to_string_lossy()
        );
        assert_eq!(state_path_of(&app, &media), file.to_string_lossy());
        std::fs::write(&file, b"other file").unwrap();
        assert!(local_original_path(&app, &media).is_err());
        let proxy = "edit/proxies/hash/playback.mp4";
        media.cloud.as_mut().unwrap().proxy = Some(proxy.to_owned());
        let preview = crate::cloud_media::local_path(&cache, proxy);
        std::fs::create_dir_all(preview.parent().unwrap()).unwrap();
        std::fs::write(&preview, b"preview").unwrap();
        media.path = preview.to_string_lossy().into_owned();
        assert!(local_original_path(&app, &media).is_err());
        let cached = crate::cloud_media::local_path(&cache, key);
        std::fs::create_dir_all(cached.parent().unwrap()).unwrap();
        std::fs::write(&cached, b"short").unwrap();
        media.cloud.as_mut().unwrap().size = 9;
        assert!(local_original_path(&app, &media).is_err());
        std::fs::write(&cached, b"completed").unwrap();
        assert_eq!(
            local_original_path(&app, &media).unwrap(),
            cached.to_string_lossy()
        );
    }

    #[test]
    fn inspections_distinguish_hidden_footage_from_a_whole_source_request() {
        let mut p = project(json!({
            "version": 1, "id": "p1", "name": "test",
            "settings": {"width": 1920, "height": 1080, "fps": 30},
            "tracks": [{"id":"v1","kind":"video"},{"id":"v2","kind":"video"}],
            "media": [
                {"id":"m1","name":"a.mp4","path":"/a.mp4","kind":"video","duration":600,"width":1920,"height":1080,"fps":30},
                {"id":"m2","name":"b.mp4","path":"/b.mp4","kind":"video","duration":60,"width":1920,"height":1080,"fps":30}
            ],
            "clips": [
                {"id":"v","track":"v1","type":"video","media":"m1","start":0,"duration":150},
                {"id":"h","track":"v2","type":"video","media":"m2","start":0,"duration":150}
            ]
        }));
        // covers_of keeps a frame either side of a cut. An equal-length
        // overlap must inspect both edges, while an inset clip is hidden.
        assert_eq!(
            inspection_ranges(&p, "m1", false),
            Some(vec![[0., 1. / 30.], [149. / 30., 5.]])
        );
        let behind = p.clips.first_mut().unwrap();
        behind.start = 1;
        behind.duration = 148;
        assert_eq!(inspection_ranges(&p, "m1", false), Some(vec![]));
        assert_eq!(inspection_ranges(&p, "m2", false), Some(vec![[0., 5.]]));
        assert_eq!(inspection_ranges(&p, "m1", true), None);
        assert_eq!(inspection_ranges(&p, "unplaced", false), None);
    }

    #[test]
    fn played_ranges_merge_in_the_order_they_play() {
        let p = project(json!({
            "version": 1, "id": "p1", "name": "t",
            "settings": {"width": 1920, "height": 1080, "fps": 30},
            "tracks": [{"id": "v1", "kind": "video"}],
            "media": [
                {"id": "m1", "name": "a.mp4", "path": "/a.mp4", "kind": "video", "duration": 600, "width": 1920, "height": 1080, "fps": 30},
                {"id": "m2", "name": "a (cleaned x).mp4", "path": "/c.mp4", "kind": "video", "duration": 600, "width": 1920, "height": 1080, "fps": 30,
                 "cleaned_from": "m1", "cleaned_ranges": [[98, 112]], "moved_clips": ["c2"]}
            ],
            "clips": [
                {"id": "c1", "track": "v1", "start": 0, "duration": 150, "type": "video", "media": "m1", "source_in": 300},
                {"id": "c2", "track": "v1", "start": 150, "duration": 300, "type": "video", "media": "m2", "source_in": 100},
                {"id": "c3", "track": "v1", "start": 450, "duration": 60, "type": "video", "media": "m1", "source_in": 302}
            ]
        }));
        assert_eq!(
            used_ranges(&p, "m1", &[[500.0, 501.0]]),
            vec![[300.0, 305.0], [100.0, 110.0], [500.0, 501.0]]
        );
        let copy = p.media("m2").unwrap();
        assert!(clean_through(copy, 100.0, 110.0));
        assert!(!clean_through(copy, 100.0, 120.0));
        assert!(put_back(&p, "m1").is_empty());
        assert_eq!(played_uncleaned(&p), vec!["m1".to_owned()]);
        let targets = target_project_media(&p, None).unwrap();
        assert_eq!(
            targets
                .iter()
                .map(|one| one.id.as_str())
                .collect::<Vec<_>>(),
            vec!["m1"]
        );
        assert_eq!(
            target_project_media(&p, Some("cleaned")).unwrap()[0].id,
            "m1"
        );
        assert_eq!(
            target_project_media(&p, Some("nope")).unwrap_err(),
            "no media matching 'nope' in project"
        );
    }

    #[test]
    fn chunk_folders_are_named_by_what_the_source_is() {
        assert_eq!(source_folder("sha256:abc").len(), 16);
        assert_eq!(source_folder("abc"), "ba7816bf8f01cfea");
    }

    #[test]
    fn ended_cleans_keep_each_ticket_once_and_the_newest_eight() {
        let records: Vec<Value> = (0..10)
            .map(|n| json!({"ticket": format!("t{n}")}))
            .chain([json!({"ticket": "t9", "items": [1]})])
            .collect();
        let kept = ended_list(records);
        assert_eq!(kept.len(), 8);
        assert_eq!(kept[0]["ticket"], "t2");
        assert_eq!(kept[7], json!({"ticket": "t9"}));
    }

    #[test]
    fn tickets_look_like_uuids() {
        let one = uuid();
        assert_eq!(one.len(), 36);
        assert_eq!(one.get(14..15), Some("4"));
        let dashes: Vec<usize> = one.match_indices('-').map(|(at, _)| at).collect();
        assert_eq!(dashes, [8, 13, 18, 23]);
        assert_ne!(one, uuid());
    }
}
