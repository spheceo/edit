//! Script mode's long work on a script (script/jobs.ts): a build, a revision, a restore… runs in the background and
//! the page asks how it's going rather than holding a request open. Each job's state is kept beside its script
//! (`build.json`: `{running, stage, startedAt, finishedAt, report, costUsd, error}`), so one that finished while no
//! page watched still says how it went, and one the server closed on says so instead of vanishing.
//!
//! Script jobs save their restart data alongside the running status. Only the public
//! status is returned to clients. Stopping or finishing a job removes the restart data.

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
pub(super) const INTERRUPTED: &str =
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
    data: PathBuf,
    /// Whether its state is kept beside the script (`Jobs::behind` keeps none).
    kept: bool,
    status: Value,
    recovery: Option<Value>,
    title: String,
    stop: Arc<AtomicBool>,
    stopped: Arc<Notify>,
    ended: watch::Receiver<bool>,
    turn: Arc<Mutex<Turn>>,
}

impl Running {
    fn stop_now(&mut self, id: &str) -> Result<(), String> {
        if self.stop.swap(true, Ordering::AcqRel) {
            return Err("This job is already finishing.".to_owned());
        }
        // A restart before the task has unwound must not revive a cancelled job.
        let mut stopped = interrupted(&self.status);
        store::object(&mut stopped).insert("error".into(), json!(STOPPED));
        if self.kept {
            keep(&self.data, id, &stopped);
        }
        self.stopped.notify_waiters();
        store::object(&mut self.status).insert("stage".into(), json!("Stopping…"));
        Ok(())
    }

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
    // Serialize progress with stop and completion. A cancelled or stale
    // worker must never write a new running record over either one.
    pub(super) fn checkpoint(&self, edit: impl FnOnce(&mut Value)) {
        let mut jobs = self.jobs.lock();
        let Some(job) = jobs.get_mut(&self.id) else {
            return;
        };
        if !Arc::ptr_eq(&job.stop, &self.stop)
            || self.is_stopped()
            || job.status.get("running") != Some(&Value::Bool(true))
        {
            return;
        }
        let Some(recovery) = job.recovery.as_mut() else {
            return;
        };
        edit(recovery);
        let mut saved = job.status.clone();
        store::object(&mut saved).insert("resume".into(), recovery.clone());
        keep(&job.data, &self.id, &saved);
    }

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
        // Register before reading the flag so a simultaneous stop cannot be missed.
        let stopped = self.stopped.notified();
        self.check()?;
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
    pub(super) owner: std::sync::OnceLock<std::sync::Weak<crate::App>>,
    jobs: Arc<Mutex<HashMap<String, Running>>>,
    ended: Mutex<Vec<Ended>>,
    /// Work behind a script someone goes on working on (its footage coming back, archive.rs): nothing of it is kept in
    /// `build.json`, which is Claude's, and its end notifies nobody.
    behind: bool,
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
    if let Err(error) = write_atomic(&path, status.to_string().as_bytes()) {
        diag::warn("script", &format!("{id}: saving the script job: {error}"));
    }
}

fn interrupted(status: &Value) -> Value {
    let mut out = status.clone();
    let finished = status
        .get("finishedAt")
        .filter(|at| !at.is_null())
        .cloned()
        .unwrap_or_else(|| json!(now_ms()));
    let fields = store::object(&mut out);
    fields.remove("resume");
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
    /// Jobs that run behind a script rather than on it.
    pub fn behind() -> Self {
        Self {
            behind: true,
            ..Self::default()
        }
    }

    /// The latest job of a script, running or finished: this run's, else the one kept on disk.
    pub fn status(&self, data: &Path, id: &str) -> Option<Value> {
        if let Some(job) = self.jobs.lock().get(id) {
            return Some(job.shown());
        }
        let mut kept: Value =
            serde_json::from_str(&std::fs::read_to_string(file(data, id)?).ok()?).ok()?;
        if let Some(fields) = kept.as_object_mut() {
            fields.remove("resume");
        }
        if kept.get("running") != Some(&json!(true)) {
            return Some(kept);
        }
        Some(interrupted(&kept))
    }

    // A retired job cannot run safely on a new version. Keep its inputs
    // private with the stopped status, until the person's next request.
    pub(super) fn hold_legacy(&self, data: &Path, listed: &crate::jobs::Job, error: &str) {
        let id = &listed.project;
        let jobs = self.jobs.lock();
        if jobs.contains_key(id) {
            return;
        }
        let Some(path) = file(data, id) else { return };
        if let Ok(raw) = std::fs::read(&path) {
            let Ok(status) = serde_json::from_slice::<Value>(&raw) else {
                return;
            };
            if status.get("resume").is_some()
                || status
                    .get("startedAt")
                    .and_then(Value::as_u64)
                    .is_none_or(|at| at > listed.started_ms)
                || (status.get("running") != Some(&Value::Bool(true))
                    && store::text(&status, "error") != INTERRUPTED)
            {
                return;
            }
        }
        keep(
            data,
            id,
            &json!({"running":false,"stage":"Interrupted","startedAt":listed.started_ms,
            "finishedAt":now_ms(),"error":error,"resume":{"legacy":listed.args}}),
        );
    }

    /// A job that died with the server isn't still running: run at startup.
    pub fn mark_interrupted(&self, data: &Path, id: &str) {
        let jobs = self.jobs.lock();
        if jobs.contains_key(id) {
            return;
        }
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
        let mut all = self.jobs.lock();
        let Some(job) = all
            .get_mut(id)
            .filter(|job| job.status.get("running") == Some(&Value::Bool(true)))
        else {
            return Ok(());
        };
        job.stop_now(id)
    }

    /// Steering can finish saving its request after the job has changed.
    /// Only stop the job that was running when the user chose to steer.
    pub(crate) fn stop_current(
        &self,
        id: &str,
    ) -> impl FnOnce() -> Result<(), String> + Send + 'static {
        let jobs = self.jobs.clone();
        let target = jobs.lock().get(id).map(|j| j.stop.clone());
        let id = id.to_owned();
        move || {
            let mut all = jobs.lock();
            if let Some(job) = all.get_mut(&id).filter(|j| {
                target
                    .as_ref()
                    .is_some_and(|flag| Arc::ptr_eq(flag, &j.stop))
                    && j.status.get("running") == Some(&Value::Bool(true))
            }) {
                job.stop_now(&id)?;
            }
            Ok(())
        }
    }

    /// Wait for the current job to publish its final status before starting a queued build.
    pub(crate) async fn finished(&self, id: &str) {
        let ended = self.jobs.lock().get(id).map(|j| j.ended.clone());
        if let Some(mut ended) = ended {
            let _ = ended.wait_for(|done| *done).await;
        }
    }

    /// Stops script `id`'s job, if one runs, and waits up to `wait` for it to end: false when it hadn't by then.
    pub async fn stop_and_wait(&self, id: &str, wait: Duration) -> bool {
        let ended = {
            let mut all = self.jobs.lock();
            match all.get_mut(id) {
                Some(job) if job.status.get("running") == Some(&json!(true)) => {
                    let _ = job.stop_now(id);
                    job.ended.clone()
                }
                _ => return true,
            }
        };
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
        self.start_with_recovery(data, id, title, work, None, run)
    }

    /// Keep the request in the local running file only, never in a page's status.
    pub(crate) fn start_with_recovery<F, Fut>(
        &self,
        data: &Path,
        id: &str,
        title: &str,
        work: Work,
        recovery: Option<Value>,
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
            let mut saved = status.clone();
            if let Some(recovery) = &recovery {
                store::object(&mut saved).insert("resume".into(), recovery.clone());
            }
            if !self.behind {
                keep(data, id, &saved);
            }
            all.insert(
                id.to_owned(),
                Running {
                    data: data.to_path_buf(),
                    kept: !self.behind,
                    status: status.clone(),
                    recovery,
                    title: title.to_owned(),
                    stop: Arc::clone(&stop),
                    stopped: Arc::clone(&stopped),
                    ended,
                    turn: Arc::clone(&turn),
                },
            );
        }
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
        let owner = self.owner.get().cloned();
        let title = title.to_owned();
        let began = now_ms();
        tokio::spawn(async move {
            // On a task of its own, so work that panics ends as a failure rather than running for good.
            let outcome = tokio::spawn(future).await.unwrap_or_else(|error| {
                diag::error("script", &format!("{name}: the work broke: {error}"));
                Err("Edit hit a problem of its own while working on this. Try again.".to_owned())
            });
            let seconds = now_ms().saturating_sub(began) / 1000;
            let outcome = {
                let mut all = jobs.lock();
                let outcome = if stop.load(Ordering::Acquire) {
                    Err(STOPPED.to_owned())
                } else {
                    outcome
                };
                if let Some(job) = all.get_mut(&id) {
                    job.recovery = None;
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
                    // Commit the end before a queued job can replace its start record.
                    if job.kept {
                        keep(&data, &id, &job.status);
                    }
                }
                outcome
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
            if let Some(app) = owner.and_then(|owner| owner.upgrade()) {
                if let Some(notice) = completion(&id, &title, work.kind, began, &outcome) {
                    app.platform.window.notify(notice);
                }
            }
            for listener in listeners {
                listener(&id);
            }
            let _ = done.send(true);
        });
        Ok(status)
    }
}

fn completion(
    id: &str,
    title: &str,
    kind: &str,
    began: u64,
    outcome: &Outcome,
) -> Option<crate::window::Notice> {
    let done = match kind {
        "build" => "First draft is ready",
        "revise" => "Revision is done",
        "link" => "The footage is in",
        "review" => "Review notes are fixed",
        "reuse" => "Reused cases are in",
        "find" => "Clips are found",
        "learn" => "Feedback is learnt",
        _ => return None,
    };
    let (heading, detail) = match outcome {
        Err(error) if error == STOPPED => return None,
        Err(error) => ("Claude stopped on the script", error.as_str()),
        Ok((report, _)) if matches!(kind, "revise" | "link" | "review") => (done, report.as_str()),
        Ok(_) => (done, ""),
    };
    let asks = matches!((outcome, kind), (Ok(_), "revise" | "link" | "review"))
        .then(|| crate::window::notices::question(detail))
        .flatten();
    let heading = if asks.is_some() {
        "Claude has a question"
    } else {
        heading
    };
    let name = if title.is_empty() {
        "Untitled script"
    } else {
        title
    };
    let body = if let Some(asks) = asks {
        format!("{name}: {asks}")
    } else if detail.trim().is_empty() {
        name.to_owned()
    } else {
        format!("{name}: {}", crate::window::notices::line(detail))
    };
    Some(crate::window::Notice {
        key: format!("script:{id}:{began}"),
        title: heading.to_owned(),
        body,
        path: format!("/scripts/{id}"),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_person_started_jobs_tell_their_result() {
        let report = Ok(("**Two** cuts".to_owned(), 0.0));
        let tell = |kind, outcome: &Outcome| completion("a", "Story", kind, 42, outcome);
        assert!(tell("transcribe", &report).is_none());
        assert!(tell("build", &Err(STOPPED.to_owned())).is_none());
        assert_eq!(tell("revise", &report).unwrap().body, "Story: Two cuts");
        assert_eq!(tell("build", &report).unwrap().body, "Story");
    }

    use super::*;

    #[tokio::test]
    async fn late_steer_only_stops_the_script_job_it_saw() {
        let jobs = Jobs::behind();
        let home = tempfile::tempdir().unwrap();
        let start = || {
            jobs.start(home.path(), "abcd", "Demo", Work::restore(), |_| async {
                Ok(("done".to_owned(), 0.0))
            })
            .unwrap()
        };
        start();
        let stop = jobs.stop_current("abcd");
        jobs.finished("abcd").await;
        start();
        stop().unwrap();
        assert!(!jobs
            .jobs
            .lock()
            .get("abcd")
            .unwrap()
            .stop
            .load(Ordering::Acquire));
        jobs.finished("abcd").await;
    }

    #[tokio::test]
    async fn recovery_is_private_and_stop_discards_it_before_the_task_ends() {
        let home = tempfile::tempdir().unwrap();
        let data = home.path();
        let id = "abcd";
        std::fs::create_dir_all(store::script_dir(data, id).unwrap()).unwrap();
        let jobs = Jobs::default();
        let read = || {
            serde_json::from_slice::<Value>(&std::fs::read(file(data, id).unwrap()).unwrap())
                .unwrap()
        };
        let work = Work {
            kind: "revise",
            what: "testing".into(),
        };
        let (send, receive) = tokio::sync::oneshot::channel::<()>();
        let started = jobs
            .start_with_recovery(
                data,
                id,
                "Title",
                work,
                Some(json!({"request":"private"})),
                move |_| async move {
                    let _ = receive.await;
                    Ok(("done".to_owned(), 0.0))
                },
            )
            .unwrap();
        assert_eq!(read()["resume"]["request"], "private");
        assert!(started.get("resume").is_none());
        assert!(jobs.status(data, id).unwrap().get("resume").is_none());
        assert!(Jobs::default()
            .status(data, id)
            .unwrap()
            .get("resume")
            .is_none());
        jobs.stop(id).unwrap();
        assert_eq!(read()["error"], STOPPED);
        assert!(read().get("resume").is_none());
        let _ = send.send(());
        jobs.finished(id).await;
        assert_eq!(read()["error"], STOPPED);
    }
}
