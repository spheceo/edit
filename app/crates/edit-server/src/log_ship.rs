//! Each computer's log, its timings, its crashes and a note when Edit stopped without quitting, kept in the team's
//! cloud as they happen (log_ship.ts), so an admin reads them with that computer off or Edit closed. Every five
//! minutes (remote_actions.rs `keep_latest`) the log written since the last send goes up, gzipped, as one chunk; once
//! more at start (what the last run left) and on the way out (within three seconds). Under `edit/reports/`, so anyone
//! signed in writes and only an admin reads or lists; the relay deletes them after 30 days (reports_sweep.ts).
//!
//! What's sent says what Edit was doing, and nothing about the rest of the computer (diag/for_team.rs: no path but
//! Edit's own, no secret, no address); of macOS's crash reports, only Edit's programs' and only what tells the crash
//! apart (log_ship/crash.rs).
//!
//! Where it was sent up to is kept in `<home>/logs/shipped.json` (`{log: {ino, offset}, timings, crashes,
//! crashesAt}`, the file's inode staying with it when it's set aside as `edit.log.1`…).

mod crash;

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::cloud::Verb;
use crate::config::current_build;
use crate::files::now_ms;
use crate::jobs::iso;
use crate::problem_reports::slug;
use crate::{diag, App};

/// `<mac>/<day>/<time>.log.gz` and `.timings.gz`: a chunk of that computer's log or timings, sent at that time (UTC).
pub const LOGS: &str = "edit/reports/logs/";
/// `<mac>/<day>/<time>-<name>.gz`: a crash report macOS wrote, or `…-stopped.txt.gz`.
pub const CRASHES: &str = "edit/reports/crashes/";
/// A chunk is at most this much of the log; past it, the oldest part goes and the chunk says how much was left out.
pub const MAX_CHUNK: u64 = 5 << 20;
/// A crash report is read whole or not at all; what's sent of it is far smaller.
const MAX_CRASH: u64 = 16 << 20;
/// On the first look, crash reports this recent are sent.
const CRASH_DAYS: u64 = 7;
const DAY: u64 = 86_400_000;
/// The longest the way out waits for the last send.
const QUIT: Duration = Duration::from_secs(3);
const PUT: Duration = Duration::from_secs(60);
const WARN_EVERY_MS: u64 = 60 * 60_000;
/// How many of a stopped run's last log lines its note carries.
const TAIL: usize = 300;

/// Where a file was sent up to: its inode and the byte after.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    pub ino: u64,
    pub offset: u64,
}

#[derive(Clone, Debug, Default)]
struct Shipped {
    log: Option<Mark>,
    timings: Option<Mark>,
    crashes: Vec<String>,
    crashes_at: Option<u64>,
}

fn mark_of(value: Option<&Value>) -> Option<Mark> {
    let value = value?;
    Some(Mark {
        ino: value.get("ino")?.as_u64()?,
        offset: value.get("offset")?.as_u64()?,
    })
}

fn mark_json(mark: Option<Mark>) -> Value {
    mark.map_or(
        Value::Null,
        |mark| json!({ "ino": mark.ino, "offset": mark.offset }),
    )
}

fn state_path(home: &Path) -> PathBuf {
    home.join("logs").join("shipped.json")
}

fn read_state(home: &Path) -> Shipped {
    let Some(value) = std::fs::read(state_path(home))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    else {
        return Shipped::default();
    };
    Shipped {
        log: mark_of(value.get("log")),
        timings: mark_of(value.get("timings")),
        crashes: value
            .get("crashes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|name| name.as_str().map(str::to_owned))
            .collect(),
        crashes_at: value.get("crashesAt").and_then(Value::as_u64),
    }
}

fn write_state(home: &Path, state: &Shipped) {
    let value = json!({
        "log": mark_json(state.log),
        "timings": mark_json(state.timings),
        "crashes": state.crashes,
        "crashesAt": state.crashes_at,
    });
    let written = std::fs::create_dir_all(home.join("logs"))
        .and_then(|()| crate::files::write_atomic(&state_path(home), value.to_string().as_bytes()));
    if let Err(error) = written {
        diag::warn(
            "reports",
            &format!("keeping where the log was sent up to: {error}"),
        );
    }
}

// ── Names ──

/// A moment as it's named in keys: ISO 8601 in UTC with `-` for `:` (`2026-11-15T10-05-00.123Z`).
pub fn time_name(at: u64) -> String {
    iso(at).replace(':', "-")
}

fn day_of(time: &str) -> String {
    time.chars().take(10).collect()
}

/// Where a chunk of `machine`'s log sent at `at` goes.
pub fn chunk_key(machine: &str, at: u64) -> String {
    let time = time_name(at);
    format!("{LOGS}{}/{}/{time}.log.gz", slug(machine), day_of(&time))
}

/// Where a chunk of `machine`'s timings sent at `at` goes: beside its log's.
pub fn timings_key(machine: &str, at: u64) -> String {
    let time = time_name(at);
    format!(
        "{LOGS}{}/{}/{time}.timings.gz",
        slug(machine),
        day_of(&time)
    )
}

/// Where a crash report (or the stopped note, `stopped.txt`) from `machine` goes, named by when it was written.
pub fn crash_key(machine: &str, at: u64, name: &str) -> String {
    let time = time_name(at);
    let mut clean = String::new();
    for char in name.chars() {
        if char.is_ascii_alphanumeric() || matches!(char, '.' | '_' | '-') {
            clean.push(char);
        } else if !clean.ends_with('-') {
            clean.push('-');
        }
    }
    let clean: String = clean.chars().take(120).collect();
    format!(
        "{CRASHES}{}/{}/{time}-{clean}.gz",
        slug(machine),
        day_of(&time)
    )
}

/// When a chunk's or crash's key says it was sent or written (ms), or `None` when it isn't one of these.
pub fn key_time(key: &str) -> Option<u64> {
    static TIME: std::sync::OnceLock<Option<regex::Regex>> = std::sync::OnceLock::new();
    let time = TIME
        .get_or_init(|| {
            regex::Regex::new(r"^(\d{4})-(\d\d)-(\d\d)T(\d\d)-(\d\d)-(\d\d)(?:\.(\d{3}))?Z").ok()
        })
        .as_ref()?;
    let name = key.rsplit('/').next().unwrap_or(key);
    let found = time.captures(name)?;
    let number = |n: usize| -> Option<u64> { found.get(n)?.as_str().parse().ok() };
    let (year, month, day) = (number(1)?, number(2)?, number(3)?);
    let days = days_from_civil(i64::try_from(year).ok()?, month, day)?;
    let ms = found
        .get(7)
        .and_then(|ms| ms.as_str().parse::<u64>().ok())
        .unwrap_or(0);
    Some(days * DAY + number(4)? * 3_600_000 + number(5)? * 60_000 + number(6)? * 1000 + ms)
}

/// Days since 1970-01-01 of a calendar date (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: u64, day: u64) -> Option<u64> {
    let month = i64::try_from(month).ok()?;
    let day = i64::try_from(day).ok()?;
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    u64::try_from(era * 146_097 + doe - 719_468).ok()
}

/// This computer's offset from UTC at `at`, as `+02:00`.
pub fn utc_offset(at: u64) -> String {
    let minutes = diag::zone_minutes(at);
    let whole = minutes.unsigned_abs();
    format!(
        "{}{:02}:{:02}",
        if minutes < 0 { "-" } else { "+" },
        whole / 60,
        whole % 60
    )
}

// ── The log since the last send ──

/// The log since a mark: its bytes (whole lines), how much was left out, why, and the mark after.
#[derive(Clone, Debug)]
pub struct Collected {
    pub bytes: Vec<u8>,
    pub skipped: u64,
    pub why: Vec<String>,
    pub next: Mark,
}

#[cfg(unix)]
fn ino(meta: &std::fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::ino(meta)
}

#[cfg(not(unix))]
fn ino(_meta: &std::fs::Metadata) -> u64 {
    0
}

fn read_range(path: &Path, from: u64, to: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    if to <= from {
        return bytes;
    }
    if let Ok(mut file) = std::fs::File::open(path) {
        if file.seek(SeekFrom::Start(from)).is_ok() {
            let _ = file.take(to - from).read_to_end(&mut bytes);
        }
    }
    bytes
}

/// The log `file` in `dir` written since `mark`, oldest first: the rest of the file the mark was in (set aside as
/// `file.N` since), the files set aside after it, then `file`. At most `max` bytes, the newest, whole lines only (one
/// being written waits for the next send). `None` when there's no log.
pub fn collect(
    dir: &Path,
    mark: Option<Mark>,
    max: u64,
    kept: u32,
    file: &str,
) -> Option<Collected> {
    let path = dir.join(file);
    let meta = std::fs::metadata(&path).ok()?;
    let (size, inode) = (meta.len(), ino(&meta));
    let mut why = Vec::new();
    // (path, from, to)
    let mut parts: Vec<(PathBuf, u64, u64)> = Vec::new();
    let mut from = 0;
    match mark {
        Some(mark) if mark.ino == inode => {
            if size >= mark.offset {
                from = mark.offset;
            } else {
                why.push(format!(
                    "the log was cut short since the last send ({} bytes, now {size}): sent from its start",
                    mark.offset
                ));
            }
        }
        Some(mark) => {
            // Set aside since: file.1 is the newest of those.
            let mut aside: Vec<(PathBuf, u64, u64)> = Vec::new();
            for n in 1..=kept {
                let one = dir.join(format!("{file}.{n}"));
                let Ok(meta) = std::fs::metadata(&one) else {
                    break;
                };
                aside.push((one, meta.len(), ino(&meta)));
            }
            match aside.iter().position(|(_, _, inode)| *inode == mark.ino) {
                None => why.push(
                    "the log was set aside more often than it's kept since the last send: sent from edit.log's start"
                        .to_owned(),
                ),
                Some(at) => {
                    for (n, (one, size, _)) in aside.iter().enumerate().take(at + 1).rev() {
                        let from = if n == at && *size >= mark.offset {
                            mark.offset
                        } else {
                            0
                        };
                        parts.push((one.clone(), from, *size));
                    }
                }
            }
        }
        None => {}
    }
    parts.push((path, from, size));
    // The newest `max` bytes.
    let mut total: u64 = parts.iter().map(|(_, from, to)| to - from).sum();
    let mut skipped = 0;
    for part in &mut parts {
        if total <= max {
            break;
        }
        let cut = (part.2 - part.1).min(total - max);
        part.1 += cut;
        total -= cut;
        skipped += cut;
    }
    let own = parts.last().map_or(0, |(_, from, to)| to - from);
    let mut bytes: Vec<u8> = parts
        .iter()
        .flat_map(|(path, from, to)| read_range(path, *from, *to))
        .collect();
    if skipped > 0 {
        // Cut mid-line: from the next whole one.
        let drop = bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(bytes.len(), |at| at + 1);
        bytes.drain(..drop);
        skipped += u64::try_from(drop).unwrap_or(0);
        why.push(format!(
            "{skipped} bytes of the log left out before this (more than {max} since the last send)"
        ));
    }
    // A line still being written goes next time.
    let last = bytes.iter().rposition(|byte| *byte == b'\n');
    let partial = u64::try_from(bytes.len() - last.map_or(0, |at| at + 1)).unwrap_or(0);
    let mut offset = size;
    if partial > 0 && partial <= own.min(u64::try_from(bytes.len()).unwrap_or(0)) {
        bytes.truncate(last.map_or(0, |at| at + 1));
        offset -= partial;
    }
    Some(Collected {
        bytes,
        skipped,
        why,
        next: Mark { ino: inode, offset },
    })
}

fn headed(kind: &str, machine: &str, at: u64, collected: &Collected) -> String {
    let mut said = vec![format!(
        "# Edit's {kind} from {machine} · {} · sent {} · times UTC{}",
        current_build(),
        iso(at),
        utc_offset(at)
    )];
    said.extend(collected.why.iter().map(|why| format!("# {why}")));
    format!(
        "{}\n{}",
        said.join("\n"),
        diag::for_team(&String::from_utf8_lossy(&collected.bytes))
    )
}

/// A chunk as it's sent: a line saying whose log it is, when and in which time zone its times are, then its lines.
pub fn chunk_text(machine: &str, at: u64, collected: &Collected) -> String {
    headed("log", machine, at, collected)
}

pub fn timings_text(machine: &str, at: u64, collected: &Collected) -> String {
    headed("timings", machine, at, collected)
}

// ── A run that stopped without quitting ──

/// The run before this one, when it never quit: its build, when it started and its log's last lines.
#[derive(Clone, Debug)]
pub struct Stopped {
    pub build: String,
    pub started: u64,
    pub tail: Vec<String>,
}

/// How the run before this one ended (#241: turns were cut off three times and nothing said why).
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize, PartialEq, Eq)]
pub struct Ended {
    pub at: u64,
    pub why: String,
    /// What it cut off.
    pub running: Vec<String>,
}

fn ended_file(home: &Path) -> PathBuf {
    home.join("logs").join("stopped.json")
}

/// Kept as this run stops, for the next to say.
pub fn note_end(home: &Path, why: &str, running: Vec<String>) {
    let ended = Ended {
        at: crate::files::now_ms(),
        why: why.to_owned(),
        running,
    };
    diag::info("edit", &format!("stopping: {}", end_text(&ended)));
    let kept = serde_json::to_vec(&ended)
        .map_err(std::io::Error::other)
        .and_then(|text| crate::files::write_atomic(&ended_file(home), &text));
    if let Err(error) = kept {
        diag::warn("edit", &format!("couldn't note why Edit stopped: {error}"));
    }
}

/// How the last run ended, read once as this one starts: as it noted, or (its mark still there) killed or crashed.
pub fn take_end(home: &Path) -> Option<Ended> {
    let file = ended_file(home);
    let noted = std::fs::read(&file)
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok());
    let _ = std::fs::remove_file(&file);
    noted.or_else(|| {
        last_stop(home).map(|run| Ended {
            at: 0,
            why: format!(
                "it ended without quitting: it crashed, was killed, or the computer went off ({})",
                if run.build.is_empty() {
                    "build unknown"
                } else {
                    &run.build
                }
            ),
            running: Vec::new(),
        })
    })
}

/// "nightly-160 was installed; cut off: an agent turn, an export".
pub fn end_text(ended: &Ended) -> String {
    if ended.running.is_empty() {
        ended.why.clone()
    } else {
        format!("{}; cut off: {}", ended.why, ended.running.join(", "))
    }
}

/// The pid in the last run's mark (`logs/running.json`), if it didn't quit.
pub(crate) fn last_pid(home: &Path) -> Option<u32> {
    let value: Value =
        serde_json::from_slice(&std::fs::read(home.join("logs").join("running.json")).ok()?)
            .ok()?;
    u32::try_from(value.get("pid").and_then(Value::as_u64)?).ok()
}

/// The last run's mark (`logs/running.json`), still there when it didn't quit: read before this run writes its own
/// (lib.rs `serve`).
pub fn last_stop(home: &Path) -> Option<Stopped> {
    let value: Value =
        serde_json::from_slice(&std::fs::read(home.join("logs").join("running.json")).ok()?)
            .ok()?;
    let pid = value.get("pid").and_then(Value::as_u64);
    if pid.and_then(|pid| u32::try_from(pid).ok()) == Some(std::process::id()) {
        return None;
    }
    let text = std::fs::read(home.join("logs").join("edit.log")).ok()?;
    let start = text.len().saturating_sub(512 * 1024);
    let text = String::from_utf8_lossy(text.get(start..).unwrap_or_default()).into_owned();
    let lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let tail = lines
        .get(lines.len().saturating_sub(TAIL)..)
        .unwrap_or_default()
        .to_vec();
    Some(Stopped {
        build: value
            .get("build")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        started: value.get("started").and_then(Value::as_u64).unwrap_or(0),
        tail,
    })
}

/// The note of a run that stopped without quitting: when, and its log's last lines.
pub fn stopped_text(machine: &str, run: &Stopped, now: u64) -> String {
    let around = run
        .tail
        .iter()
        .rev()
        .find(|line| line.len() >= 19 && line.as_bytes().first().is_some_and(u8::is_ascii_digit))
        .and_then(|line| line.get(..19))
        .map_or_else(
            || format!("some time after {}", diag::stamp(run.started)),
            str::to_owned,
        );
    let build = if run.build.is_empty() {
        "?"
    } else {
        &run.build
    };
    let mut lines = vec![
        format!(
            "Edit stopped unexpectedly around {around} on {machine} (its local time, UTC{}).",
            utc_offset(now)
        ),
        format!(
            "That run: {build}, started {}. Now running {}.",
            diag::stamp(run.started), current_build()
        ),
        "No crash report for it: stopped from outside, the computer shut down or restarted, or not a Mac."
            .to_owned(),
        String::new(),
        format!("Its log's last {} lines:", run.tail.len()),
    ];
    lines.extend(run.tail.iter().cloned());
    diag::for_team(&lines.join("\n"))
}

// ── Sending ──

struct Place {
    home: PathBuf,
    machine: String,
    /// macOS's crash reports' folder; `None` where there's none.
    reports: Option<PathBuf>,
}

/// The log's sending, per server.
#[derive(Default)]
pub struct LogShip {
    place: Mutex<Option<Arc<Place>>>,
    stopped: Mutex<Option<Stopped>>,
    flight: tokio::sync::Mutex<()>,
    warned_at: Mutex<u64>,
}

impl LogShip {
    /// The run before this one, when it stopped without quitting (lib.rs `serve`, before this run marks itself).
    pub fn note_stopped(&self, stopped: Option<Stopped>) {
        *self.stopped.lock() = stopped;
    }
}

fn mac_reports() -> Option<PathBuf> {
    cfg!(target_os = "macos").then(|| {
        crate::files::user_home()
            .join("Library")
            .join("Logs")
            .join("DiagnosticReports")
    })
}

/// Starts sending this computer's log (remote_actions.rs `keep_latest`), sending at once what the last run left.
/// Once, whatever calls it again.
pub fn start(app: &Arc<App>, reports: Option<PathBuf>) {
    {
        let mut place = app.log_ship.place.lock();
        if place.is_some() {
            return;
        }
        *place = Some(Arc::new(Place {
            home: app.store.home().to_path_buf(),
            machine: app.machine.clone(),
            reports: reports.or_else(mac_reports),
        }));
    }
    let app = Arc::clone(app);
    tokio::spawn(async move { ship(&app).await });
}

/// Sends what's new now (one send at a time: a second waits for the first). Never fails.
pub async fn ship(app: &App) {
    let _one = app.log_ship.flight.lock().await;
    let Some(here) = app.log_ship.place.lock().clone() else {
        return;
    };
    // Signed out: the marks stay where they were, so it's all sent once someone signs in.
    if !app.cloud.enabled() {
        return;
    }
    if let Err(error) = once(app, &here).await {
        let now = now_ms();
        let mut warned = app.log_ship.warned_at.lock();
        if now.saturating_sub(*warned) < WARN_EVERY_MS {
            return;
        }
        *warned = now;
        diag::warn(
            "reports",
            &format!(
                "sending the log to the team's cloud (tried again every five minutes, said at most hourly): {error}"
            ),
        );
    }
}

/// On the way out: what's left of the log sent, within three seconds, never longer. What doesn't make it goes at
/// the next start.
pub async fn finish(app: &App) {
    if app.log_ship.place.lock().is_none() {
        return;
    }
    let _ = tokio::time::timeout(QUIT, ship(app)).await;
}

async fn once(app: &App, here: &Place) -> Result<(), String> {
    let stopped = app.log_ship.stopped.lock().clone();
    if let Some(run) = stopped {
        let now = now_ms();
        let machine = here.machine.clone();
        let text = blocking(move || stopped_text(&machine, &run, now)).await?;
        put(app, &crash_key(&here.machine, now, "stopped.txt"), &text).await?;
        *app.log_ship.stopped.lock() = None;
        diag::info(
            "reports",
            "sent the team a note that the last run stopped without quitting",
        );
    }
    if let Some(reports) = &here.reports {
        send_crashes(app, here, reports).await?;
    }
    send_log(app, here).await
}

fn gzip(text: &str) -> Result<Vec<u8>, String> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder
        .write_all(text.as_bytes())
        .map_err(|error| error.to_string())?;
    encoder.finish().map_err(|error| error.to_string())
}

async fn put(app: &App, key: &str, text: &str) -> Result<(), String> {
    let body = gzip(text)?;
    let url = app
        .cloud
        .presign(key, Verb::Put, None, false)
        .await
        .map_err(|error| error.message().to_owned())?;
    let answer = app
        .relay
        .http()
        .put(url)
        .header("content-type", "application/gzip")
        .body(body)
        .timeout(PUT)
        .send()
        .await
        .map_err(|error| crate::service::words(&error))?;
    if !answer.status().is_success() {
        return Err(format!(
            "R2 answered {} for {key}",
            answer.status().as_u16()
        ));
    }
    Ok(())
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    crate::spawn_blocking(work)
        .await
        .map_err(|error| error.to_string())
}

async fn send_log(app: &App, here: &Place) -> Result<(), String> {
    let home = here.home.clone();
    let state = {
        let home = home.clone();
        blocking(move || read_state(&home)).await?
    };
    let logs = home.join("logs");
    let got = {
        let logs = logs.clone();
        blocking(move || collect(&logs, state.log, MAX_CHUNK, diag::ROTATE_KEPT, "edit.log"))
            .await?
    };
    if let Some(got) = got {
        if !got.bytes.is_empty() {
            let now = now_ms();
            let (machine, sent) = (here.machine.clone(), got.clone());
            let text = blocking(move || chunk_text(&machine, now, &sent)).await?;
            put(app, &chunk_key(&here.machine, now), &text).await?;
        }
        let home = home.clone();
        blocking(move || {
            let mut state = read_state(&home);
            state.log = Some(got.next);
            write_state(&home, &state);
        })
        .await?;
    }
    blocking(crate::trace::flush).await?;
    let timings = {
        let logs = logs.clone();
        blocking(move || {
            collect(
                &logs,
                state.timings,
                MAX_CHUNK,
                crate::trace::ROTATE_KEPT,
                crate::trace::FILE,
            )
        })
        .await?
    };
    let Some(timings) = timings else {
        return Ok(());
    };
    if !timings.bytes.is_empty() {
        let now = now_ms();
        let (machine, sent) = (here.machine.clone(), timings.clone());
        let text = blocking(move || timings_text(&machine, now, &sent)).await?;
        put(app, &timings_key(&here.machine, now), &text).await?;
    }
    blocking(move || {
        let mut state = read_state(&home);
        state.timings = Some(timings.next);
        write_state(&home, &state);
    })
    .await
}

/// macOS's crash reports of Edit's programs written since the last look, each sent once.
async fn send_crashes(app: &App, here: &Place, dir: &Path) -> Result<(), String> {
    let dir = dir.to_path_buf();
    let home = here.home.clone();
    let looked_at = now_ms();
    let (state, found) = {
        let home = home.clone();
        blocking(move || {
            let state = read_state(&home);
            let since = state
                .crashes_at
                .unwrap_or(looked_at.saturating_sub(CRASH_DAYS * DAY))
                .saturating_sub(10 * 60_000);
            let mut names: Vec<String> = std::fs::read_dir(&dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| crash::is_edits(name))
                .collect();
            names.sort();
            let mut found = Vec::new();
            for name in names {
                if state.crashes.contains(&name) {
                    continue;
                }
                let path = dir.join(&name);
                let Ok(meta) = std::fs::metadata(&path) else {
                    continue;
                };
                let written = meta
                    .modified()
                    .ok()
                    .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |at| u64::try_from(at.as_millis()).unwrap_or(0));
                if !meta.is_file() || written < since {
                    continue;
                }
                let text = (meta.len() <= MAX_CRASH)
                    .then(|| read_range(&path, 0, meta.len()))
                    .and_then(|bytes| crash::for_team(&String::from_utf8_lossy(&bytes)));
                found.push((name, written, text));
            }
            (state, found)
        })
        .await?
    };
    let mut sent = state.crashes;
    for (name, written, text) in found {
        // Another app's of the same name, or one that can't be read: not looked at again.
        let Some(text) = text else {
            sent.push(name);
            continue;
        };
        put(
            app,
            &crash_key(&here.machine, written, &name),
            &format!(
                "# {name} from {} · {} · written {}\n{}",
                here.machine,
                current_build(),
                iso(written),
                text
            ),
        )
        .await?;
        sent.push(name.clone());
        diag::info(
            "reports",
            &format!("sent macOS's crash report {name} to the team"),
        );
    }
    let keep = sent.len().saturating_sub(200);
    let sent: Vec<String> = sent.into_iter().skip(keep).collect();
    blocking(move || {
        let mut state = read_state(&home);
        state.crashes = sent;
        state.crashes_at = Some(looked_at);
        write_state(&home, &state);
    })
    .await
}

// ── Reading them back ──

/// R2 keeps what's sent this many days (a day over for the edges): nothing older is asked for.
pub const KEPT_DAYS: u64 = 31;

/// `mac`'s (its slug's) chunks under `prefix` sent since `from` ending in `ending`, fetched to `dir` (each once: a
/// chunk never changes), oldest first.
pub async fn pull(
    app: &App,
    prefix: &str,
    mac: &str,
    asked: u64,
    dir: &Path,
    ending: &str,
) -> Result<Vec<PathBuf>, String> {
    pull_from(&app.cloud, prefix, mac, asked, dir, ending).await
}

/// `pull` from `cloud` itself (`edit-server remote`, signed in on a home it doesn't serve).
pub async fn pull_from(
    cloud: &crate::cloud::Cloud,
    prefix: &str,
    mac: &str,
    asked: u64,
    dir: &Path,
    ending: &str,
) -> Result<Vec<PathBuf>, String> {
    let now = now_ms();
    let from = asked.max(now.saturating_sub(KEPT_DAYS * DAY));
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let mut keys = Vec::new();
    let mut at = from - from % DAY;
    while at <= now {
        let day = day_of(&iso(at));
        for object in cloud
            .list(&format!("{prefix}{mac}/{day}/"))
            .await
            .map_err(|error| error.message().to_owned())?
        {
            if key_time(&object.key).is_some_and(|time| time >= from)
                && object.key.ends_with(ending)
            {
                keys.push(object.key);
            }
        }
        at += DAY;
    }
    keys.sort();
    let mut out = Vec::new();
    for key in keys {
        let path = dir.join(key.rsplit('/').next().unwrap_or(&key));
        if !path.exists() {
            cloud
                .download(&key, &path, None)
                .await
                .map_err(|error| error.message().to_owned())?;
        }
        out.push(path);
    }
    Ok(out)
}

/// A sent file read back: its `# ` lines, its time zone (minutes east of UTC) and the rest.
pub type Sent = (Vec<String>, Option<i64>, Vec<String>);

/// A sent chunk or crash file, read back: its `# ` lines, its time zone (minutes east of UTC) and the rest.
pub fn read_sent(path: &Path) -> Result<Sent, String> {
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    let mut text = String::new();
    flate2::read::GzDecoder::new(bytes.as_slice())
        .read_to_string(&mut text)
        .map_err(|error| error.to_string())?;
    let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
    let notes: Vec<String> = lines
        .iter()
        .take_while(|line| line.starts_with("# "))
        .map(|line| line.get(2..).unwrap_or_default().to_owned())
        .collect();
    lines.drain(..notes.len());
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    let tz = notes.first().and_then(|first| {
        let (_, zone) = first.split_once("times UTC")?;
        let sign = if zone.starts_with('-') { -1 } else { 1 };
        let hours: i64 = zone.get(1..3)?.parse().ok()?;
        let minutes: i64 = zone.get(4..6)?.parse().ok()?;
        Some(sign * (hours * 60 + minutes))
    });
    Ok((notes, tz, lines))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_carry_their_time() {
        let at = 1_763_201_100_123;
        let key = chunk_key("JJ's Mac", at);
        assert!(key.starts_with("edit/reports/logs/jj-s-mac/"));
        assert_eq!(key_time(&key), Some(at));
        assert_eq!(key_time("edit/reports/logs/x/nope.log.gz"), None);
    }

    #[test]
    fn collects_whole_lines_since_the_mark() {
        let dir = std::env::temp_dir().join(format!("edit-ship-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let log = dir.join("edit.log");
        std::fs::write(&log, "one\ntwo\nthr").ok();
        let first = collect(&dir, None, MAX_CHUNK, 5, "edit.log");
        let first = first
            .as_ref()
            .map(|got| (got.bytes.clone(), got.next.offset));
        assert_eq!(first, Some((b"one\ntwo\n".to_vec(), 8)));
        let mark = collect(&dir, None, MAX_CHUNK, 5, "edit.log").map(|got| got.next);
        std::fs::write(&log, "one\ntwo\nthree\n").ok();
        let next = collect(&dir, mark, MAX_CHUNK, 5, "edit.log").map(|got| got.bytes);
        assert_eq!(next, Some(b"three\n".to_vec()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
