//! `edit clean detect|remove|verify <project> […]` (cli_clean.ts): burned-in subtitles, logos and watermarks found
//! and taken out of a project's footage through the running server. A clean runs here unless `--on <machine>` or
//! `--anywhere` sends it to another machine; `--wait` follows it: its share done, chunks and time left, through an
//! Edit restarting under it (an update carries the clean on under the same ticket, #72). `--add-file <path>` (alias
//! `--boxes`, #65) loads timed regions from a file: one `--add` a line (`#` comments), or a JSON array of those or of
//! `{box, start, end, method, id, kind}` objects; an error names the file and its line.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::client::Client;
use crate::json::J;
use crate::short_id::encode;
use crate::table::table;
use crate::words::{js_number, js_round, to_fixed};
use crate::{err, obj, out, Fail, Res};

pub const USAGE: &str = "edit clean — detect and remove burned-in subtitles, logos, and watermarks

USAGE
  edit clean detect <project> [--media <id|name>] [--force] [--json]
      Check the parts in the edit. --force rescans the entire original, including unused footage.
  edit clean remove <project> [flags] [--on <machine> | --anywhere] [--wait]
  edit clean verify <project> [--media <id|name>] [-o <sheet.png>] [--json]
  edit clean watermark <project> --media <id|name> --range a-b [--astra] [--json]
      Preview a fixed watermark removal on up to 30 seconds, without changing the project.
  edit clean overlays <project> --media <id|name> --range a-b [--astra] [--json]
      Preview math-only logo and caption repair for up to 30 seconds. Preserve camera stamps.
      --guide '{\"kind\":\"logo\",\"bounds\":[0.02,0.7,0.16,0.94],\"start\":0,\"end\":2}'
          Repeat for missed logos or subtitles. Use logo or subtitle, fractional left, top,
          right and bottom bounds, and seconds within the excerpt.
      --remove-timestamp   Explicitly request top-right camera text removal.
      --astra sends only that excerpt to Codex for a persistent native video and audio review.

REMOVE FLAGS
  --media <id|name>            (project) Clean only this footage item
  --only <ids>                 Remove only these selectors (comma-separated: logo1,a3f9,subs, boxes)
  --keep <ids>                 Keep these selectors untouched
  --method <mode>              auto (local math), texture, smooth, math, keep (default: auto)
  --use <sel:method>           Per-detection override (repeatable: logo:math, subs:texture)
  --range <[sel@]a-b=method>   Time-range override (repeatable: 0:48-0:55=smooth, subs1@0:50-0:55=keep)
  --add <box[@a-b][=method]>   Manual region (repeatable: 0.1,0.8,0.9,0.95@0:48-0:55=smooth);
                               =subs for subtitles in it, filled letter by letter (0.1,0.8,0.9,0.95@1:02-1:05=subs);
                               =track for a moving-logo seed (0.1,0.1,0.2,0.18@1:02=track)
  --track <box[@a[-b]]>        Moving-logo seed, followed through the video into timed boxes
  --add-file <path>            Manual regions from a file (alias --boxes): one --add per line (# comments),
                               or a JSON array of them or of {box, start, end, method} objects
  --guide <json>               Check a missed logo or subtitle. Same shape as overlays, in source seconds.
                               Requires --media. Repeat for more marks. Never fills a whole search box.
  --remove-timestamp           Request removal of the top-right clock on the named media
  --keep-timestamp             Restore default camera clock protection on the named media
  --subs-expand <px>           Expand subtitle boxes for explicit smooth or texture fills
  --smooth-expand <px>         Fill mask expansion at 540p ref (default: 3)
  --smooth-feather <px>        Fill edge feather width at 540p ref (default: 16)
  --smooth-border-blur <px>    Fill border pre-blur radius at 540p ref (default: 3)
  --smooth-temporal <frames>   Fill temporal radius, 0 = off (default: 2)
  --texture-radius <px>        Texture-transfer detail radius at 540p ref (default: 8)
  --texture-strength <0..100>  Texture-transfer strength percentage (default: 90)
  --chunk-seconds <secs>       Chunk length for cached re-cleaning (default: 10)
  --threads <n>                Worker threads, 0 = auto (default: 0)
  --device <mode>              Codec preference: auto, gpu, or cpu. Repairs always run locally on CPU.
  --encoder <profile>          Chunk encoder: hw-nvenc, hw-videotoolbox, or sw-x264
  --reset                      (project) Replace previously saved overrides instead of merging
  --preview                    Clean only the simple --range a-b stretch into a copy, with a before/after sheet;
                               the original media is never replaced
  --on <machine>               (project) Clean on that machine of yours (the farm), imported here as it ends
  --anywhere                   (project) Clean on whichever free machine of yours finishes first
  --json                       Print JSON output";

/// How long a detect (or a preview, or a verify) waits for the server's answer: detection runs in the call (#69).
const DETECT: Duration = Duration::from_secs(2 * 3600);

/// How long `--wait` waits on an Edit that restarted under it (an update takes well under a minute).
pub const RESTART_WAIT: Duration = Duration::from_secs(10 * 60);

// Option parsers, 1-to-1 with clean.ts (and the `edit-clean` Rust CLI).

pub fn parse_method(raw: &str) -> Res<&'static str> {
    Ok(match raw.trim().to_lowercase().as_str() {
        "auto" => "auto",
        "math" => "math",
        "texture" | "tex" | "textured" => "texture",
        "smooth" | "soft-fill" | "blur" | "fill" => "smooth",
        "keep" | "off" | "none" | "skip" => "keep",
        _ => {
            return Err(Fail::new(format!(
                "unknown method '{raw}' (expected auto, math, texture, smooth, or keep)"
            )))
        }
    })
}

pub fn parse_device(raw: &str) -> Res<&'static str> {
    Ok(match raw.trim().to_lowercase().as_str() {
        "auto" => "auto",
        "gpu" => "gpu",
        "cpu" => "cpu",
        _ => {
            return Err(Fail::new(format!(
                "unknown device '{raw}' (expected auto, gpu, or cpu)"
            )))
        }
    })
}

pub fn parse_encoder(raw: &str) -> Res<&'static str> {
    Ok(match raw.trim().to_lowercase().as_str() {
        "hw-videotoolbox" | "vt" | "videotoolbox" => "hw-videotoolbox",
        "hw-nvenc" | "nvenc" => "hw-nvenc",
        "sw-x264" | "x264" | "cpu" | "sw" => "sw-x264",
        _ => {
            return Err(Fail::new(format!(
                "unknown encoder '{raw}' (expected hw-videotoolbox, hw-nvenc, or sw-x264)"
            )))
        }
    })
}

/// Seconds, `mm:ss`, `hh:mm:ss`, or `end` (infinite).
pub fn parse_time(raw: &str) -> Res<f64> {
    let text = raw.trim().to_lowercase();
    if text == "end" || text == "inf" {
        return Ok(f64::INFINITY);
    }
    let numbers: Vec<f64> = text.split(':').map(js_number).collect();
    if numbers.iter().any(|one| !one.is_finite() || *one < 0.0) {
        return Err(Fail::new(format!(
            "invalid timestamp '{raw}' (use seconds, mm:ss, hh:mm:ss, or end)"
        )));
    }
    match numbers.as_slice() {
        [seconds] => Ok(*seconds),
        [minutes, seconds] => Ok(minutes * 60.0 + seconds),
        [hours, minutes, seconds] => Ok(hours * 3600.0 + minutes * 60.0 + seconds),
        _ => Err(Fail::new(format!("invalid timestamp '{raw}'"))),
    }
}

/// `<selector>:<method>` (or `=`).
pub fn parse_override(raw: &str) -> Res<J> {
    let at = raw.find(':').or_else(|| raw.find('=')).ok_or_else(|| {
        Fail::new(format!(
            "invalid override '{raw}' (expected <selector>:<method>, e.g. subs:smooth)"
        ))
    })?;
    let selector = raw.get(..at).unwrap_or("").trim();
    let method = raw.get(at + 1..).unwrap_or("").trim();
    if selector.is_empty() {
        return Err(Fail::new(format!("missing selector in override '{raw}'")));
    }
    Ok(J::Arr(vec![
        J::from(selector),
        J::from(parse_method(method)?),
    ]))
}

/// `[selector@]<start>-<end>=<method>`.
pub fn parse_range(raw: &str) -> Res<J> {
    let equals = raw.rfind('=').ok_or_else(|| {
        Fail::new(format!(
            "invalid range '{raw}' (expected [selector@]<start>-<end>=<method>)"
        ))
    })?;
    let left = raw.get(..equals).unwrap_or("").trim();
    let method = parse_method(raw.get(equals + 1..).unwrap_or(""))?;
    let (selector, span) = match left.find('@') {
        Some(at) => {
            let selector = left.get(..at).unwrap_or("").trim();
            if selector.is_empty() {
                return Err(Fail::new(format!("empty selector before '@' in '{raw}'")));
            }
            (Some(selector), left.get(at + 1..).unwrap_or("").trim())
        }
        None => (None, left),
    };
    let dash = span.find('-').ok_or_else(|| {
        Fail::new(format!(
            "invalid range span '{span}' in '{raw}' (expected <start>-<end>)"
        ))
    })?;
    let start = parse_time(span.get(..dash).unwrap_or(""))?;
    let end = parse_time(span.get(dash + 1..).unwrap_or(""))?;
    if end <= start {
        return Err(Fail::new(format!(
            "range end must be after start in '{raw}'"
        )));
    }
    let mut range = obj! { "start" => start, "end" => end };
    if let Some(selector) = selector {
        range.set("selector", J::from(selector));
    }
    range.set("method", J::from(method));
    Ok(range)
}

/// `x0,y0,x1,y1[@start-end][=method|=subs|=track]`.
pub fn parse_region(raw: &str) -> Res<J> {
    let mut left = raw.trim().to_owned();
    let mut method: Option<&str> = None;
    let (mut subs, mut track) = (false, false);
    if let Some(equals) = left.rfind('=') {
        let suffix = left.get(equals + 1..).unwrap_or("").to_owned();
        match suffix.trim().to_lowercase().as_str() {
            "subs" => subs = true,
            "track" => track = true,
            _ => method = Some(parse_method(&suffix)?),
        }
        left = left.get(..equals).unwrap_or("").trim().to_owned();
    }
    let (mut start, mut end) = (None, None);
    if let Some(at) = left.find('@') {
        let span = left.get(at + 1..).unwrap_or("").trim().to_owned();
        left = left.get(..at).unwrap_or("").trim().to_owned();
        match span.find('-') {
            None if !track => {
                return Err(Fail::new(format!(
                    "invalid time span '{span}' in custom region '{raw}'"
                )))
            }
            None => start = Some(parse_time(&span)?),
            Some(dash) => {
                let from = parse_time(span.get(..dash).unwrap_or(""))?;
                let to = parse_time(span.get(dash + 1..).unwrap_or(""))?;
                if to <= from {
                    return Err(Fail::new(format!(
                        "custom region end must be after start in '{raw}'"
                    )));
                }
                start = Some(from);
                end = Some(to);
            }
        }
    }
    let numbers: Vec<f64> = left.split(',').map(js_number).collect();
    let [x0, y0, x1, y1] = numbers.as_slice() else {
        return Err(Fail::new(format!(
            "invalid box '{raw}' (expected x0,y0,x1,y1[@start-end][=method|=subs|=track])"
        )));
    };
    if numbers.iter().any(|one| !one.is_finite()) || x1 <= x0 || y1 <= y0 {
        return Err(Fail::new(format!(
            "invalid box '{raw}' (expected x0,y0,x1,y1[@start-end][=method|=subs|=track])"
        )));
    }
    let mut region =
        obj! { "bbox" => J::Arr(vec![J::Num(*x0), J::Num(*y0), J::Num(*x1), J::Num(*y1)]) };
    if let Some(start) = start {
        region.set("start", J::Num(start));
    }
    if let Some(end) = end {
        region.set("end", J::Num(end));
    }
    if let Some(method) = method {
        region.set("method", J::from(method));
    }
    if subs {
        region.set("subs", J::Bool(true));
    }
    if track {
        region.set("track", J::Bool(true));
    }
    Ok(region)
}

/// The simple `--range a-b` span a preview cleans (seconds).
pub fn parse_preview_span(raw: &str) -> Res<(f64, f64)> {
    let dash = raw.find('-').ok_or_else(|| {
        Fail::new(format!(
            "invalid preview range '{raw}' (expected <start>-<end>)"
        ))
    })?;
    let start = parse_time(raw.get(..dash).unwrap_or(""))?;
    let end = parse_time(raw.get(dash + 1..).unwrap_or(""))?;
    if end <= start {
        return Err(Fail::new(format!(
            "preview range end must be after start in '{raw}'"
        )));
    }
    Ok((start, end))
}

/// One region of a JSON `--add-file`: an `--add` string, or an object in clean_footage's `add` shape.
fn region_of(item: &J) -> Res<J> {
    if let Some(text) = item.str() {
        return parse_region(text);
    }
    if !matches!(item, J::Obj(_)) {
        return Err(Fail::new(format!(
            "expected an --add string or {{box, start, end, method}}, got {}",
            item.compact()
        )));
    }
    let box_ = if item.get("box").is_null() {
        item.get("bbox")
    } else {
        item.get("box")
    };
    if !matches!(box_, J::Arr(_)) {
        return Err(Fail::new("needs box: [x0, y0, x1, y1]"));
    }
    let time = |value: &J, name: &str| -> Res<Option<String>> {
        match value {
            J::Null => Ok(None),
            J::Num(number) => Ok(Some(J::number_text(*number))),
            J::Str(text) => Ok(Some(text.clone())),
            other => Err(Fail::new(format!(
                "{name} is seconds or mm:ss, got {}",
                other.compact()
            ))),
        }
    };
    let start = time(
        if item.get("start").is_null() {
            item.get("from")
        } else {
            item.get("start")
        },
        "start",
    )?;
    let end = time(
        if item.get("end").is_null() {
            item.get("to")
        } else {
            item.get("end")
        },
        "end",
    )?;
    let kind = item.get("kind");
    if start.is_none() != end.is_none() && kind.str() != Some("track") {
        return Err(Fail::new(
            "needs both start and end, or neither (a track may give start alone)",
        ));
    }
    let method = item.get("method");
    if !method.is_null() && method.str().is_none() {
        return Err(Fail::new(format!(
            "method is a name, got {}",
            method.compact()
        )));
    }
    if !kind.is_null() && kind.str() != Some("subs") && kind.str() != Some("track") {
        return Err(Fail::new(format!(
            "kind is \"subs\", \"track\" or left out, got {}",
            kind.compact()
        )));
    }
    if kind.str() == Some("subs") && !method.is_null() {
        return Err(Fail::new(
            "kind \"subs\" fills its letters as found subtitles are: no method with it",
        ));
    }
    if kind.str() == Some("track") && !method.is_null() {
        return Err(Fail::new(
            "kind \"track\" follows a moving logo: no method with it",
        ));
    }
    let timed = match (&start, &end) {
        (None, _) => String::new(),
        (Some(start), None) if kind.str() == Some("track") => format!("@{start}"),
        (Some(start), end) => format!("@{start}-{}", end.as_deref().unwrap_or("undefined")),
    };
    let suffix = match kind.str() {
        Some("subs") => "=subs".to_owned(),
        Some("track") => "=track".to_owned(),
        _ => method
            .str()
            .map(|method| format!("={method}"))
            .unwrap_or_default(),
    };
    let corners: Vec<String> = box_
        .arr()
        .iter()
        .map(|one| match one {
            J::Num(number) => J::number_text(*number),
            J::Str(text) => text.clone(),
            _ => "?".to_owned(),
        })
        .collect();
    let mut region = parse_region(&format!("{}{timed}{suffix}", corners.join(",")))?;
    if let Some(id) = item.get("id").str() {
        region.set("id", J::from(id));
    }
    Ok(region)
}

/// The line each top-level item of a JSON array starts on (1-based).
fn item_lines(text: &str) -> Vec<usize> {
    let mut lines = Vec::new();
    let (mut line, mut depth) = (1usize, 0i32);
    let (mut quoted, mut escaped, mut expecting) = (false, false, false);
    for one in text.chars() {
        if one == '\n' {
            line += 1;
        }
        if quoted {
            if escaped {
                escaped = false;
            } else if one == '\\' {
                escaped = true;
            } else if one == '"' {
                quoted = false;
            }
            continue;
        }
        if depth == 1 && expecting && !one.is_whitespace() && one != ']' {
            lines.push(line);
            expecting = false;
        }
        match one {
            '"' => quoted = true,
            '[' | '{' => {
                depth += 1;
                if depth == 1 {
                    expecting = true;
                }
            }
            ']' | '}' => depth -= 1,
            ',' if depth == 1 => expecting = true,
            _ => {}
        }
    }
    lines
}

/// `--add-file`'s regions; errors name the file and line.
pub fn regions_from_file(file: &str) -> Res<Vec<J>> {
    let text = std::fs::read_to_string(file)
        .map_err(|error| Fail::new(format!("--add-file {file}: {error}")))?;
    let mut regions = Vec::new();
    if text.trim_start().starts_with('[') {
        let items = J::parse(&text)
            .map_err(|error| Fail::new(format!("{file}: not a JSON array ({error})")))?;
        let J::Arr(items) = items else {
            return Err(Fail::new(format!("{file}: not a JSON array")));
        };
        let lines = item_lines(&text);
        for (index, item) in items.iter().enumerate() {
            regions.push(region_of(item).map_err(|error| {
                Fail::new(format!(
                    "{file}:{}: {}",
                    lines.get(index).copied().unwrap_or(1),
                    error.message
                ))
            })?);
        }
    } else {
        for (index, line) in text.lines().enumerate() {
            let spec = line.split('#').next().unwrap_or("").trim();
            if spec.is_empty() {
                continue;
            }
            regions.push(
                parse_region(spec).map_err(|error| {
                    Fail::new(format!("{file}:{}: {}", index + 1, error.message))
                })?,
            );
        }
    }
    if regions.is_empty() {
        return Err(Fail::new(format!("{file}: no regions in it")));
    }
    Ok(regions)
}

fn split_comma(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|one| !one.is_empty())
        .map(str::to_owned)
        .collect()
}

fn time_text(seconds: f64) -> String {
    let minutes = (seconds / 60.0).floor();
    let rem = seconds - minutes * 60.0;
    format!(
        "{}:{}{}",
        J::number_text(minutes),
        if rem < 10.0 { "0" } else { "" },
        to_fixed(rem, 1)
    )
}

fn detections_text(detections: &[J]) -> String {
    if detections.is_empty() {
        return "No overlays or burned-in subtitles detected.".to_owned();
    }
    let rows: Vec<J> = detections
        .iter()
        .map(|one| {
            let corners: Vec<String> = one.get("bbox").arr().iter().map(J::cell).collect();
            let spans = one.get("spans").arr();
            let spans = match (spans.first(), spans.last()) {
                (Some(first), Some(last)) => format!("{} ({}–{})", spans.len(), time_text(first.get("start").num().unwrap_or(0.0)), time_text(last.get("end").num().unwrap_or(0.0))),
                _ => "static".to_owned(),
            };
            obj! { "id" => one.get("id").clone(), "hash" => one.get("hash").clone(), "kind" => one.get("kind").clone(), "box" => corners.join(","), "spans" => spans, "text" => one.get("text").text().chars().take(48).collect::<String>() }
        })
        .collect();
    table(&rows, &["id", "hash", "kind", "box", "spans", "text"])
}

/// What started, in a line: its job and options, and where a farm clean went (or why it waits).
pub fn started_line(started: &J) -> String {
    let task = started.get("task");
    let farm = if task.is_null() {
        String::new()
    } else {
        let place = match task.get("machine").str() {
            Some(machine) => format!("on {machine}"),
            None => task
                .get("why")
                .str()
                .unwrap_or(task.get("state").text())
                .to_owned(),
        };
        format!(" · on the farm as {}: {place}", task.get("shortId").text())
    };
    let queued = if started.get("queued").is_true() {
        "queued behind the clean running".to_owned()
    } else {
        started.get("options").compact()
    };
    format!("{}{farm} · {queued}", started.get("key").text())
}

/// A clean's progress in a line: its share done, chunks and time left, and a farm clean's machine or why it waits.
pub fn status_line(job: &J) -> String {
    let chunks = job.get("chunks");
    let chunks = if chunks.is_null() {
        String::new()
    } else {
        format!(
            " · {} of {} chunks",
            chunks.get("done").cell(),
            chunks.get("total").cell()
        )
    };
    let left = job
        .get("eta_s")
        .num()
        .map(|eta| format!(" · about {} min left", js_round(eta / 60.0).max(1.0)))
        .unwrap_or_default();
    let args = job.get("args");
    let place = if args.get("task").is_null() {
        String::new()
    } else if let Some(machine) = args
        .get("machine")
        .str()
        .filter(|machine| !machine.is_empty())
    {
        format!(" · on {machine}")
    } else if let Some(why) = args.get("why").str().filter(|why| !why.is_empty()) {
        format!(" · {why}")
    } else {
        " · waiting for a machine".to_owned()
    };
    format!(
        "{}%{chunks}{left}{place}",
        args.get("percent")
            .num()
            .map_or_else(|| "0".to_owned(), J::number_text)
    )
}

/// One line per overlay: how its frames were filled ("logo1: math=1200") (#68).
pub fn region_lines(stats: &J) -> Vec<String> {
    stats
        .get("regions")
        .entries()
        .iter()
        .map(|(id, counts)| {
            let parts: Vec<String> = ["texture", "smooth", "math"]
                .iter()
                .filter(|kind| counts.get(kind).num().unwrap_or(0.0) > 0.0)
                .map(|kind| format!("{kind}={}", counts.get(kind).cell()))
                .collect();
            format!(
                "{id}: {}",
                if parts.is_empty() {
                    "nothing filled".to_owned()
                } else {
                    parts.join(" ")
                }
            )
        })
        .collect()
}

fn verification_lines(verified: &J) -> Vec<String> {
    let mut lines = vec![format!(
        "Before/after sheet: {}",
        verified.get("sheet").text()
    )];
    let windows = verified.get("windows").arr();
    if windows.is_empty() {
        lines.push("No text or logos found in the cleaned copy.".to_owned());
        return lines;
    }
    lines.push("Still showing in the cleaned copy:".to_owned());
    for one in windows {
        let text = one.get("text").text();
        lines.push(format!(
            "  {} ({}) {}–{}{}",
            one.get("id").text(),
            one.get("kind").text(),
            time_text(one.get("from").num().unwrap_or(0.0)),
            time_text(one.get("to").num().unwrap_or(0.0)),
            if text.is_empty() {
                String::new()
            } else {
                format!(": {text}")
            }
        ));
    }
    lines
}

/// The ask, read from `edit clean <sub> …`.
#[derive(Default)]
struct Asked {
    target: Option<String>,
    media: Option<String>,
    output: Option<String>,
    force: bool,
    reset: bool,
    wait: bool,
    on: Option<String>,
    anywhere: bool,
    json: bool,
    preview: bool,
    astra: bool,
    guides: Vec<J>,
    remove_timestamp: bool,
    keep_timestamp: bool,
    chunk_seconds: Option<f64>,
    subs_expand: Option<f64>,
    threads: Option<f64>,
    device: Option<&'static str>,
    encoder: Option<&'static str>,
    method: Option<&'static str>,
    only: Vec<String>,
    keep: Vec<String>,
    overrides: Vec<J>,
    range_specs: Vec<String>,
    regions: Vec<J>,
    smooth: Vec<(&'static str, f64)>,
}

/// Reads the flags; None when `--help` was asked.
fn read(args: &[String]) -> Res<Option<Asked>> {
    let mut asked = Asked::default();
    let mut at = 1;
    let need = |at: usize, flag: &str| {
        args.get(at + 1)
            .cloned()
            .ok_or_else(|| Fail::new(format!("{flag} requires a value")))
    };
    while let Some(arg) = args.get(at) {
        let flag = arg.as_str();
        let mut value = || -> Res<String> {
            let got = need(at, flag)?;
            at += 1;
            Ok(got)
        };
        let smooth = match flag {
            "--smooth-expand" => Some("expand"),
            "--smooth-feather" => Some("feather"),
            "--smooth-border-blur" => Some("border_blur"),
            "--smooth-temporal" => Some("temporal_radius"),
            "--texture-radius" => Some("texture_radius"),
            "--texture-strength" => Some("texture_strength"),
            _ => None,
        };
        let overlays = args.first().is_some_and(|s| s == "overlays");
        let remove = args.first().is_some_and(|s| s == "remove");
        let watermark = overlays || args.first().is_some_and(|s| s == "watermark");
        if watermark
            && flag.starts_with('-')
            && !(overlays && matches!(flag, "--guide" | "--remove-timestamp"))
            && !matches!(
                flag,
                "-h" | "--help" | "--media" | "--range" | "--json" | "--astra"
            )
        {
            return Err(Fail::new(format!("unsupported watermark option {flag}")));
        }
        match flag {
            "-h" | "--help" => return Ok(None),
            "--astra" if watermark => asked.astra = true,
            "--remove-timestamp" if overlays || remove => asked.remove_timestamp = true,
            "--keep-timestamp" if remove => asked.keep_timestamp = true,
            "--guide" if overlays || remove => {
                let guide = J::parse(&value()?)
                    .map_err(|e| Fail::new(format!("Invalid guide JSON. {e}")))?;
                asked.guides.push(guide);
            }
            "--wait" => asked.wait = true,
            "--on" => asked.on = Some(value()?),
            "--anywhere" => asked.anywhere = true,
            "--json" => asked.json = true,
            "--preview" => asked.preview = true,
            "--force" => asked.force = true,
            "--reset" => asked.reset = true,
            "--media" => asked.media = Some(value()?),
            "-o" | "--output" => asked.output = Some(value()?),
            "--only" => asked.only.extend(split_comma(&value()?)),
            "--keep" => asked.keep.extend(split_comma(&value()?)),
            "--method" => asked.method = Some(parse_method(&value()?)?),
            "--use" => {
                for part in split_comma(&value()?) {
                    asked.overrides.push(parse_override(&part)?);
                }
            }
            "--range" => asked.range_specs.extend(split_comma(&value()?)),
            "--add" => asked.regions.push(parse_region(&value()?)?),
            "--track" => {
                let spec = value()?;
                asked.regions.push(parse_region(&if spec.contains('=') {
                    spec
                } else {
                    format!("{spec}=track")
                })?);
            }
            "--add-file" | "--boxes" => asked.regions.extend(regions_from_file(&value()?)?),
            "--subs-expand" => {
                let raw = value()?;
                let number = js_number(&raw);
                if !number.is_finite() || number < 0.0 {
                    return Err(Fail::new(format!(
                        "invalid --subs-expand '{raw}' (expected non-negative pixels)"
                    )));
                }
                asked.subs_expand = Some(js_round(number));
            }
            "--chunk-seconds" => asked.chunk_seconds = Some(js_number(&value()?)),
            "--threads" => asked.threads = Some(js_number(&value()?)),
            "--device" => asked.device = Some(parse_device(&value()?)?),
            "--encoder" => asked.encoder = Some(parse_encoder(&value()?)?),
            _ if smooth.is_some() => {
                let number = js_number(&value()?);
                if let Some(key) = smooth {
                    asked.smooth.retain(|(one, _)| *one != key);
                    asked.smooth.push((key, number));
                }
            }
            _ if flag.starts_with('-') => {
                return Err(Fail::new(format!(
                    "unknown flag '{flag}' (see 'edit clean --help')"
                )))
            }
            _ if asked.target.is_none() => asked.target = Some(arg.clone()),
            _ => return Err(Fail::new(format!("unexpected argument '{flag}'"))),
        }
        at += 1;
    }
    Ok(Some(asked))
}

/// The target was resolved by dispatch. This parser has its own grammar
/// because --add, --range and --use are repeatable.
fn clean_args(args: &[String]) -> Vec<String> {
    let mut rest = Vec::new();
    let mut input = args.iter();
    while let Some(arg) = input.next() {
        match arg.as_str() {
            "--port" | "--home" => {
                input.next();
            }
            "--dev" => {}
            flag if flag.starts_with("--port=") || flag.starts_with("--home=") => {}
            _ => rest.push(arg.clone()),
        }
    }
    rest
}

/// This operation never starts a full clean, even when the media has no saved detections.
async fn watermark(client: &Client, args: &[String]) -> Res<()> {
    let Some(asked) = read(args)? else {
        out(USAGE);
        return Ok(());
    };
    let (Some(target), Some(media), [span]) =
        (&asked.target, &asked.media, asked.range_specs.as_slice())
    else {
        return Err(Fail::new(
            "usage: edit clean watermark|overlays <project> --media <id> --range <start>-<end>",
        ));
    };
    let (start, end) = parse_preview_span(span)?;
    if !end.is_finite() || end - start > 30. + 1e-8 {
        return Err(Fail::new("Watermark previews must be at most 30 seconds."));
    }
    let project = client.resolve_project(target).await?;
    let route = format!("/api/projects/{}/clean/watermark", encode(&project.id));
    let mut body = obj! { "media" => J::from(media.as_str()), "span" => J::Arr(vec![J::Num(start),J::Num(end)]), "astra" => J::Bool(asked.astra) };
    if args.first().is_some_and(|s| s == "overlays") {
        body.set("overlays",obj!{"guides"=>J::Arr(asked.guides),"removeTimestamp"=>J::Bool(asked.remove_timestamp)});
    }
    let result = client.api_wait("POST", &route, Some(&body), DETECT).await?;
    if asked.json {
        out(&result.pretty());
    } else {
        out(&format!(
            "{} ms to detect · {} ms to render · {} ms total\nBefore  {}\nAfter   {}",
            result.get("detectMs").cell(),
            result.get("renderMs").cell(),
            result.get("totalMs").cell(),
            result.get("before").text(),
            result.get("file").text()
        ));
        if !result.get("reviewWarning").text().is_empty() {
            out(result.get("reviewWarning").text());
        }
        if asked.astra {
            out(result.get("astra").get("review").text());
        }
    }
    Ok(())
}

/// `edit clean detect|remove|verify …`.
pub async fn run(client: &Client, args: &[String]) -> Res<()> {
    let args = clean_args(args);
    let sub = args.first().map(String::as_str);
    let Some(sub) = sub.filter(|sub| !matches!(*sub, "-h" | "--help" | "help")) else {
        out(USAGE);
        return Ok(());
    };
    if matches!(sub, "watermark" | "overlays") {
        return watermark(client, &args).await;
    }
    if !matches!(sub, "detect" | "remove" | "verify") {
        return Err(Fail::new(format!("unknown clean subcommand '{sub}' (use 'edit clean detect', 'edit clean remove' or 'edit clean verify')")));
    }
    let Some(asked) = read(&args)? else {
        out(USAGE);
        return Ok(());
    };
    let Some(target) = asked.target.clone() else {
        return Err(Fail::new(format!("usage: edit clean {sub} <project>")));
    };
    let mut preview_spans: Vec<(f64, f64)> = Vec::new();
    let mut ranges: Vec<J> = Vec::new();
    for raw in &asked.range_specs {
        if asked.preview && !raw.contains('=') {
            preview_spans.push(parse_preview_span(raw)?);
        } else {
            ranges.push(parse_range(raw)?);
        }
    }
    if asked.preview && sub != "remove" {
        return Err(Fail::new("--preview is for edit clean remove"));
    }
    if asked.preview && preview_spans.len() != 1 {
        return Err(Fail::new(
            "--preview needs one simple --range <start>-<end>",
        ));
    }
    if asked.preview && asked.wait {
        return Err(Fail::new(
            "--preview answers when its short clean ends; no --wait with it",
        ));
    }
    let local = Path::new(&target).is_file();
    if asked.wait && (local || sub != "remove") {
        return Err(Fail::new("--wait is for removing overlays from a project"));
    }
    if (asked.on.is_some() || asked.anywhere) && (local || sub != "remove") {
        return Err(Fail::new(
            "--on and --anywhere are for removing overlays from a project",
        ));
    }
    if asked.on.is_some() && asked.anywhere {
        return Err(Fail::new(
            "--on names one machine and --anywhere any free one: give one of them",
        ));
    }
    if local {
        return Err(Fail::new(format!(
            "Import {target} into a project, then run edit clean {sub} <project> --media <id>."
        )));
    }
    let project = client.resolve_project(&target).await?;
    let route = format!("/api/projects/{}/clean", encode(&project.id));
    let mut body = obj! {};
    if let Some(media) = &asked.media {
        body.set("media", J::from(media.as_str()));
    }
    if sub == "verify" {
        let answer = client
            .api_wait("POST", &format!("{route}/verify"), Some(&body), DETECT)
            .await?;
        let items = answer.get("items");
        if asked.json {
            out(&items.pretty());
        } else {
            for item in items.arr() {
                out(&format!(
                    "\n{} ({} -> {})",
                    item.get("name").text(),
                    item.get("mediaId").text(),
                    item.get("cleanedMediaId").text()
                ));
                out(&verification_lines(item).join("\n"));
            }
        }
        return Ok(());
    }
    if sub == "detect" {
        body.set("force", J::Bool(asked.force));
        let answer = client
            .api_wait("POST", &format!("{route}/detect"), Some(&body), DETECT)
            .await?;
        let items = answer.get("items");
        if asked.json {
            out(&items.pretty());
        } else {
            for item in items.arr() {
                out(&format!(
                    "\n{} ({}) · {}×{} · {} s",
                    item.get("name").text(),
                    item.get("mediaId").text(),
                    item.get("width").cell(),
                    item.get("height").cell(),
                    to_fixed(item.get("duration").num().unwrap_or(0.0), 1)
                ));
                if !item.get("playedRanges").arr().is_empty() {
                    out("Showing the parts of this recording used in the edit.");
                }
                out(&detections_text(item.get("detections").arr()));
            }
        }
        return Ok(());
    }
    // `remove`
    let strings = |list: &[String]| J::Arr(list.iter().map(J::from).collect());
    if !asked.only.is_empty() {
        body.set("only", strings(&asked.only));
    }
    if !asked.keep.is_empty() {
        body.set("keep", strings(&asked.keep));
    }
    if let Some(method) = asked.method {
        body.set("method", J::from(method));
    }
    if !asked.overrides.is_empty() {
        body.set("overrides", J::Arr(asked.overrides.clone()));
    }
    if !ranges.is_empty() {
        body.set("ranges", J::Arr(ranges));
    }
    if !asked.regions.is_empty() {
        body.set("add", J::Arr(asked.regions.clone()));
    }
    if !asked.smooth.is_empty() {
        body.set(
            "smooth",
            J::Obj(
                asked
                    .smooth
                    .iter()
                    .map(|(key, value)| ((*key).to_owned(), J::Num(*value)))
                    .collect(),
            ),
        );
    }
    let numbers = [
        ("subsExpand", asked.subs_expand),
        ("threads", asked.threads),
    ];
    for (key, value) in numbers {
        if let Some(value) = value {
            body.set(key, J::Num(value));
        }
    }
    if asked.remove_timestamp || asked.keep_timestamp || !asked.guides.is_empty() {
        if asked.media.is_none() {
            return Err(Fail::new(
                "Give --media for timed guides or a camera clock change",
            ));
        }
        if asked.remove_timestamp && asked.keep_timestamp {
            return Err(Fail::new("Choose one camera clock option"));
        }
        if asked.remove_timestamp || asked.keep_timestamp {
            body.set("removeTimestamp", J::Bool(asked.remove_timestamp));
        }
        if !asked.guides.is_empty() {
            body.set("guides", J::Arr(asked.guides.clone()));
        }
    }
    if let Some(device) = asked.device {
        body.set("device", J::from(device));
    }
    if let Some(encoder) = asked.encoder {
        body.set("encoder", J::from(encoder));
    }
    if let Some(seconds) = asked.chunk_seconds {
        body.set("chunkSeconds", J::Num(seconds));
    }
    body.set("reset", J::Bool(asked.reset));
    if let Some((start, end)) = preview_spans.first().copied().filter(|_| asked.preview) {
        if asked.on.is_some() || asked.anywhere {
            return Err(Fail::new(
                "--preview cleans its short stretch here; no --on or --anywhere with it",
            ));
        }
        let made = client
            .api_wait(
                "POST",
                &format!("{route}/preview"),
                Some(
                    &body
                        .clone()
                        .spread(&obj! { "span" => J::Arr(vec![J::Num(start), J::Num(end)]) }),
                ),
                DETECT,
            )
            .await?;
        out(&if asked.json {
            made.compact()
        } else {
            format!(
                "✓ preview saved {}\nBefore/after sheet: {}\nThe project's media is unchanged.",
                made.get("file").text(),
                made.get("sheet").text()
            )
        });
        return Ok(());
    }
    let mut start = body.clone();
    if let Some(on) = &asked.on {
        start.set("on", J::from(on.as_str()));
    }
    if asked.anywhere {
        start.set("anywhere", J::Bool(true));
    }
    let started = client
        .api("POST", &format!("{route}/start"), Some(&start))
        .await?;
    let ticket = started
        .get("ticket")
        .str()
        .filter(|ticket| !ticket.is_empty())
        .map(str::to_owned);
    let Some(ticket) = ticket.filter(|_| asked.wait) else {
        out(&if asked.json {
            started.compact()
        } else if started
            .get("ticket")
            .str()
            .is_some_and(|ticket| !ticket.is_empty())
        {
            started_line(&started)
        } else {
            "Nothing to clean.".to_owned()
        });
        return Ok(());
    };
    err(&started_line(&started));
    let key = started.get("key").text().to_owned();
    let items = follow_clean(client, &format!("{route}/status"), &key, &ticket).await?;
    if asked.json {
        out(&J::Arr(items).pretty());
        return Ok(());
    }
    if items.is_empty() {
        out("Nothing to clean.");
        return Ok(());
    }
    for item in &items {
        out(&removed_line(item));
        for line in region_lines(item.get("stats")) {
            out(&format!("  {line}"));
        }
        // What the clean skipped or touched besides (a detection cropped out by a zoom, stills grabbed again, effects gone stale).
        for note in item.get("notes").arr() {
            out(&format!("  {}", note.text()));
        }
    }
    Ok(())
}

/// A cleaned footage's line.
pub fn removed_line(item: &J) -> String {
    let stats = item.get("stats");
    let clips = item.get("clipsUpdated").num().unwrap_or(0.0);
    let unused = item
        .get("chunksUnused")
        .num()
        .filter(|unused| *unused > 0.0)
        .map(|unused| {
            format!(
                ", {} not played so left as they are",
                J::number_text(unused)
            )
        })
        .unwrap_or_default();
    format!(
        "✓ {} -> {} ({} clip{} updated | {} chunks: {} cleaned, {} cached, {} untouched{unused} | texture={} smooth={} math={} kept={})",
        item.get("name").text(),
        item.get("cleanedMediaId").text(),
        J::number_text(clips),
        if clips == 1.0 { "" } else { "s" },
        item.get("chunksTotal").cell(),
        item.get("chunksCleaned").cell(),
        item.get("chunksReused").cell(),
        item.get("chunksCopied").cell(),
        stats.get("texture").cell(),
        stats.get("smooth").cell(),
        stats.get("math").cell(),
        stats.get("kept").cell(),
    )
}

/// `--wait`: the project's clean job followed by its ticket to its end, its items. Edit restarting under it carries
/// the clean on under the same ticket, so a failed connection or a 5xx is waited out until Edit answers again or
/// `RESTART_WAIT` passes; a 4xx from a running Edit (the job gone, the project gone) ends it.
async fn follow_clean(client: &Client, status: &str, key: &str, ticket: &str) -> Res<Vec<J>> {
    let mut away: Option<Instant> = None;
    loop {
        let job = match client.api("GET", status, None).await {
            Ok(job) => {
                away = None;
                job
            }
            Err(error) if error.status.is_some_and(|status| status < 500) => return Err(error),
            Err(_) => {
                let since = *away.get_or_insert_with(Instant::now);
                if since.elapsed() > RESTART_WAIT {
                    return Err(Fail::new(format!("Edit hasn't answered for {} minutes: edit jobs shows the clean once it's back", RESTART_WAIT.as_secs() / 60)));
                }
                err(&format!(
                    "{key} · Edit is restarting; the clean carries on once it's back"
                ));
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        let args = job.get("args");
        if args.get("ticket").str() != Some(ticket) {
            // How it went, when it ended before the run now in the row (`previous`: an Edit from before Dec 10).
            let previous = args
                .get("ended")
                .arr()
                .iter()
                .find(|one| one.get("ticket").str() == Some(ticket))
                .unwrap_or(args.get("previous"));
            if previous.get("ticket").str() == Some(ticket) {
                if previous.get("state").str() == Some("failed") {
                    return Err(Fail::new(
                        previous.get("error").str().unwrap_or("the clean failed"),
                    ));
                }
                return Ok(previous.get("items").arr().to_vec());
            }
            if !args
                .get("queue")
                .arr()
                .iter()
                .any(|one| one.get("ticket").str() == Some(ticket))
            {
                return Err(Fail::new("clean job was replaced"));
            }
            err(&format!("{key} · {}", status_line(&job)));
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        }
        let state = job.get("state").text();
        if state == "done" {
            return Ok(args.get("items").arr().to_vec());
        }
        // A farm clean whose task can't be followed now waits, and is followed again by itself.
        if state != "running" && state != "waiting" {
            return Err(Fail::new(
                job.get("error")
                    .str()
                    .map_or_else(|| format!("clean job {state}"), str::to_owned),
            ));
        }
        err(&format!("{key} · {}", status_line(&job)));
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn astra_is_opt_in_and_only_for_the_bounded_preview() {
        let request =
            read(&["watermark", "p", "--media", "m6", "--range", "10-40"].map(String::from))
                .unwrap()
                .unwrap();
        assert!(!request.astra);
        assert!(
            read(&["watermark", "p", "--astra"].map(String::from))
                .unwrap()
                .unwrap()
                .astra
        );
        assert!(read(&["remove", "p", "--astra"].map(String::from)).is_err());
        assert!(read(&["watermark", "p", "--anywhere"].map(String::from)).is_err());
    }

    #[test]
    fn preview_and_project_removal_accept_timed_hints_and_explicit_clock_changes() {
        let guide = r#"{"kind":"subtitle","bounds":[0.2,0.7,0.9,0.9],"start":1,"end":2}"#;
        let request = |args: &[&str]| read(&args.iter().map(|x| x.to_string()).collect::<Vec<_>>());
        let automatic = request(&["overlays", "p", "--range", "6-16", "--media", "m"])
            .unwrap()
            .unwrap();
        assert!(!automatic.astra && !automatic.remove_timestamp && automatic.guides.is_empty());
        let manual = request(&[
            "overlays",
            "p",
            "--guide",
            guide,
            "--guide",
            guide,
            "--remove-timestamp",
        ])
        .unwrap()
        .unwrap();
        assert!(manual.remove_timestamp);
        assert_eq!(manual.guides.len(), 2);
        assert!(request(&["overlays", "p", "--guide", "bad"]).is_err());
        let project = request(&[
            "remove",
            "p",
            "--media",
            "m",
            "--guide",
            guide,
            "--remove-timestamp",
        ])
        .unwrap()
        .unwrap();
        assert!(project.remove_timestamp && project.guides.len() == 1);
        assert!(request(&["remove", "p", "--model", "old"]).is_err());
        assert!(request(&["remove", "p", "--method", "inpaint"]).is_err());
        for mode in ["watermark", "detect"] {
            assert!(request(&[mode, "p", "--remove-timestamp"]).is_err());
            assert!(request(&[mode, "p", "--guide", guide]).is_err());
        }
    }

    #[test]
    fn a_target_before_or_after_clean_leaves_the_project_and_options_alone() {
        let args = [
            "--dev",
            "--port",
            "7710",
            "remove",
            "p",
            "--home=/tmp/edit-test",
            "--wait",
            "--device",
            "cpu",
            "--json",
        ]
        .map(String::from);
        let rest = clean_args(&args);
        assert_eq!(rest, ["remove", "p", "--wait", "--device", "cpu", "--json"]);
        let request = read(&rest).unwrap().unwrap();
        assert!(request.wait);
        assert_eq!(request.target.as_deref(), Some("p"));
    }
    #[test]
    fn reads_regions_ranges_and_times() {
        assert_eq!(parse_time("1:02").unwrap(), 62.0);
        assert_eq!(parse_time("end").unwrap(), f64::INFINITY);
        assert!(parse_time("x").is_err());
        assert_eq!(
            parse_range("subs1@0:50-0:55=keep").unwrap().compact(),
            r#"{"start":50,"end":55,"selector":"subs1","method":"keep"}"#
        );
        assert_eq!(
            parse_region("0.1,0.8,0.9,0.95@1:02-1:05=subs")
                .unwrap()
                .compact(),
            r#"{"bbox":[0.1,0.8,0.9,0.95],"start":62,"end":65,"subs":true}"#
        );
        assert_eq!(
            parse_region("0.1,0.1,0.2,0.18@1:02=track")
                .unwrap()
                .compact(),
            r#"{"bbox":[0.1,0.1,0.2,0.18],"start":62,"track":true}"#
        );
        assert!(parse_region("0.9,0.1,0.2,0.18").is_err());
        assert_eq!(
            parse_override("logo:math").unwrap().compact(),
            r#"["logo","math"]"#
        );
        assert_eq!(parse_encoder("nvenc").unwrap(), "hw-nvenc");
        assert_eq!(item_lines("[\n  \"a\",\n  {\"box\": [1]}\n]"), vec![2, 3]);
        let object = obj! { "box" => J::Arr(vec![J::Num(0.1), J::Num(0.1), J::Num(0.2), J::Num(0.2)]), "start" => 1, "end" => 2, "kind" => "subs", "id" => "s1" };
        assert_eq!(
            region_of(&object).unwrap().compact(),
            r#"{"bbox":[0.1,0.1,0.2,0.2],"start":1,"end":2,"subs":true,"id":"s1"}"#
        );
        let job = obj! { "chunks" => obj! { "done" => 3, "total" => 10 }, "eta_s" => 30, "args" => obj! { "percent" => 30, "task" => "t1", "machine" => "kenobi" } };
        assert_eq!(
            status_line(&job),
            "30% · 3 of 10 chunks · about 1 min left · on kenobi"
        );
    }
}
