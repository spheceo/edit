//! The server's log (apps/server/src/diag.ts, cut to what Slice 1 needs):
//! lines to stderr and, once a home is opened, to `<home>/logs/edit.log`,
//! with the last lines kept in memory for `/api/logs`. The engine's own lines
//! and timings come here too (`EngineSink`).

use std::collections::VecDeque;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use parking_lot::Mutex;
use serde::Serialize;

/// Lines kept in memory.
const KEPT: usize = 2000;

#[derive(Clone, Serialize)]
pub struct Line {
    pub at: u64,
    pub level: &'static str,
    pub area: String,
    pub message: String,
}

struct Log {
    file: Option<File>,
    lines: VecDeque<Line>,
}

static LOG: Mutex<Log> = Mutex::new(Log {
    file: None,
    lines: VecDeque::new(),
});

/// Writes the log into `<home>/logs/edit.log` from now on (the last home opened wins).
pub fn open(home: &Path) {
    let dir = home.join("logs");
    let opened = std::fs::create_dir_all(&dir).and_then(|()| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("edit.log"))
    });
    match opened {
        Ok(file) => LOG.lock().file = Some(file),
        Err(error) => eprintln!("edit: can't write the log in {}: {error}", dir.display()),
    }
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

fn line(level: &'static str, area: &str, message: &str) {
    let at = crate::files::now_ms();
    // As the Bun server writes it, so `edit logs` and the shipped logs read either.
    let shown = match level {
        "info" => "INFO",
        "warn" => "WARN",
        _ => "ERROR",
    };
    let text = format!("{} {shown} [{area}] {message}\n", stamp(at));
    eprint!("{text}");
    let mut log = LOG.lock();
    if let Some(file) = log.file.as_mut() {
        let _ = file.write_all(text.as_bytes());
    }
    log.lines.push_back(Line {
        at,
        level,
        area: area.to_owned(),
        message: message.to_owned(),
    });
    while log.lines.len() > KEPT {
        log.lines.pop_front();
    }
}

pub fn info(area: &str, message: &str) {
    line("info", area, message);
}

pub fn warn(area: &str, message: &str) {
    line("warn", area, message);
}

pub fn error(area: &str, message: &str) {
    line("error", area, message);
}

/// The last `count` lines, oldest first.
pub fn lines(count: usize) -> Vec<Line> {
    let log = LOG.lock();
    let skip = log.lines.len().saturating_sub(count);
    log.lines.iter().skip(skip).cloned().collect()
}

/// The engine's log and timings, into the server's.
pub struct EngineSink;

impl edit_engine::log::Sink for EngineSink {
    fn log(&self, level: edit_engine::log::Level, area: &str, message: String) {
        line(
            match level.name() {
                "warn" => "warn",
                "error" => "error",
                _ => "info",
            },
            area,
            &message,
        );
    }

    fn record(&self, area: &str, name: &str, took: Duration, failure: Option<&str>) {
        if let Some(failure) = failure {
            warn(
                area,
                &format!("{name} failed after {} ms: {failure}", took.as_millis()),
            );
        }
    }

    fn span(
        &self,
        area: &str,
        name: &str,
        _subject: &str,
        took: Duration,
        failure: Option<&str>,
        _attrs: Option<String>,
    ) {
        self.record(area, name, took, failure);
    }
}
