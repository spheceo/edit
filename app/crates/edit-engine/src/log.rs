//! The engine's diagnostics: what it did, what went wrong and how long it
//! took, handed to the host's sink (the native addon's log callback, which
//! the server's `diag` writes). The engine never writes the log file itself.
//! Without a sink (tests, tools) problems go to stderr.

use std::fmt::Display;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }
}

/// Where the engine's lines and timings go.
pub trait Sink: Send + Sync {
    fn log(&self, level: Level, area: &str, message: String);
    /// `name` took `took` (failed, with why, when `failure` is set).
    fn record(&self, area: &str, name: &str, took: Duration, failure: Option<&str>);
    /// A timing of work on `subject` (a project's id), with small facts as JSON (`attrs`): the host puts it under that
    /// project's job in its timings (the server's trace.ts). A sink that keeps none records it as a plain timing.
    fn span(
        &self,
        area: &str,
        name: &str,
        subject: &str,
        took: Duration,
        failure: Option<&str>,
        attrs: Option<String>,
    ) {
        let _ = (subject, attrs);
        self.record(area, name, took, failure);
    }
}

static SINK: parking_lot::RwLock<Option<Arc<dyn Sink>>> = parking_lot::RwLock::new(None);

/// Sends everything from now on to `sink`, in place of any sink before it (a
/// process's later `init` is the one heard: Nov 22, the server's tests run
/// many files in one process, and an earlier file's silent sink kept every
/// engine line from a later file's log, failing export_ahead's Share test on
/// every Linux release check). Says whether there was none before.
pub fn use_sink(sink: Box<dyn Sink>) -> bool {
    SINK.write().replace(Arc::from(sink)).is_none()
}

/// The sink now, taken out of the lock before it's called (a sink that logs never waits on itself).
fn sink() -> Option<Arc<dyn Sink>> {
    SINK.read().clone()
}

pub fn log(level: Level, area: &str, message: impl Into<String>) {
    let message = message.into();
    match sink() {
        Some(sink) => sink.log(level, area, message),
        None if level != Level::Info => eprintln!("edit: {area}: {message}"),
        None => {}
    }
}

pub fn info(area: &str, message: impl Into<String>) {
    log(Level::Info, area, message);
}

pub fn warn(area: &str, message: impl Into<String>) {
    log(Level::Warn, area, message);
}

pub fn error(area: &str, message: impl Into<String>) {
    log(Level::Error, area, message);
}

/// Records that `name` took `took` (the host logs it if it failed or was slow).
pub fn record(area: &str, name: &str, took: Duration, failure: Option<&str>) {
    match sink() {
        Some(sink) => sink.record(area, name, took, failure),
        None => {
            if let Some(why) = failure {
                eprintln!("edit: {area}: {name} failed after {}: {why}", human(took));
            }
        }
    }
}

/// Records that `name`, work on `subject` (a project's id), took `took`, with
/// small number facts (frames, ms waited on decoding…): one stage of that
/// project's job in the host's timings.
pub fn span(
    area: &str,
    name: &str,
    subject: &str,
    took: Duration,
    failure: Option<&str>,
    attrs: &[(&str, f64)],
) {
    let attrs = (!attrs.is_empty()).then(|| {
        serde_json::Value::Object(
            attrs
                .iter()
                .map(|(name, value)| {
                    let rounded = (value * 10.0).round() / 10.0;
                    ((*name).to_owned(), serde_json::json!(rounded))
                })
                .collect(),
        )
        .to_string()
    });
    match sink() {
        Some(sink) => sink.span(area, name, subject, took, failure, attrs),
        None => {
            if let Some(why) = failure {
                eprintln!("edit: {area}: {name} failed after {}: {why}", human(took));
            }
        }
    }
}

/// Times `work`, recording it under `name` (failed if it returns an error);
/// the log line names what it worked on (a file, a project), and the host's
/// timings put it under that subject's job.
pub fn time_on<T, E: Display>(
    area: &str,
    name: &str,
    subject: &str,
    work: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    let started = Instant::now();
    let result = work();
    // A cancel is someone's stop (a newer edit replacing a playback render),
    // not a failure: timed, never logged as an error.
    let failure = result
        .as_ref()
        .err()
        .map(ToString::to_string)
        .filter(|error| error != "cancelled")
        .map(|error| format!("{subject}: {error}"));
    span(
        area,
        name,
        subject,
        started.elapsed(),
        failure.as_deref(),
        &[],
    );
    result
}

/// "850 ms", "12.4 s", "3 min 05 s".
pub fn human(took: Duration) -> String {
    let seconds = took.as_secs_f64();
    if seconds < 1.0 {
        format!("{:.0} ms", seconds * 1000.0)
    } else if seconds < 60.0 {
        format!("{seconds:.1} s")
    } else {
        let whole = seconds.round() as u64;
        format!("{} min {:02} s", whole / 60, whole % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_read_as_people_say_them() {
        assert_eq!(human(Duration::from_millis(850)), "850 ms");
        assert_eq!(human(Duration::from_millis(12_400)), "12.4 s");
        assert_eq!(human(Duration::from_secs(185)), "3 min 05 s");
    }

    #[test]
    fn a_later_sink_takes_the_place_of_the_first() {
        struct Kept(&'static str, Arc<parking_lot::Mutex<Vec<String>>>);
        impl Sink for Kept {
            fn log(&self, _: Level, _: &str, message: String) {
                if message.starts_with("sink test:") {
                    self.1.lock().push(format!("{}: {message}", self.0));
                }
            }
            fn record(&self, _: &str, _: &str, _: Duration, _: Option<&str>) {}
        }
        let heard = Arc::new(parking_lot::Mutex::new(Vec::new()));
        use_sink(Box::new(Kept("first", heard.clone())));
        info("test", "sink test: one");
        use_sink(Box::new(Kept("second", heard.clone())));
        info("test", "sink test: two");
        assert_eq!(
            *heard.lock(),
            ["first: sink test: one", "second: sink test: two"]
        );
    }
}
