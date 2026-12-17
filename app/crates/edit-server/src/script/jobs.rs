//! Script mode's long work on a script (script/jobs.ts): a build, a revision, a restore… runs in the background and
//! the page asks how it's going rather than holding a request open. Each job's state is kept beside its script
//! (`build.json`: `{running, stage, startedAt, finishedAt, report, costUsd, error}`), so one that finished while no
//! page watched still says how it went, and one the server closed on says so instead of vanishing.
//!
//! The script agent's turns (Slice 7b) start their work here with `start`, and hear each end with `on_ended`; carrying
//! a job on after a restart (work.ts) is theirs to add on top of `mark_interrupted`.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::sync::{watch, Notify};

use super::live::Turn;
use super::{chat, store};
use crate::diag;
use crate::files::{now_ms, write_atomic};

pub const STOPPED: &str = "Stopped by you. Completed work is saved.";
const INTERRUPTED: &str =
    "Edit closed while Claude was working on this script, so it stopped. What it saved is kept; start it again.";

/// What a job does: its kind (the first stage it shows) and what the log says it's doing.
#[derive(Clone, Debug)]
pub struct Work {
    pub kind: &'static str,
    pub what: String,
}

impl Work {
    pub fn restore() -> Self {
        Self {
            kind: "restore",
            what: "bringing the footage back".to_owned(),
        }
    }

    pub fn transcribe() -> Self {
        Self {
            kind: "transcribe",
            what: "completing transcription".to_owned(),
        }
    }

    fn first_stage(&self) -> &'static str {
        match self.kind {
            "build" => "Starting",
            "revise" => "Editing the script",
            "link" => "Adding the footage",
            "hunt" => "Reading the ask",
            "style" => "Reading the references",
            "reuse" => "Bringing in the reused cases",
            "find" => "Finding clips",
            "learn" => "Learning from the feedback",
            "review" => "Fixing review notes",
            "restore" => "Bringing the footage back",
            "speakers" => "Checking speakers",
            "exact" => "Hearing the chosen footage exactly",
            "transcribe" => "Completing transcription",
            _ => "Starting",
        }
    }
}

/// A job's outcome: its report and what it cost at API prices, or why it stopped.
pub type Outcome = Result<(String, f64), String>;

struct Running {
    status: Value,
    title: String,
    stop: Arc<AtomicBool>,
    stopped: Arc<Notify>,
    ended: watch::Receiver<bool>,
    turn: Arc<Mutex<Turn>>,
}

impl Running {
    /// Its state, with what Claude is doing while it runs (live.rs).
    fn shown(&self) -> Value {
        let mut status = self.status.clone();
        if status.get("running") == Some(&json!(true)) {
            store::object(&mut status).insert("turn".to_owned(), self.turn.lock().shown());
        }
        status
    }
}

/// What a job's work is handed: its stop and a way to say what it's doing.
#[derive(Clone)]
pub struct Job {
    pub id: String,
    stop: Arc<AtomicBool>,
    stopped: Arc<Notify>,
    jobs: Arc<Mutex<HashMap<String, Running>>>,
    turn: Arc<Mutex<Turn>>,
}

impl Job {
    /// What Claude says and the tools it runs, for the chat's live turn.
    pub fn hear(&self, message: &Value) {
        self.turn.lock().hear(message);
    }

    /// Claude's answer said in the chat at `dir`, with the tools it ran and how long it worked.
    pub fn say(&self, dir: &Path, text: &str, cost: Option<f64>, failed: bool) {
        let mut turn = chat::turn("editor", text, cost, failed, &[]);
        store::object(&mut turn).extend(self.turn.lock().worked(failed));
        chat::add(dir, turn);
    }

    /// Says what the job is doing (a new step goes in the log too; a percentage ticking over doesn't).
    pub fn stage(&self, text: &str) {
        stage_in(&self.jobs, &self.id, text);
    }

    pub fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /// Errs when the job was stopped.
    pub fn check(&self) -> Result<(), String> {
        if self.is_stopped() {
            Err(STOPPED.to_owned())
        } else {
            Ok(())
        }
    }

    /// Waits, ending early (with the stop) when the job is stopped.
    pub async fn wait(&self, ms: u64) -> Result<(), String> {
        self.check()?;
        let stopped = self.stopped.notified();
        tokio::select! {
            () = tokio::time::sleep(Duration::from_millis(ms)) => {}
            () = stopped => {}
        }
        self.check()
    }

    /// Ends once the job is stopped.
    pub async fn until_stopped(&self) {
        while self.wait(1_000).await.is_ok() {}
    }

    /// What it says it's doing now.
    pub fn stage_now(&self) -> Option<String> {
        self.jobs
            .lock()
            .get(&self.id)
            .and_then(|job| job.status.get("stage"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    /// The flag a transfer checks to stop.
    pub fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }
}

type Ended = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Default)]
pub struct Jobs {
    jobs: Arc<Mutex<HashMap<String, Running>>>,
    ended: Mutex<Vec<Ended>>,
}

fn file(data: &Path, id: &str) -> Option<PathBuf> {
    store::script_dir(data, id)
        .ok()
        .map(|dir| dir.join("build.json"))
}

fn keep(data: &Path, id: &str, status: &Value) {
    let Some(path) = file(data, id) else {
        return;
    };
    if !path.parent().is_some_and(Path::is_dir) {
        return;
    }
    let _ = write_atomic(&path, status.to_string().as_bytes());
}

fn interrupted(status: &Value) -> Value {
    let mut out = status.clone();
    let finished = status
        .get("finishedAt")
        .filter(|at| !at.is_null())
        .cloned()
        .unwrap_or_else(|| json!(now_ms()));
    let fields = store::object(&mut out);
    fields.insert("running".to_owned(), json!(false));
    fields.insert("finishedAt".to_owned(), finished);
    fields.insert("error".to_owned(), json!(INTERRUPTED));
    out
}

fn stage_in(jobs: &Mutex<HashMap<String, Running>>, id: &str, text: &str) {
    let mut all = jobs.lock();
    let Some(job) = all.get_mut(id) else {
        return;
    };
    if job.status.get("running") != Some(&json!(true)) {
        return;
    }
    let fresh =
        job.status.get("stage").and_then(Value::as_str) != Some(text) && !text.contains('%');
    store::object(&mut job.status).insert("stage".to_owned(), json!(text));
    if fresh {
        diag::info(
            "script",
            &format!("{}: {text}", super::cloud::named(id, &job.title)),
        );
    }
}

impl Jobs {
    /// The latest job of a script, running or finished: this run's, else the one kept on disk.
    pub fn status(&self, data: &Path, id: &str) -> Option<Value> {
        if let Some(job) = self.jobs.lock().get(id) {
            return Some(job.shown());
        }
        let kept: Value =
            serde_json::from_str(&std::fs::read_to_string(file(data, id)?).ok()?).ok()?;
        if kept.get("running") != Some(&json!(true)) {
            return Some(kept);
        }
        Some(interrupted(&kept))
    }

    /// A job that died with the server isn't still running: run at startup.
    pub fn mark_interrupted(&self, data: &Path, id: &str) {
        let Some(path) = file(data, id) else {
            return;
        };
        let Ok(kept) = std::fs::read_to_string(&path)
            .map_err(|_| ())
            .and_then(|text| serde_json::from_str::<Value>(&text).map_err(|_| ()))
        else {
            return;
        };
        if kept.get("running") == Some(&json!(true)) {
            keep(data, id, &interrupted(&kept));
        }
    }

    /// Claude (or a restore) works on the script now.
    pub fn running(&self, id: &str) -> bool {
        self.jobs
            .lock()
            .get(id)
            .is_some_and(|job| job.status.get("running") == Some(&json!(true)))
    }

    /// The jobs running now: each script's id, title and status.
    pub fn running_list(&self) -> Vec<(String, String, Value)> {
        self.jobs
            .lock()
            .iter()
            .filter(|(_, job)| job.status.get("running") == Some(&json!(true)))
            .map(|(id, job)| (id.clone(), job.title.clone(), job.status.clone()))
            .collect()
    }

    pub fn stage(&self, id: &str, text: &str) {
        stage_in(&self.jobs, id, text);
    }

    /// Stops a script's job: an error when it's already finishing.
    pub fn stop(&self, id: &str) -> Result<(), String> {
        if !self.running(id) {
            return Ok(());
        }
        let (stop, stopped) = {
            let all = self.jobs.lock();
            let Some(job) = all.get(id) else {
                return Ok(());
            };
            (Arc::clone(&job.stop), Arc::clone(&job.stopped))
        };
        if stop.swap(true, Ordering::AcqRel) {
            return Err("This job is already finishing.".to_owned());
        }
        stopped.notify_waiters();
        self.stage(id, "Stopping…");
        Ok(())
    }

    /// Wait for the current job to publish its final status before starting a queued build.
    pub(super) async fn finished(&self, id: &str) {
        let ended = self.jobs.lock().get(id).map(|j| j.ended.clone());
        if let Some(mut ended) = ended {
            let _ = ended.wait_for(|done| *done).await;
        }
    }

    /// Stops script `id`'s job, if one runs, and waits up to `wait` for it to end: false when it hadn't by then.
    pub async fn stop_and_wait(&self, id: &str, wait: Duration) -> bool {
        let ended = {
            let all = self.jobs.lock();
            match all.get(id) {
                Some(job) if job.status.get("running") == Some(&json!(true)) => {
                    job.stop.store(true, Ordering::Release);
                    job.stopped.notify_waiters();
                    job.ended.clone()
                }
                _ => return true,
            }
        };
        self.stage(id, "Stopping…");
        let ending = async move {
            let mut ended = ended;
            let done = ended.wait_for(|done| *done).await.is_ok();
            done
        };
        tokio::time::timeout(wait, ending).await.unwrap_or(false)
    }

    /// Who hears a job end, done or not.
    pub fn on_ended(&self, listener: impl Fn(&str) + Send + Sync + 'static) {
        self.ended.lock().push(Arc::new(listener));
    }

    /// Starts `work` on a script in the background: refused while one runs. `run` does it; its report and cost are
    /// kept as the job's outcome.
    pub fn start<F, Fut>(
        &self,
        data: &Path,
        id: &str,
        title: &str,
        work: Work,
        run: F,
    ) -> Result<Value, String>
    where
        F: FnOnce(Job) -> Fut,
        Fut: Future<Output = Outcome> + Send + 'static,
    {
        let status = json!({"running": true, "stage": work.first_stage(), "startedAt": now_ms(), "finishedAt": null, "report": null, "costUsd": null, "error": null});
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(Notify::new());
        let (done, ended) = watch::channel(false);
        let turn = Arc::new(Mutex::new(Turn::begin()));
        {
            let mut all = self.jobs.lock();
            if all
                .get(id)
                .is_some_and(|job| job.status.get("running") == Some(&json!(true)))
            {
                return Err("Claude is already writing this script.".to_owned());
            }
            all.insert(
                id.to_owned(),
                Running {
                    status: status.clone(),
                    title: title.to_owned(),
                    stop: Arc::clone(&stop),
                    stopped: Arc::clone(&stopped),
                    ended,
                    turn: Arc::clone(&turn),
                },
            );
        }
        keep(data, id, &status);
        let name = super::cloud::named(id, title);
        diag::info("script", &format!("{name}: started: {}", work.what));
        let job = Job {
            id: id.to_owned(),
            stop: Arc::clone(&stop),
            stopped,
            jobs: Arc::clone(&self.jobs),
            turn,
        };
        let future = run(job);
        let jobs = Arc::clone(&self.jobs);
        let listeners: Vec<Ended> = self.ended.lock().clone();
        let (data, id) = (data.to_path_buf(), id.to_owned());
        let began = now_ms();
        tokio::spawn(async move {
            // On a task of its own, so work that panics ends as a failure rather than running for good.
            let outcome = tokio::spawn(future).await.unwrap_or_else(|error| {
                diag::error("script", &format!("{name}: the work broke: {error}"));
                Err("Edit hit a problem of its own while working on this. Try again.".to_owned())
            });
            let seconds = now_ms().saturating_sub(began) / 1000;
            let outcome = match outcome {
                Ok(done) if !stop.load(Ordering::Acquire) => Ok(done),
                Ok(_) => Err(STOPPED.to_owned()),
                Err(_) if stop.load(Ordering::Acquire) => Err(STOPPED.to_owned()),
                Err(error) => Err(error),
            };
            let finished = {
                let mut all = jobs.lock();
                all.get_mut(&id).map(|job| {
                    let fields = store::object(&mut job.status);
                    match &outcome {
                        Ok((report, cost)) => {
                            fields.insert("report".to_owned(), json!(report));
                            fields.insert("costUsd".to_owned(), json!(cost));
                        }
                        Err(error) => {
                            fields.insert("error".to_owned(), json!(error));
                        }
                    }
                    fields.insert("running".to_owned(), json!(false));
                    fields.insert("finishedAt".to_owned(), json!(now_ms()));
                    job.status.clone()
                })
            };
            match &outcome {
                Ok((report, cost)) => diag::info(
                    "script",
                    &format!(
                        "{name}: done in {seconds} s ({}; ${cost:.2} at API prices): {}",
                        work.what,
                        report
                            .lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(200)
                            .collect::<String>()
                    ),
                ),
                Err(error) => diag::error(
                    "script",
                    &format!("{name}: stopped after {seconds} s ({}): {error}", work.what),
                ),
            }
            if let Some(status) = finished {
                keep(&data, &id, &status);
            }
            for listener in listeners {
                listener(&id);
            }
            let _ = done.send(true);
        });
        Ok(status)
    }
}
