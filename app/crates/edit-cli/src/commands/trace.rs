//! `edit logs`, `edit timeline` and `edit timings` (cli_trace.ts; Sphe, Dec 2: pull logs "and choose categories of
//! things to pull so we know EXACTLY how long things take, EXACTLY what steps are taking"). They only read:
//!
//!   edit logs [-f] [-n N] [--area a,b] [--since 2h] [--grep re] [--level warn|error] [--job <id>] [--mac <name>] [--json]
//!   edit timeline <export|turn|task id, job key or project> [--since 7d] [--mac <name>] [--json]
//!   edit timings [--category export,turn] [--since 1d] [--name pattern] [--mac <name>] [--json]
//!
//! The log is read here, from this machine's files, Edit running or not (its last lines, `-f` as it's written, or
//! filtered by time, level, area and pattern, as log_read does). A job's lines (`--job`) and the timings need the
//! spans' reading (edit-server's trace_read, which links the engine), so they're asked of the Edit running here
//! through its `/api/host/logs` and `/api/trace/*`. With none running the installed program reads the same files
//! without starting a server. Another Mac's (`--mac`) needs Edit signed in.
//! Any failure exits 1.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use regex::{Regex, RegexBuilder};

use crate::client::Client;
use crate::flags::Flags;
use crate::json::J;
use crate::table::{clip, width, ANY};
use crate::wait::form;
use crate::words::now_ms;
use crate::{err, obj, out, Fail, Res};

fn usage(command: &str) -> &'static str {
    match command {
        "timeline" => "usage: edit timeline <export|turn|task id, job key or project> [--since 7d] [--mac <name>] [--json]",
        "timings" => "usage: edit timings [--category export,turn] [--since 1d] [--name pattern] [--mac <name>] [--json]",
        _ => "usage: edit logs [-f|--follow] [-n N|--lines N] [--area a,b] [--since 2h] [--grep re] [--level warn|error] [--job <id>] [--mac <name>] [--json]",
    }
}

/// How many log files edit.log is kept as (edit.log.1 … .5 set aside).
const ROTATE_KEPT: u32 = 5;

/// `30m`, `2h`, `1d`, `1w`, `45s` (or seconds) in ms; None when it isn't one.
pub fn duration(text: &str) -> Option<f64> {
    let text = text.trim();
    let end = text
        .find(|one: char| !(one.is_ascii_digit() || one == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(end);
    if !crate::words::is_decimal(number) {
        return None;
    }
    let scale = match unit {
        "" | "s" => 1000.0,
        "m" => 60_000.0,
        "h" => 3_600_000.0,
        "d" => 86_400_000.0,
        "w" => 604_800_000.0,
        _ => return None,
    };
    Some((number.parse::<f64>().ok()? * scale).floor())
}

fn columns() -> usize {
    match width() {
        ANY => 120,
        room => room,
    }
}

/// The Edit running here answers (within a second or two), so it can be asked.
async fn running(client: &Client) -> bool {
    client.listening(Duration::from_millis(500)).await
        && client.health(Duration::from_millis(1500)).await.is_some()
}

const NOT_SIGNED_IN: &str = "reading another computer's log needs Edit signed in (edit login)";

async fn read_trace(client: &Client, route: &str, pairs: &[(&str, Option<String>)]) -> Res<J> {
    if running(client).await {
        return client.get(&format!("{route}?{}", query(pairs))).await;
    }
    let options: std::collections::HashMap<_, _> = pairs
        .iter()
        .filter_map(|(name, value)| Some((*name, value.as_deref()?)))
        .collect();
    if options.contains_key("mac") {
        return Err(Fail::new(NOT_SIGNED_IN));
    }
    let program =
        crate::host::server_binary().ok_or_else(|| Fail::new(crate::host::no_server()))?;
    let ran = std::process::Command::new(&program)
        .args([
            "read-trace",
            &client.home,
            route,
            &serde_json::json!(options).to_string(),
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| Fail::new(format!("{}: {e}", program.display())))?;
    if !ran.status.success() {
        let words = String::from_utf8_lossy(&ran.stderr);
        return Err(Fail::new(words.trim().trim_start_matches("edit: ")));
    }
    J::parse(String::from_utf8_lossy(&ran.stdout).trim()).map_err(Fail::new)
}

/// `edit logs|timeline|timings …`.
pub async fn run(client: &Client, command: &str, args: &[String]) -> Res<()> {
    let args: Vec<String> = args
        .iter()
        .map(|one| {
            if one == "-f" {
                "--follow".to_owned()
            } else {
                one.clone()
            }
        })
        .collect();
    let given = Flags::parse(&args);
    let usage = usage(command);
    if given.want_help() {
        out(usage);
        return Ok(());
    }
    let done = match command {
        "timeline" => match given.check(&["since", "mac"], usage) {
            Ok(()) => timeline(client, &given).await,
            Err(words) => Err(Fail::new(words)),
        },
        "timings" => match given.check(&["category", "since", "name", "mac"], usage) {
            Ok(()) => timings(client, &given).await,
            Err(words) => Err(Fail::new(words)),
        },
        _ => match given.check(
            &[
                "follow", "n", "lines", "area", "since", "grep", "level", "job", "mac",
            ],
            usage,
        ) {
            Ok(()) => logs(client, &given).await,
            Err(words) => Err(Fail::new(words)),
        },
    };
    done.map_err(|fail| {
        if fail.message.is_empty() {
            fail
        } else {
            fail.with_code(1)
        }
    })
}

fn query(pairs: &[(&str, Option<String>)]) -> String {
    form(
        &pairs
            .iter()
            .filter_map(|(name, value)| value.clone().map(|value| ((*name).to_owned(), value)))
            .collect::<Vec<_>>(),
    )
}

fn check_since(given: &Flags) -> Res<()> {
    match given.get("since") {
        Some(text) if duration(&text).is_none() => Err(Fail::new(format!(
            "--since {text}: say it as 30m, 2h, 1d or 1w"
        ))),
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------- edit timeline

async fn timeline(client: &Client, given: &Flags) -> Res<()> {
    let Some(id) = given.rest.first() else {
        return Err(Fail::new(usage("timeline")));
    };
    check_since(given)?;
    let mac = given.get("mac");
    let answer = read_trace(
        client,
        "/api/trace/timeline",
        &[
            ("id", Some(id.clone())),
            ("mac", mac.clone()),
            ("since", given.get("since")),
            ("width", Some(columns().to_string())),
        ],
    )
    .await?;
    if answer.get("job").is_null() {
        let place = mac.map_or_else(|| " here".to_owned(), |mac| format!(" {mac} sent"));
        return Err(Fail::new(format!("no job {id} in the timings{place}: an export's or turn's id, a task id (edit tasks), a job key (edit jobs) or a project; edit timings lists what was timed")));
    }
    if given.json {
        out(&answer.pretty());
    } else {
        out(answer.text_at("text"));
    }
    Ok(())
}

// ---------------------------------------------------------------- edit timings

async fn timings(client: &Client, given: &Flags) -> Res<()> {
    check_since(given)?;
    let mac = given.get("mac");
    let found = read_trace(
        client,
        "/api/trace/timings",
        &[
            ("mac", mac),
            ("since", given.get("since")),
            ("category", given.get("category")),
            ("name", given.get("name")),
        ],
    )
    .await?;
    if given.json {
        out(&found.pretty());
    } else {
        out(&stats_text(&found, columns(), 40));
    }
    Ok(())
}

/// A time short enough for a column: 850ms, 12.4s, 3m05s, 2h04m.
pub fn short(ms: f64) -> String {
    if ms < 1000.0 {
        return format!("{}ms", ms.round());
    }
    let seconds = ms / 1000.0;
    if seconds < 60.0 {
        return format!("{seconds:.1}s");
    }
    let whole = seconds.round() as u64;
    if whole < 3600 {
        return format!("{}m{:02}s", whole / 60, whole % 60);
    }
    format!("{}h{:02}m", whole / 3600, (whole % 3600) / 60)
}

/// As people say it: 850 ms, 12.4 s, 3 min 05 s, 2 h 04 min.
pub fn said(ms: f64) -> String {
    if ms < 1000.0 {
        return format!("{} ms", ms.round());
    }
    let seconds = ms / 1000.0;
    if seconds < 60.0 {
        return format!("{seconds:.1} s");
    }
    let whole = seconds.round() as u64;
    if whole < 3600 {
        return format!("{} min {:02} s", whole / 60, whole % 60);
    }
    format!("{} h {:02} min", whole / 3600, (whole % 3600) / 60)
}

/// `edit timings`: each kind of job in a line, then the stages as a table, in `width` columns.
pub fn stats_text(found: &J, width: usize, limit: usize) -> String {
    let jobs = found.items("jobs");
    let stages = found.items("stages");
    if jobs.is_empty() && stages.is_empty() {
        return "No timings in that range".to_owned();
    }
    let num = |one: &J, key: &str| one.get(key).num().unwrap_or(0.0);
    let job_lines: Vec<String> = jobs
        .iter()
        .map(|one| {
            let on = |lead: &str| {
                one.string("waits_on")
                    .map_or(String::new(), |what| format!(" ({lead}{what})"))
            };
            let share = num(one, "wait_share");
            let mostly = if share >= 0.5 {
                format!("mostly waiting{}", on("on "))
            } else if share >= 0.05 {
                format!("{}% waiting{}", (share * 100.0).round(), on("mostly on "))
            } else {
                "working, hardly waiting".to_owned()
            };
            let bad: Vec<String> = [
                (num(one, "failed") > 0.0).then(|| format!("{} failed", one.get("failed").cell())),
                (num(one, "cancelled") > 0.0)
                    .then(|| format!("{} cancelled", one.get("cancelled").cell())),
            ]
            .into_iter()
            .flatten()
            .collect();
            let (kind, name) = (one.text_at("kind"), one.text_at("name"));
            let what = if kind == name {
                kind.to_owned()
            } else {
                format!("{kind} · {name}")
            };
            let bad = if bad.is_empty() {
                String::new()
            } else {
                format!(" · {}", bad.join(", "))
            };
            clip(
                &format!(
                    "{what}: {} · typical {} · worst {} · {mostly}{bad}",
                    one.get("count").cell(),
                    said(num(one, "median_ms")),
                    said(num(one, "max_ms"))
                ),
                width.saturating_sub(2),
            )
        })
        .collect();
    let names = ["count", "failed", "median", "p90", "worst", "total", "wait"];
    let cells: Vec<([String; 7], String)> = stages
        .iter()
        .take(limit)
        .map(|one| {
            (
                [
                    one.cell_at("count"),
                    if num(one, "failed") > 0.0 {
                        one.cell_at("failed")
                    } else {
                        String::new()
                    },
                    short(num(one, "median_ms")),
                    short(num(one, "p90_ms")),
                    short(num(one, "max_ms")),
                    short(num(one, "total_ms")),
                    if num(one, "wait_ms") >= 1.0 {
                        format!("{}%", (num(one, "wait_share") * 100.0).round())
                    } else {
                        String::new()
                    },
                ],
                format!("{}: {}", one.get("kind").text(), one.get("name").text()),
            )
        })
        .collect();
    let widths: Vec<usize> = names
        .iter()
        .enumerate()
        .map(|(at, column)| {
            cells
                .iter()
                .filter_map(|(cell, _)| cell.get(at).map(|text| text.chars().count()))
                .chain([column.len()])
                .max()
                .unwrap_or(0)
        })
        .collect();
    let room = width
        .saturating_sub(widths.iter().map(|one| one + 2).sum())
        .max(20);
    let join = |values: Vec<&str>| -> String {
        values
            .iter()
            .zip(&widths)
            .map(|(value, width)| format!("{value:>width$}"))
            .collect::<Vec<_>>()
            .join("  ")
    };
    let mut lines: Vec<String> = Vec::new();
    if !job_lines.is_empty() {
        lines.push("Jobs:".to_owned());
        lines.extend(job_lines.iter().map(|line| format!("  {line}")));
        lines.push(String::new());
    }
    if !cells.is_empty() {
        lines.push("Stages, the most time first:".to_owned());
        lines.push(format!("{}  stage", join(names.to_vec())));
        for (cell, stage) in &cells {
            lines.push(format!(
                "{}  {}",
                join(cell.iter().map(String::as_str).collect()),
                clip(stage, room)
            ));
        }
        if stages.len() > limit {
            lines.push(format!(
                "({} more stages: --name or --category narrows it, --json has them all)",
                stages.len() - limit
            ));
        }
    }
    lines.join("\n").trim_end().to_owned()
}

// ---------------------------------------------------------------- edit logs

/// What a filtered read keeps.
#[derive(Default)]
struct Picks {
    level: Option<String>,
    area: Option<String>,
    grep: Option<String>,
    job: Option<String>,
}

impl Picks {
    fn any(&self) -> bool {
        self.level.is_some() || self.area.is_some() || self.grep.is_some() || self.job.is_some()
    }
}

/// A line passes the level, area and pattern asked for.
struct Matcher {
    levels: Option<&'static [&'static str]>,
    areas: Option<Vec<String>>,
    grep: Option<Regex>,
}

impl Matcher {
    fn new(picks: &Picks) -> Res<Matcher> {
        let grep = match &picks.grep {
            None => None,
            Some(pattern) => Some(
                RegexBuilder::new(pattern)
                    .case_insensitive(true)
                    .build()
                    .map_err(|_| Fail::new(format!("--grep {pattern} isn't a pattern")))?,
            ),
        };
        let levels: Option<&'static [&'static str]> =
            match picks.level.as_deref().map(str::to_lowercase).as_deref() {
                Some("error") => Some(&["ERROR"]),
                Some("warn") => Some(&["WARN", "ERROR"]),
                _ => None,
            };
        let areas = picks.area.as_ref().map(|area| {
            area.split(',')
                .map(str::trim)
                .filter(|one| !one.is_empty())
                .map(str::to_owned)
                .collect()
        });
        Ok(Matcher {
            levels,
            areas,
            grep,
        })
    }

    /// Whether an entry (its head line, its whole text) passes.
    fn passes(&self, head: &str, whole: &str) -> bool {
        self.levels
            .is_none_or(|levels| levels.iter().any(|one| head.contains(&format!(" {one} ["))))
            && self
                .areas
                .as_ref()
                .is_none_or(|areas| areas.iter().any(|one| head.contains(&format!(" [{one}] "))))
            && self.grep.as_ref().is_none_or(|grep| grep.is_match(whole))
    }
}

/// Minutes east of UTC here at `ms`.
fn zone_minutes(ms: f64) -> i64 {
    let seconds = (ms / 1000.0) as libc::time_t;
    // SAFETY: localtime_r only writes the `tm` it's given, which lives for the call.
    unsafe {
        let mut local: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&seconds, &mut local).is_null() {
            0
        } else {
            i64::from(local.tm_gmtoff as i32) / 60
        }
    }
}

/// Days since 1970-01-01 of a civil date (Howard Hinnant's).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year - era * 400;
    let of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let of_cycle = of_era * 365 + of_era / 4 - of_era / 100 + of_year;
    era * 146_097 + of_cycle - 719_468
}

/// A log line's time (ms) from its local stamp (`2026-10-22 21:23:05.123 `) and the zone it was written in.
pub fn line_time(line: &str, tz: i64) -> Option<f64> {
    let stamp = line.get(..24)?;
    let bytes = stamp.as_bytes();
    let shape = "dddd-dd-dd dd:dd:dd.ddd ";
    if !shape.bytes().zip(bytes).all(|(want, got)| {
        if want == b'd' {
            got.is_ascii_digit()
        } else {
            want == *got
        }
    }) {
        return None;
    }
    let part = |from: usize, to: usize| {
        stamp
            .get(from..to)
            .and_then(|text| text.parse::<i64>().ok())
    };
    let days = days_from_civil(part(0, 4)?, part(5, 7)?, part(8, 10)?);
    let ms = (((days * 24 + part(11, 13)?) * 60 + part(14, 16)?) * 60 + part(17, 19)?) * 1000
        + part(20, 23)?;
    Some((ms - tz * 60_000) as f64)
}

fn log_path(client: &Client, n: u32) -> PathBuf {
    let dir = client.home_path().join("logs");
    if n == 0 {
        dir.join("edit.log")
    } else {
        dir.join(format!("edit.log.{n}"))
    }
}

/// This machine's log entries from `from` on that `test` passes, each with its continuation lines; the last
/// `limit`, and how many matched (log_read's `pick` over edit.log and those set aside, oldest first).
fn pick(client: &Client, from: f64, limit: usize, test: &Matcher) -> (usize, Vec<String>) {
    let tz = zone_minutes(now_ms());
    let mut kept: std::collections::VecDeque<Vec<String>> = std::collections::VecDeque::new();
    let mut matched = 0;
    for n in (0..=ROTATE_KEPT).rev() {
        let path = log_path(client, n);
        let written = std::fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|at| at.as_millis() as f64);
        if written.is_none_or(|written| written < from) {
            continue;
        }
        let bytes = std::fs::read(&path).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        let mut entry: Option<(Vec<String>, f64)> = None;
        let mut close = |entry: &mut Option<(Vec<String>, f64)>| {
            let Some((lines, at)) = entry.take() else {
                return;
            };
            let head = lines.first().map_or("", String::as_str);
            if at >= from && test.passes(head, &lines.join("\n")) {
                matched += 1;
                kept.push_back(lines);
                if kept.len() > limit.max(1) {
                    kept.pop_front();
                }
            }
        };
        let mut lines: Vec<&str> = text.split('\n').collect();
        if lines.last() == Some(&"") {
            lines.pop();
        }
        for line in lines {
            match line_time(line, tz) {
                Some(at) => {
                    close(&mut entry);
                    entry = Some((vec![line.to_owned()], at));
                }
                None => {
                    if let Some((lines, _)) = entry.as_mut() {
                        lines.push(line.to_owned());
                    }
                }
            }
        }
        close(&mut entry);
    }
    (matched, kept.into_iter().flatten().collect())
}

/// Lines as entries (time, level, area, words; a continuation joined to its line), for --json.
pub fn entries(lines: &[String]) -> Vec<J> {
    let mut list: Vec<(String, String, String, String)> = Vec::new();
    for line in lines {
        let head = line_time(line, 0).and_then(|_| {
            let rest = line.get(24..)?;
            let (level, rest) = rest.split_once(' ')?;
            if !matches!(level, "INFO" | "WARN" | "ERROR") {
                return None;
            }
            let rest = rest.strip_prefix('[')?;
            let (area, message) = rest.split_once("] ")?;
            (!area.contains(']')).then(|| {
                (
                    line.get(..23).unwrap_or("").to_owned(),
                    level.to_lowercase(),
                    area.to_owned(),
                    message.to_owned(),
                )
            })
        });
        match head {
            Some(entry) => list.push(entry),
            None => {
                if let Some(last) = list.last_mut() {
                    last.3.push('\n');
                    last.3.push_str(line);
                }
            }
        }
    }
    list.into_iter().map(|(at, level, area, message)| obj! { "at" => at, "level" => level, "area" => area, "message" => message }).collect()
}

async fn logs(client: &Client, given: &Flags) -> Res<()> {
    let follow = given.has("follow");
    let picks = Picks {
        level: given.get("level"),
        area: given.get("area").or_else(|| given.get("category")),
        grep: given.get("grep"),
        job: given.get("job"),
    };
    let mac = given.get("mac");
    let filtered = mac.is_some() || given.json || given.has("since") || picks.any();
    let asked = given.get("n").or_else(|| given.get("lines"));
    let count = asked
        .as_deref()
        .map_or(if filtered { 200.0 } else { 50.0 }, crate::words::js_number);
    let count = if count.is_finite() && count != 0.0 {
        count.max(0.0) as usize
    } else {
        50
    };
    let path = log_path(client, 0);
    // As it always was: the last lines, then (-f) what's written after.
    if !filtered {
        return tail(&path, count, follow, None, false).await;
    }
    if follow && (mac.is_some() || picks.job.is_some()) {
        return Err(Fail::new(
            "-f follows this machine's log as it's written: not with --mac or --job",
        ));
    }
    check_since(given)?;
    let matcher = Matcher::new(&picks)?;
    let picked = if mac.is_some() || picks.job.is_some() {
        read_trace(
            client,
            "/api/host/logs",
            &[
                ("mac", mac),
                ("since", given.get("since")),
                ("lines", Some(count.to_string())),
                ("level", picks.level.clone()),
                ("area", picks.area.clone()),
                ("grep", picks.grep.clone()),
                ("job", picks.job.clone()),
            ],
        )
        .await?
    } else {
        let back = given
            .get("since")
            .and_then(|text| duration(&text))
            .unwrap_or(2.0 * 3_600_000.0);
        let (matched, lines) = pick(client, now_ms() - back, count, &matcher);
        obj! { "matched" => matched, "lines" => J::Arr(lines.iter().map(J::from).collect()), "job" => J::Null, "notes" => J::Arr(Vec::new()) }
    };
    for note in picked.items("notes") {
        err(&format!("edit: {}", note.text()));
    }
    let lines: Vec<String> = picked.items("lines").iter().map(J::cell).collect();
    if given.json {
        for entry in entries(&lines) {
            out(&entry.compact());
        }
    } else if !lines.is_empty() {
        out(&lines.join("\n"));
    }
    if !given.json {
        let matched = picked.number("matched").unwrap_or(0.0) as usize;
        let cut = if matched > lines.len() {
            format!(" (the last {} shown; -n more)", lines.len())
        } else {
            String::new()
        };
        let job = picked.get("job");
        let job = if job.is_null() {
            String::new()
        } else {
            format!(
                " · job {}, {}",
                job.get("id").text(),
                said(job.get("ms").num().unwrap_or(0.0))
            )
        };
        err(&format!(
            "edit: {matched} line{} matched{cut}{job}",
            if matched == 1 { "" } else { "s" }
        ));
    }
    if follow {
        return tail(&path, 0, true, Some(&matcher), true).await;
    }
    Ok(())
}

fn write_out(bytes: &[u8]) {
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    let _ = lock.write_all(bytes);
    let _ = lock.flush();
}

/// `path`'s last `count` lines (those `keep` passes), and with `follow` what's written after, as it's written (a
/// new file once it rotates).
async fn tail(
    path: &Path,
    count: usize,
    follow: bool,
    keep: Option<&Matcher>,
    from_end: bool,
) -> Res<()> {
    let mut at: u64 = 0;
    match std::fs::read(path) {
        Ok(bytes) => {
            if !from_end {
                let text = String::from_utf8_lossy(&bytes);
                let lines: Vec<&str> = text.split('\n').collect();
                let shown = match keep {
                    None => lines
                        .get(lines.len().saturating_sub(count + 1)..)
                        .unwrap_or(&[])
                        .join("\n"),
                    Some(keep) => {
                        let passed: Vec<&str> = lines
                            .iter()
                            .copied()
                            .filter(|line| keep.passes(line, line))
                            .collect();
                        let mut shown = passed
                            .get(passed.len().saturating_sub(count)..)
                            .unwrap_or(&[])
                            .join("\n");
                        shown.push('\n');
                        shown
                    }
                };
                write_out(shown.as_bytes());
            }
            at = bytes.len() as u64;
        }
        Err(_) if !follow => return Err(Fail::new(format!("no log at {} yet", path.display()))),
        Err(_) => {}
    }
    if !follow {
        return Ok(());
    }
    let mut partial = String::new();
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let Ok(bytes) = std::fs::metadata(path).map(|meta| meta.len()) else {
            continue;
        };
        // Rotated (edit.log set aside as edit.log.1): the new file from its start.
        if bytes < at {
            at = 0;
        }
        if bytes == at {
            continue;
        }
        let mut chunk = Vec::new();
        if let Ok(mut file) = std::fs::File::open(path) {
            if file.seek(SeekFrom::Start(at)).is_ok() {
                let _ = file.take(bytes - at).read_to_end(&mut chunk);
            }
        }
        at += chunk.len() as u64;
        let Some(keep) = keep else {
            write_out(&chunk);
            continue;
        };
        partial.push_str(&String::from_utf8_lossy(&chunk));
        let mut lines: Vec<String> = partial.split('\n').map(str::to_owned).collect();
        partial = lines.pop().unwrap_or_default();
        for line in lines.iter().filter(|line| keep.passes(line, line)) {
            write_out(format!("{line}\n").as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_log_stamps_and_entries() {
        assert_eq!(
            line_time("2026-10-22 21:23:05.123 INFO [edit] hi", 120),
            Some(1_792_696_985_123.0)
        );
        assert_eq!(line_time("  continuation", 0), None);
        let lines = vec![
            "2026-10-22 21:23:05.123 WARN [export] slow".to_owned(),
            "  at frame 3".to_owned(),
        ];
        assert_eq!(
            entries(&lines)[0].compact(),
            r#"{"at":"2026-10-22 21:23:05.123","level":"warn","area":"export","message":"slow\n  at frame 3"}"#
        );
        assert_eq!(duration("30m"), Some(1_800_000.0));
        assert_eq!(duration("45"), Some(45_000.0));
        assert_eq!(duration("soon"), None);
        assert_eq!(short(850.0), "850ms");
        assert_eq!(said(185_000.0), "3 min 05 s");
        let found = obj! { "jobs" => J::Arr(vec![obj! { "kind" => "export", "name" => "export", "count" => 3, "failed" => 1, "cancelled" => 0, "median_ms" => 12_400, "max_ms" => 60_000, "wait_share" => 0.6, "waits_on" => "ffmpeg" }]), "stages" => J::Arr(Vec::new()) };
        let stage = obj! {"name"=>"render","kind"=>"export","count"=>1,"median_ms"=>12400};
        let report = stats_text(&obj! {"stages"=>J::Arr(vec![stage])}, 100, 40);
        assert!(report.contains("Stages, the most time first:"));
        assert!(report.contains("export: render"));
        assert_eq!(stats_text(&found, 100, 40), "Jobs:\n  export: 3 · typical 12.4 s · worst 1 min 00 s · mostly waiting (on ffmpeg) · 1 failed");
    }
}
