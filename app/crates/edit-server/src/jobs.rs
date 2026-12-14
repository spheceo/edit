//! The one table of durable work, `<home>/jobs.json` (apps/server/src/jobs.ts):
//! a job is written down when it starts and as each step finishes, before
//! the next begins, so one still running when the server starts was cut
//! short and is started again from its last finished step. One that ends
//! well is crossed off (`end`), or kept `done` when what it did is shown;
//! one that fails is kept `failed` with its error and the build it failed
//! on. The file stays an array of plain objects, readable by hand, and is the
//! same file the Bun server keeps.
//!
//! Slice 1 has the table and its writes; the one resumer that starts cut-short
//! work again, the waits on a schedule and the 30-second beat come with the
//! kinds that need them (MIGRATION.md, Slice 2).

use std::collections::HashMap;
use std::path::PathBuf;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::files::{now_ms, read_state, write_atomic};

/// Done jobs and failed ones nothing retries are kept this long.
const KEEP_ENDED_MS: u64 = 30 * 24 * 3_600_000;
/// How long a crossed-off key is remembered (so a cancel or a wait can say how it ended).
const CROSSED_OFF_MS: u64 = 3_600_000;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Queued,
    Running,
    Waiting,
    Done,
    Failed,
    GivenUp,
}

/// One row (jobs.ts `Job`). Fields this server doesn't know yet are kept as they were read.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Job {
    /// One job per key: kind, project and what in it.
    pub key: String,
    pub kind: String,
    pub project: String,
    #[serde(default)]
    pub args: Map<String, Value>,
    pub state: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    #[serde(default)]
    pub attempts: u64,
    #[serde(default)]
    pub started_ms: u64,
    #[serde(default)]
    pub updated_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

impl Job {
    /// Still to do (not done, failed or given up).
    pub fn live(&self) -> bool {
        matches!(self.state, State::Queued | State::Running | State::Waiting)
    }
}

pub fn key_of(kind: &str, project: &str, part: &str) -> String {
    if part.is_empty() {
        format!("{kind}:{project}")
    } else {
        format!("{kind}:{project}:{part}")
    }
}

pub struct Jobs {
    file: PathBuf,
    /// Held for every read-change-write of the table.
    table: Mutex<()>,
    /// Keys crossed off lately: when, and whether a cancel was why.
    crossed_off: Mutex<HashMap<String, (u64, bool)>>,
    cancelling: Mutex<Vec<String>>,
}

impl Jobs {
    pub fn new(home: &std::path::Path) -> Self {
        Self {
            file: home.join("jobs.json"),
            table: Mutex::new(()),
            crossed_off: Mutex::new(HashMap::new()),
            cancelling: Mutex::new(Vec::new()),
        }
    }

    fn read(&self) -> Vec<Job> {
        match read_state(&self.file) {
            Ok(Some(Value::Array(rows))) => rows
                .into_iter()
                .filter_map(|row| serde_json::from_value(row).ok())
                .collect(),
            Ok(_) => Vec::new(),
            Err(error) => {
                crate::diag::warn("jobs", &error);
                Vec::new()
            }
        }
    }

    fn write(&self, jobs: &[Job]) {
        let now = now_ms();
        // Failed exports and shares stay until they're done again; other ended jobs go after a while.
        let kept: Vec<&Job> = jobs
            .iter()
            .filter(|job| {
                job.live()
                    || job.state == State::GivenUp
                    || (job.state == State::Failed && (job.kind == "export" || job.kind == "share"))
                    || now.saturating_sub(job.updated_ms) < KEEP_ENDED_MS
            })
            .collect();
        let mut text = Vec::new();
        let mut writer = serde_json::Serializer::with_formatter(
            &mut text,
            serde_json::ser::PrettyFormatter::with_indent(b" "),
        );
        if let Err(error) = kept.serialize(&mut writer) {
            crate::diag::warn("jobs", &format!("couldn't note the running jobs: {error}"));
            return;
        }
        if let Err(error) = write_atomic(&self.file, &text) {
            crate::diag::warn("jobs", &format!("couldn't note the running jobs: {error}"));
        }
    }

    /// Reads the table, changes it, and writes it back when `edit` says so.
    fn change<T>(&self, edit: impl FnOnce(&mut Vec<Job>) -> (bool, T)) -> T {
        let _held = self.table.lock();
        let mut jobs = self.read();
        let (changed, value) = edit(&mut jobs);
        if changed {
            self.write(&jobs);
        }
        value
    }

    /// Every row, as the table has it now.
    pub fn list(&self) -> Vec<Job> {
        let _held = self.table.lock();
        self.read()
    }

    pub fn get(&self, key: &str) -> Option<Job> {
        self.list().into_iter().find(|job| job.key == key)
    }

    /// Notes a job as running; returns its key. One already listed is replaced in place: a live one keeps its count.
    pub fn begin(
        &self,
        kind: &str,
        project: &str,
        args: Map<String, Value>,
        part: &str,
        step: Option<&str>,
    ) -> String {
        let key = key_of(kind, project, part);
        self.change(|jobs| {
            let now = now_ms();
            let at = jobs.iter().position(|job| job.key == key);
            let listed = at.and_then(|at| jobs.get(at)).filter(|job| job.live());
            let job = Job {
                key: key.clone(),
                kind: kind.to_owned(),
                project: project.to_owned(),
                args,
                state: State::Running,
                step: step.map(str::to_owned),
                attempts: listed.map_or(0, |job| job.attempts),
                started_ms: listed.map_or(now, |job| job.started_ms),
                updated_ms: now,
                error: None,
                build: None,
                rest: Map::new(),
            };
            match at.and_then(|at| jobs.get_mut(at)) {
                Some(slot) => *slot = job,
                None => jobs.push(job),
            }
            (true, ())
        });
        key
    }

    /// One step finished and the next begins: its `step` and what it made (`args`, merged) written first.
    pub fn step(&self, key: &str, step: &str, args: Map<String, Value>) {
        self.change(|jobs| {
            let Some(job) = jobs.iter_mut().find(|job| job.key == key) else {
                return (false, ());
            };
            job.step = Some(step.to_owned());
            job.state = State::Running;
            for waited in ["retry_at", "until", "why"] {
                job.rest.remove(waited);
            }
            job.args.extend(args);
            job.updated_ms = now_ms();
            (true, ())
        });
    }

    /// A job ends and is kept: done (what it did is shown) or failed (its error and build kept).
    pub fn settle(&self, key: &str, state: State, error: Option<&str>, build: Option<&str>) {
        self.change(|jobs| {
            let Some(job) = jobs.iter_mut().find(|job| job.key == key) else {
                return (false, ());
            };
            job.state = state;
            job.error = error.map(str::to_owned);
            job.build = build.map(str::to_owned);
            job.updated_ms = now_ms();
            (true, ())
        });
    }

    /// `key` is being cancelled: its crossing off is said as a cancel.
    pub fn cancelled(&self, key: &str) {
        self.cancelling.lock().push(key.to_owned());
    }

    /// Crosses a job off: it ended (done with nothing to show, or cancelled).
    pub fn end(&self, key: &str) {
        let now = now_ms();
        let cancelled = {
            let mut cancelling = self.cancelling.lock();
            let was = cancelling.iter().any(|one| one == key);
            cancelling.retain(|one| one != key);
            was
        };
        {
            let mut crossed = self.crossed_off.lock();
            crossed.retain(|_, (at, _)| now.saturating_sub(*at) < CROSSED_OFF_MS);
            crossed.insert(key.to_owned(), (now, cancelled));
        }
        self.change(|jobs| {
            let before = jobs.len();
            jobs.retain(|job| job.key != key);
            (jobs.len() != before, ())
        });
    }

    /// Whether `key` was crossed off within the hour.
    pub fn crossed_off_recently(&self, key: &str) -> bool {
        self.crossed_off
            .lock()
            .get(key)
            .is_some_and(|(at, _)| now_ms().saturating_sub(*at) < CROSSED_OFF_MS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_is_written_as_it_goes_and_crossed_off_when_done() {
        let home = tempfile::tempdir().unwrap();
        let jobs = Jobs::new(home.path());
        let key = jobs.begin("export", "p1", Map::new(), "", Some("exporting"));
        assert_eq!(key, "export:p1");
        let mut made = Map::new();
        made.insert("chunks".to_owned(), Value::from(3));
        jobs.step(&key, "joining", made);
        let row = jobs.get(&key).unwrap();
        assert_eq!(row.step.as_deref(), Some("joining"));
        assert_eq!(row.args["chunks"], 3);
        // The file is readable by hand: an array of plain objects.
        let text = std::fs::read_to_string(home.path().join("jobs.json")).unwrap();
        assert!(text.starts_with("[\n {"));
        jobs.end(&key);
        assert!(jobs.get(&key).is_none());
        assert!(jobs.crossed_off_recently(&key));
    }

    #[test]
    fn fields_it_doesnt_know_are_kept() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("jobs.json"),
            r#"[{"key":"watch:p1","kind":"watch","project":"p1","args":{},"state":"waiting","attempts":2,"started_ms":1,"updated_ms":2,"retry_at":99,"until":"person"}]"#,
        )
        .unwrap();
        let jobs = Jobs::new(home.path());
        jobs.settle("watch:p1", State::Failed, Some("the network"), Some("dev"));
        let row = jobs.get("watch:p1").unwrap();
        assert_eq!(row.rest["retry_at"], 99);
        assert_eq!(row.rest["until"], "person");
        assert_eq!(row.attempts, 2);
        // Getting further, it's no longer waiting on anything.
        jobs.step("watch:p1", "watching", Map::new());
        let row = jobs.get("watch:p1").unwrap();
        assert!(!row.rest.contains_key("retry_at") && !row.rest.contains_key("until"));
        assert_eq!(row.state, State::Running);
    }
}
