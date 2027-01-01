//! Script mode's long work on a script (script/jobs.ts): a build, a revision, a restore… runs in the background and
//! the page asks how it's going rather than holding a request open. Each job's state is kept beside its script
//! (`build.json`: `{running, stage, startedAt, finishedAt, report, costUsd, error}`), so one that finished while no
//! page watched still says how it went, and one the server closed on says so instead of vanishing.
//!
//! Script jobs save their restart data alongside the running status. Only the public
//! status is returned to clients. Stopping or finishing a job removes the restart data.

use crate::fields::{Fields as _, WriteFields as _};
use crate::stop::{By, Stop};
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::sync::watch;

use super::live::Turn;
use super::{chat, store};
use crate::diag;
use crate::files::{now_ms, write_compact_json};

pub const STOPPED: &str = "Stopped by you. Completed work is saved.";

/// `STOPPED`, saying who it was.
pub(super) fn stopped_by(by: &By) -> String {
    format!("{} Completed work is saved.", by.words())
}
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
    stop: Stop,
    /// What its chat says when it's stopped: who it was.
    stopped: String,
    ended: watch::Receiver<bool>,
    turn: Arc<Mutex<Turn>>,
}

impl Running {
    fn stop_now(&mut self, id: &str) -> Result<(), String> {
        if self.stop.stopped() {
            return Err("This job is already finishing.".to_owned());
        }
        self.stop.stop();
        // A restart before the task has unwound must not revive a cancelled job.
        let mut stopped = interrupted(&self.status);
        store::object(&mut stopped).put("error", json!(self.stopped));
        if self.kept {
            keep(&self.data, id, &stopped);
        }
        store::object(&mut self.status).put("stage", "Stopping…");
        Ok(())
    }

    /// Its state, with what Claude is doing while it runs (live.rs).
    fn shown(&self) -> Value {
        let mut status = self.status.clone();
        if status.is_true("running") {
            store::object(&mut status).insert("turn".to_owned(), self.turn.lock().shown());
        }
        status
    }
}

/// What a job's work is handed: its stop and a way to say what it's doing.
#[derive(Clone)]
pub struct Job {
    pub id: String,
    stop: Stop,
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
        if !job.stop.same(&self.stop) || self.is_stopped() || !job.status.is_true("running") {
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
        self.stop.stopped()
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
        self.stop.rest(ms).await.map_err(|_| STOPPED.to_owned())
    }

    /// Ends once the job is stopped.
    pub async fn until_stopped(&self) {
        self.stop.wait().await;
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
        self.stop.flag()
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
    if let Err(error) = write_compact_json(&path, status) {
        diag::warn!("script", "{id}: saving the script job: {error}");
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
    fields.put("running", false);
    fields.insert("finishedAt".to_owned(), finished);
    fields.put("error", json!(INTERRUPTED));
    out
}

fn stage_in(jobs: &Mutex<HashMap<String, Running>>, id: &str, text: &str) {
    let mut all = jobs.lock();
    let Some(job) = all.get_mut(id) else {
        return;
    };
    if !job.status.is_true("running") {
        return;
    }
    let fresh = job.status.string("stage") != Some(text) && !text.contains('%');
    store::object(&mut job.status).put("stage", json!(text));
    if fresh {
        diag::info!("script", "{}: {text}", super::cloud::named(id, &job.title));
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
        if !kept.is_true("running") {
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
                    .unsigned("startedAt")
                    .is_none_or(|at| at > listed.started_ms)
                || (!status.is_true("running") && status.text("error") != INTERRUPTED)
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
        if kept.is_true("running") {
            keep(data, id, &interrupted(&kept));
        }
    }

    /// Claude (or a restore) works on the script now.
    pub fn running(&self, id: &str) -> bool {
        self.jobs
            .lock()
            .get(id)
            .is_some_and(|job| job.status.is_true("running"))
    }

    /// Bind a requested review to this run. A later revision, even one that
    /// also succeeded, needs its own request.
    pub(super) fn writing(&self, id: &str) -> Option<watch::Receiver<bool>> {
        self.jobs
            .lock()
            .get(id)
            .filter(|j| j.status.is_true("running"))
            .map(|j| j.ended.clone())
    }

    pub(super) fn ready_to_share(&self, id: &str, ended: &watch::Receiver<bool>) -> bool {
        self.jobs.lock().get(id).is_some_and(|job| {
            job.ended.same_channel(ended)
                && !job.stop.stopped()
                && job
                    .status
                    .string("report")
                    .is_some_and(|report| crate::window::notices::question(report).is_none())
        })
    }

    /// The jobs running now: each script's id, title and status.
    pub fn running_list(&self) -> Vec<(String, String, Value)> {
        self.jobs
            .lock()
            .iter()
            .filter(|(_, job)| job.status.is_true("running"))
            .map(|(id, job)| (id.clone(), job.title.clone(), job.status.clone()))
            .collect()
    }

    pub fn stage(&self, id: &str, text: &str) {
        stage_in(&self.jobs, id, text);
    }

    /// Stops a script's job: an error when it's already finishing.
    pub fn stop(&self, id: &str, by: &By) -> Result<(), String> {
        let mut all = self.jobs.lock();
        let Some(job) = all.get_mut(id).filter(|job| job.status.is_true("running")) else {
            return Ok(());
        };
        if !job.stop.stopped() {
            job.stopped = stopped_by(by);
        }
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
                target.as_ref().is_some_and(|flag| flag.same(&j.stop))
                    && j.status.is_true("running")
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
                Some(job) if job.status.is_true("running") => {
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
        let stop = Stop::default();
        let (done, ended) = watch::channel(false);
        let turn = Arc::new(Mutex::new(Turn::begin()));
        {
            let mut all = self.jobs.lock();
            if all.get(id).is_some_and(|job| job.status.is_true("running")) {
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
                    stop: stop.clone(),
                    stopped: STOPPED.to_owned(),
                    ended,
                    turn: Arc::clone(&turn),
                },
            );
        }
        let name = super::cloud::named(id, title);
        diag::info!("script", "{name}: started: {}", work.what);
        let job = Job {
            id: id.to_owned(),
            stop: stop.clone(),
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
                diag::error!("script", "{name}: the work broke: {error}");
                Err("Edit hit a problem of its own while working on this. Try again.".to_owned())
            });
            let seconds = now_ms().saturating_sub(began) / 1000;
            let outcome = {
                let mut all = jobs.lock();
                let outcome = if stop.stopped() {
                    Err(STOPPED.to_owned())
                } else {
                    outcome
                };
                if let Some(job) = all.get_mut(&id) {
                    job.recovery = None;
                    let fields = store::object(&mut job.status);
                    match &outcome {
                        Ok((report, cost)) => {
                            fields.put("report", json!(report));
                            fields.put("costUsd", json!(cost));
                        }
                        Err(error) => {
                            let error = if stop.stopped() { &job.stopped } else { error };
                            fields.put("error", json!(error));
                        }
                    }
                    fields.put("running", false);
                    fields.put("finishedAt", json!(now_ms()));
                    // Commit the end before a queued job can replace its start record.
                    if job.kept {
                        keep(&data, &id, &job.status);
                    }
                }
                outcome
            };
            match &outcome {
                Ok((report, cost)) => diag::info!(
                    "script",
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
                Err(error) => diag::error!(
                    "script",
                    "{name}: stopped after {seconds} s ({}): {error}",
                    work.what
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
        // A footage search or style reference can carry on into a full
        // draft or revision without starting another job.
        "hunt" | "style" => "Script work is done",
        "review" => "Review notes are fixed",
        "reuse" => "Reused cases are in",
        "find" => "Clips are found",
        "learn" => "Feedback is learnt",
        _ => return None,
    };
    let (heading, detail) = match outcome {
        Err(error) if error == STOPPED => return None,
        Err(error) => ("Claude stopped on the script", error.as_str()),
        Ok((report, _)) if matches!(kind, "revise" | "link" | "review" | "hunt" | "style") => {
            (done, report.as_str())
        }
        Ok(_) => (done, ""),
    };
    let asks = matches!(
        (outcome, kind),
        (Ok(_), "revise" | "link" | "review" | "hunt" | "style")
    )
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
    async fn a_script_turn_reaches_the_bot_feed_without_a_window() {
        use axum::{routing::post, Json, Router};
        let home = tempfile::tempdir().unwrap();
        let app = crate::App::open(&crate::Config::new(home.path())).unwrap();
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
        let router = Router::new().route(
            "/v1/bots/events",
            post(move |Json(event): Json<Value>| async move {
                send.send(event).unwrap();
                Json(json!({}))
            }),
        );
        app.relay
            .set_url(&format!("http://{}", socket.local_addr().unwrap()));
        app.accounts.hold_token_for_tests("local");
        app.relay.set_unchecked_wait(Duration::ZERO);
        let relay = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
        crate::bots::attach(&app);
        let jobs = &app.script.jobs;
        let _ = jobs.owner.set(Arc::downgrade(&app));
        for (id, kind, result, what) in [
            ("first-draft", "build", Ok("Done."), "finished"),
            ("after-style", "style", Ok("Done."), "finished"),
            ("after-search", "hunt", Ok("Done."), "finished"),
            (
                "question",
                "hunt",
                Ok("Which scene should I keep?"),
                "needs_answer",
            ),
            ("failed", "style", Err("No recording."), "failed"),
            ("revision", "revise", Ok("Done."), "finished"),
        ] {
            jobs.start(
                home.path(),
                id,
                "Story",
                Work {
                    kind,
                    what: kind.into(),
                },
                move |_| async move {
                    result
                        .map(|text| (text.to_owned(), 0.0))
                        .map_err(str::to_owned)
                },
            )
            .unwrap();
            let event = tokio::time::timeout(Duration::from_secs(5), receive.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(event["work"], format!("script:{id}"));
            assert_eq!(event["what"], what);
            assert!(event.text("id").starts_with(&format!("script:{id}:")));
        }
        relay.abort();
    }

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
        assert!(!jobs.jobs.lock().get("abcd").unwrap().stop.stopped());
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
        jobs.stop(id, &By::Here).unwrap();
        assert_eq!(read()["error"], STOPPED);
        assert!(read().get("resume").is_none());
        let _ = send.send(());
        jobs.finished(id).await;
        assert_eq!(read()["error"], STOPPED);
    }
}
