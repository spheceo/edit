//! The server's log (apps/server/src/diag.ts): what Edit did, what went wrong and how long things took, so one
//! report says it when something breaks. Recent lines stay in memory (`/api/logs`, `/api/diagnostics`); every line
//! also goes to `<home>/logs/edit.log` (private to this user, set aside as `edit.log.1`… past 8 MB, five kept), so
//! it survives a crash. Problems still show in the terminal running Edit. Email addresses are masked and URLs
//! (presigned ones are credentials) replaced before anything is kept. Timed work is kept per operation for the
//! report's table (`record`, `timings`); the engine's own lines and timings come here too (`EngineSink`), its
//! timings of a project's stages under that project's job in the timings (trace.rs). What of it leaves this computer
//! goes through `for_team` (diag/for_team.rs).

mod for_team;

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Serialize;

pub use for_team::{for_team, for_team_at, secret_name, secrets, value_for_team, Places};

/// Lines kept in memory.
const KEPT: usize = 2000;
/// The log file is set aside past this many bytes, and this many set aside are kept (about a week of a busy Mac's).
pub const ROTATE_BYTES: u64 = 8 << 20;
pub const ROTATE_KEPT: u32 = 5;
/// Durations kept per operation, for its median.
const RECENT: usize = 64;
/// Finished work slower than this is logged even when it went fine.
const SLOW_MS: f64 = 2000.0;

#[derive(Clone, Serialize)]
pub struct Line {
    pub at: u64,
    pub level: &'static str,
    pub area: String,
    pub message: String,
}

/// A file appended to and set aside as it grows (`edit.log`, `timings.jsonl`): past `bytes` it's renamed `.1`, the
/// one before `.2`, and so on, `kept` set aside at most.
pub struct Rotating {
    path: PathBuf,
    file: Option<File>,
    size: u64,
    bytes: u64,
    kept: u32,
}

impl Rotating {
    /// Opens `path` to append (private to this user), counting what's in it already.
    pub fn open(path: &Path, bytes: u64, kept: u32) -> std::io::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
            private(dir, 0o700);
        }
        let file = append(path)?;
        let size = file.metadata().map_or(0, |meta| meta.len());
        Ok(Self {
            path: path.to_path_buf(),
            file: Some(file),
            size,
            bytes,
            kept,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appends `text`, then sets the file aside once it's past its size. A full disk mustn't take the server down.
    pub fn write(&mut self, text: &[u8]) {
        let Some(file) = self.file.as_mut() else {
            return;
        };
        if file.write_all(text).is_err() {
            return;
        }
        self.size += text.len() as u64;
        if self.size > self.bytes {
            self.rotate();
        }
    }

    fn rotate(&mut self) {
        for n in (1..self.kept).rev() {
            let from = numbered(&self.path, n);
            if from.exists() {
                let _ = std::fs::rename(&from, numbered(&self.path, n + 1));
            }
        }
        let _ = std::fs::rename(&self.path, numbered(&self.path, 1));
        if let Ok(fresh) = append(&self.path) {
            self.file = Some(fresh);
        }
        self.size = 0;
    }
}

/// `path` with `.n` after it (`edit.log.2`).
pub fn numbered(path: &Path, n: u32) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{n}"));
    PathBuf::from(name)
}

fn append(path: &Path) -> std::io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    private(path, 0o600);
    Ok(file)
}

/// The log names projects, people and what they said: private to this user.
#[cfg(unix)]
fn private(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn private(_path: &Path, _mode: u32) {}

#[derive(Default)]
struct Stat {
    count: u64,
    failed: u64,
    total_ms: f64,
    max_ms: f64,
    recent: VecDeque<f64>,
}

/// One operation's timings, for the report.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Timing {
    pub name: String,
    pub count: u64,
    pub failed: u64,
    pub total_ms: u64,
    pub median_ms: u64,
    pub max_ms: u64,
}

struct Log {
    file: Option<Rotating>,
    lines: VecDeque<Line>,
    timings: HashMap<String, Stat>,
}

static LOG: LazyLock<Mutex<Log>> = LazyLock::new(|| {
    Mutex::new(Log {
        file: None,
        lines: VecDeque::new(),
        timings: HashMap::new(),
    })
});

/// When this process started (`uptime`).
static STARTED: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Writes the log into `<home>/logs/edit.log` from now on (the last home opened wins), and says this build started.
pub fn open(home: &Path) {
    LazyLock::force(&STARTED);
    let path = home.join("logs").join("edit.log");
    match Rotating::open(&path, ROTATE_BYTES, ROTATE_KEPT) {
        Ok(file) => LOG.lock().file = Some(file),
        Err(error) => eprintln!("edit: can't write {}: {error}", path.display()),
    }
    info(
        "edit",
        &format!(
            "started {} ({} {})",
            crate::config::current_build(),
            os_name(),
            arch_name()
        ),
    );
}

/// The log file being written, once `open`ed.
pub fn log_path() -> Option<PathBuf> {
    LOG.lock()
        .file
        .as_ref()
        .map(|file| file.path().to_path_buf())
}

/// Rust's names for the OS and the architecture, as the reports say them.
pub fn os_name() -> &'static str {
    std::env::consts::OS
}

pub fn arch_name() -> &'static str {
    std::env::consts::ARCH
}

/// A moment as this computer's local time, to the millisecond (diag.ts `stamp`): `2026-10-22 21:23:05.123`.
pub fn stamp(at: u64) -> String {
    let millis = at % 1000;
    let seconds = libc::time_t::try_from(at / 1000).unwrap_or_default();
    #[cfg(unix)]
    {
        // SAFETY: localtime_r reads the time we own and fills the struct we own; zeroed is a valid tm.
        let mut local: libc::tm = unsafe { std::mem::zeroed() };
        if !unsafe { libc::localtime_r(&seconds, &mut local) }.is_null() {
            return format!(
                "{}-{:02}-{:02} {:02}:{:02}:{:02}.{millis:03}",
                local.tm_year + 1900,
                local.tm_mon + 1,
                local.tm_mday,
                local.tm_hour,
                local.tm_min,
                local.tm_sec
            );
        }
    }
    format!("{seconds}.{millis:03}")
}

/// This computer's time zone at `at`: minutes east of UTC.
pub fn zone_minutes(at: u64) -> i64 {
    #[cfg(unix)]
    {
        let seconds = libc::time_t::try_from(at / 1000).unwrap_or_default();
        // SAFETY: as in `stamp`.
        let mut local: libc::tm = unsafe { std::mem::zeroed() };
        if !unsafe { libc::localtime_r(&seconds, &mut local) }.is_null() {
            return local.tm_gmtoff as i64 / 60;
        }
    }
    let _ = at;
    0
}

/// Keep the formatting call at the log site and pass its allocation straight to
/// the ring buffer. Plain messages can continue to use the borrowed functions.
macro_rules! log_info {
    ($area:expr, $($args:tt)+) => {
        $crate::diag::emit("info", $area, format!($($args)+))
    };
}
macro_rules! log_warn {
    ($area:expr, $($args:tt)+) => {
        $crate::diag::emit("warn", $area, format!($($args)+))
    };
}
macro_rules! log_error {
    ($area:expr, $($args:tt)+) => {
        $crate::diag::emit("error", $area, format!($($args)+))
    };
}
/// For best-effort work only. Evaluate the operation once, and build its
/// diagnostic (including any expensive arguments) only on failure.
macro_rules! warn_on_err {
    ($area:expr, $result:expr, $($context:tt)+) => {
        if let Err(error) = $result {
            $crate::diag::warn!($area, "{}: {error}", format_args!($($context)+));
        }
    };
}
pub(crate) use {log_error as error, log_info as info, log_warn as warn, warn_on_err};

/// Writes a line: to the file, kept in memory, and to the terminal when it's a problem.
pub fn log(level: &'static str, area: &str, message: &str) {
    emit(level, area, message.to_owned());
}

pub(crate) fn emit(level: &'static str, area: &str, message: String) {
    let at = crate::files::now_ms();
    let message = if message.contains('@') {
        mask_emails(&message)
    } else {
        message
    };
    let shown = match level {
        "info" => "INFO",
        "warn" => "WARN",
        _ => "ERROR",
    };
    if level != "info" {
        eprintln!("{} edit: {area}: {message}", stamp(at));
    }
    let text = format!("{} {shown} [{area}] {message}\n", stamp(at));
    let mut log = LOG.lock();
    if let Some(file) = log.file.as_mut() {
        file.write(text.as_bytes());
    }
    log.lines.push_back(Line {
        at,
        level,
        area: area.to_owned(),
        message,
    });
    while log.lines.len() > KEPT {
        log.lines.pop_front();
    }
}

pub fn info(area: &str, message: &str) {
    log("info", area, message);
}

pub fn warn(area: &str, message: &str) {
    log("warn", area, message);
}

pub fn error(area: &str, message: &str) {
    log("error", area, message);
}

/// The last `count` lines, oldest first.
pub fn lines(count: usize) -> Vec<Line> {
    let log = LOG.lock();
    let skip = log.lines.len().saturating_sub(count);
    log.lines.iter().skip(skip).cloned().collect()
}

/// Records that `name` took `ms`, and logs it if it failed or was slow.
pub fn record(area: &str, name: &str, ms: f64, failure: Option<&str>) {
    keep(name, ms, failure.is_some());
    match failure {
        Some(failure) => error(
            area,
            &format!("{name} failed after {}: {failure}", human(ms)),
        ),
        None if ms >= SLOW_MS => info(area, &format!("{name} took {}", human(ms))),
        None => {}
    }
}

/// Records that `name` took `ms` for the report's table, with no line.
pub fn keep(name: &str, ms: f64, failed: bool) {
    let mut log = LOG.lock();
    let stat = log.timings.entry(name.to_owned()).or_default();
    stat.count += 1;
    stat.total_ms += ms;
    stat.max_ms = stat.max_ms.max(ms);
    if failed {
        stat.failed += 1;
    }
    if stat.recent.len() >= RECENT {
        stat.recent.pop_front();
    }
    stat.recent.push_back(ms);
}

/// Every operation timed so far, the most time spent first.
pub fn timings() -> Vec<Timing> {
    let log = LOG.lock();
    let mut out: Vec<Timing> = log
        .timings
        .iter()
        .map(|(name, stat)| {
            let mut recent: Vec<f64> = stat.recent.iter().copied().collect();
            recent.sort_by(f64::total_cmp);
            let median = recent.get(recent.len() / 2).copied().unwrap_or(0.0);
            Timing {
                name: name.clone(),
                count: stat.count,
                failed: stat.failed,
                total_ms: stat.total_ms.round() as u64,
                median_ms: median.round() as u64,
                max_ms: stat.max_ms.round() as u64,
            }
        })
        .collect();
    out.sort_by_key(|one| std::cmp::Reverse(one.total_ms));
    out
}

/// Times `work`, recording it under `name` (failed if it errs); the line names what it worked on.
pub fn time_on<T, E: std::fmt::Display>(
    area: &str,
    name: &str,
    subject: &str,
    work: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    let started = Instant::now();
    let result = work();
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    match &result {
        Ok(_) => record(area, name, ms, None),
        Err(error) => record(area, name, ms, Some(&format!("{subject}: {error}"))),
    }
    result
}

/// "850 ms", "12.4 s", "3 min 05 s".
pub fn human(ms: f64) -> String {
    edit_formats::time::elapsed(ms / 1000.0)
}

/// Milliseconds since the server started.
pub fn uptime() -> f64 {
    STARTED.elapsed().as_secs_f64() * 1000.0
}

crate::re!(EMAIL, r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}");

/// `text` with each email address masked (`someone@gmail.com` → `s***@gmail.com`): the domain stays whole, the
/// mailbox is the private part. A match always starts at the start of its run (leftmost), as Bun's lookbehind says.
pub fn mask_emails(text: &str) -> String {
    let Some(email) = EMAIL.as_ref() else {
        return text.to_owned();
    };
    if !text.contains('@') {
        return text.to_owned();
    }
    email
        .replace_all(text, |found: &regex::Captures<'_>| {
            let whole = found.get(0).map_or("", |one| one.as_str());
            let (local, domain) = whole.split_once('@').unwrap_or((whole, ""));
            if local.chars().any(|char| char.is_ascii_alphabetic()) {
                let first: String = local.chars().take(1).collect();
                format!("{first}***@{domain}")
            } else {
                whole.to_owned()
            }
        })
        .into_owned()
}

crate::re!(
    ASSET,
    r"^http://(?:127\.0\.0\.1|localhost):\d+/(assets/[\w.-]+\.js(?::\d+){0,2}\)?)$"
);

/// `text` with every URL replaced: presigned URLs are credentials, never shown or logged. The page's own built code
/// on this server stays, as `assets/<file>:<line>:<column>`.
pub fn scrub(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    loop {
        let at = ["https://", "http://"]
            .iter()
            .filter_map(|scheme| rest.find(scheme))
            .min();
        let Some(at) = at else {
            break;
        };
        let (before, tail) = rest.split_at(at);
        out.push_str(before);
        let end = tail
            .find(|char: char| char.is_whitespace() || "'\"<>".contains(char))
            .unwrap_or(tail.len());
        let (url, after) = tail.split_at(end);
        let asset = ASSET
            .as_ref()
            .and_then(|asset| asset.captures(url))
            .and_then(|found| found.get(1))
            .map(|one| one.as_str().to_owned());
        out.push_str(asset.as_deref().unwrap_or("<url>"));
        rest = after;
    }
    out.push_str(rest);
    mask_emails(&out)
}

crate::re!(ADDRESS, r"(?i)@ 0x[0-9a-f]+");
crate::re!(NUMBER, r"-?\d+");

/// A tool's error output short enough to keep: each message once, in order, at most `max` characters, and how many
/// lines were left out.
pub fn gist(text: &str, max: usize) -> String {
    let all: Vec<&str> = text
        .split('\n')
        .map(|line| line.trim_end_matches('\r').trim())
        .filter(|line| !line.is_empty())
        .collect();
    let mut seen = std::collections::HashSet::new();
    let mut kept: Vec<String> = Vec::new();
    let mut length = 0;
    for line in &all {
        let mut key = (*line).to_owned();
        if let Some(address) = ADDRESS.as_ref() {
            key = address.replace_all(&key, "@").into_owned();
        }
        if let Some(number) = NUMBER.as_ref() {
            key = number.replace_all(&key, "#").into_owned();
        }
        if !seen.insert(key) {
            continue;
        }
        let count = line.chars().count();
        if length + count > max {
            break;
        }
        kept.push((*line).to_owned());
        length += count + 2;
    }
    if kept.is_empty() {
        if let Some(first) = all.first() {
            kept.push(format!("{}…", first.chars().take(max).collect::<String>()));
        }
    }
    let left = all.len().saturating_sub(kept.len());
    let more = if left > 0 {
        format!(
            " (and {left} more line{})",
            if left == 1 { "" } else { "s" }
        )
    } else {
        String::new()
    };
    format!("{}{more}", kept.join("; "))
}

/// The engine's log and timings, into the server's: its timings of a project's stages under that project's job.
pub struct EngineSink;

impl edit_engine::log::Sink for EngineSink {
    fn log(&self, level: edit_engine::log::Level, area: &str, message: String) {
        log(
            match level.name() {
                "warn" => "warn",
                "error" => "error",
                _ => "info",
            },
            area,
            &scrub(&message),
        );
    }

    fn record(&self, area: &str, name: &str, took: Duration, failure: Option<&str>) {
        engine_timing(area, name, took, failure, None, None);
    }

    fn span(
        &self,
        area: &str,
        name: &str,
        subject: &str,
        took: Duration,
        failure: Option<&str>,
        attrs: Option<String>,
    ) {
        engine_timing(area, name, took, failure, Some(subject), attrs);
    }
}

/// A timing from the engine (diag.ts `nativeLog`): placed under the job that claims its project when one does (its
/// time then in that job's line, only the table keeps it), a chunk never a line of the table, else said as before.
fn engine_timing(
    area: &str,
    name: &str,
    took: Duration,
    failure: Option<&str>,
    subject: Option<&str>,
    attrs: Option<String>,
) {
    let ms = took.as_secs_f64() * 1000.0;
    let placed = subject.is_some_and(|subject| {
        crate::trace::from_engine_attrs(area, name, ms, failure, subject, attrs.as_deref())
    });
    let failure = failure.map(scrub);
    let chunk = name.ends_with(": chunk");
    if placed && failure.is_none() {
        if !chunk {
            keep(name, ms, false);
        }
        return;
    }
    if chunk && failure.is_none() {
        return;
    }
    record(area, name, ms, failure.as_deref());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_failed_work_builds_a_warning_and_the_result_can_be_kept() {
        let mut built = 0;
        let mut context = || {
            built += 1;
            "example"
        };
        let saved: Result<(), &str> = Ok(());
        warn_on_err!("save-test", saved, "writing {}", context());
        let failed: Result<(), &str> = Err("full");
        warn_on_err!("save-test", &failed, "writing {}", context());
        assert_eq!(built, 1);
        assert!(failed.is_err());
        assert!(lines(2048).iter().any(|line| line.area == "save-test"
            && line.level == "warn"
            && line.message == "writing example: full"));
    }

    #[test]
    fn emails_are_masked_and_urls_scrubbed() {
        assert_eq!(
            mask_emails("from someone@gmail.com and 123@4.example.org"),
            "from s***@gmail.com and 123@4.example.org"
        );
        assert_eq!(
            scrub("GET https://r2.example/key?X-Amz-Signature=abc failed"),
            "GET <url> failed"
        );
        assert_eq!(
            scrub("at http://127.0.0.1:7700/assets/index-1234.js:10:5"),
            "at assets/index-1234.js:10:5"
        );
        assert_eq!(human(850.0), "850 ms");
        assert_eq!(human(12_400.0), "12.4 s");
        assert_eq!(human(185_000.0), "3 min 05 s");
    }

    #[test]
    fn a_tools_output_is_cut_to_its_gist() {
        let text = "Invalid NAL unit size (1234 > 99)\nInvalid NAL unit size (5 > 7)\nerror @ 0x7fa: decode\nerror @ 0x8ab: decode\n";
        assert_eq!(
            gist(text, 600),
            "Invalid NAL unit size (1234 > 99); error @ 0x7fa: decode (and 2 more lines)"
        );
    }

    #[test]
    fn a_log_past_its_size_is_set_aside_and_only_so_many_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs").join("edit.log");
        let mut file = Rotating::open(&path, 100, 3).unwrap();
        for at in 0..20 {
            file.write(format!("{at:02} {}\n", "x".repeat(60)).as_bytes());
        }
        assert!(numbered(&path, 1).exists() && numbered(&path, 3).exists());
        assert!(!numbered(&path, 4).exists());
        // The newest set aside is .1, older ones further along.
        let one = std::fs::read_to_string(numbered(&path, 1)).unwrap();
        let three = std::fs::read_to_string(numbered(&path, 3)).unwrap();
        assert!(one > three);
    }
}
