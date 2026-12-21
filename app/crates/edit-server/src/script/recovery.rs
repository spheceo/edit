//! Durable local inputs for script jobs. The running file contains a private
//! resume record. Only its public status goes to the client or the cloud.
//! A completed step advances the record, so a restart during the fresh read
//! cannot replace a finished draft or repeat a style write.
use super::{
    archive, chat, exact,
    jobs::{Job, Outcome, Work},
    links, ready, reuse,
    scripting::{self, Message, Revision},
    store, style_learn, work,
};
use crate::{files::now_ms, App};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{path::Path, sync::Arc};

const MAX_AGE: u64 = 6 * 3_600_000;
const CHANGED: &str =
    "The script changed before the interrupted job could continue. Start it again.";

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Task {
    Build {
        asked: Message,
        say: bool,
    },
    Finish {
        report: String,
        cost: f64,
        review: bool,
    },
    Hunt {
        asked: Message,
        build: bool,
    },
    Fresh {
        report: String,
        cost: f64,
    },
    Link {
        asked: Message,
        urls: Vec<String>,
        build: bool,
    },
    Style {
        asked: Message,
        build: bool,
        learned: Option<super::style_learn::Learned>,
    },
    FollowUp {
        #[serde(default)]
        say: bool,
        request: String,
        focus: Value,
    },
    Reuse {
        chosen: Vec<Value>,
    },
    Restore,
    Exact,
    Transcribe,
    Speakers,
}

impl Task {
    fn work(&self) -> Work {
        let (kind, what) = match self {
            Self::Build { .. } => ("build", "writing the script"),
            Self::Finish { .. } => ("build", "finishing the saved draft"),
            Self::Hunt { .. } => ("hunt", "reading the ask"),
            Self::Fresh { .. } => ("build", "reading the saved draft with fresh eyes"),
            Self::Link { .. } => ("link", "adding the footage"),
            Self::Style { .. } => ("style", "learning a style"),
            Self::FollowUp { .. } => ("revise", "continuing a revision"),
            Self::Reuse { .. } => ("reuse", "bringing in the reused cases"),
            Self::Restore => return Work::restore(),
            Self::Transcribe => return Work::transcribe(),
            Self::Speakers => ("speakers", "checking speakers"),
            Self::Exact => ("exact", "hearing the chosen footage exactly"),
        };
        Work {
            kind,
            what: what.into(),
        }
    }

    async fn run(self, app: &Arc<App>, job: Job, id: &str, dir: &Path, resumed: bool) -> Outcome {
        match self {
            Self::Build { asked, say } => {
                if say {
                    chat::asked(dir, &scripting::said_of(&asked.text, true), resumed, &[]);
                }
                scripting::build(app, &job, id, dir, &asked, None).await
            }
            Self::Hunt { asked, build } => {
                chat::asked(dir, &scripting::said_of(&asked.text, build), true, &[]);
                super::finder::find_within(app, &job, id, dir, &asked, build).await
            }
            Self::Finish {
                mut report,
                cost,
                review,
            } => {
                let saved = store::read(dir).map_err(|e| e.message)?;
                match exact::resume_cut(app, dir, &saved, &job).await {
                    Ok(Some(said)) => report.push_str(&format!("\n\n{said}")),
                    Ok(None) => {}
                    Err(error) => {
                        job.check()?;
                        report.push_str(&format!(
                            "\n\nThe chosen footage still has rough timings: {error}"
                        ));
                    }
                }
                job.check()?;
                if !chat::read(dir).last().is_some_and(|last| {
                    store::text(last, "role") == "editor"
                        && store::text(last, "text").starts_with(&report)
                }) {
                    job.say(dir, &report, Some(cost), false);
                }
                if !review {
                    return Ok((report, cost));
                }
                checkpoint(
                    &job,
                    &store::read(dir).map_err(|e| e.message)?,
                    Some(Self::Fresh {
                        report: report.clone(),
                        cost,
                    }),
                );
                scripting::fresh(app, &job, id, dir, report, cost, true).await
            }
            Self::Fresh { report, cost } => {
                scripting::fresh(app, &job, id, dir, report, cost, true).await
            }
            Self::Link { asked, urls, build } => {
                chat::asked(
                    dir,
                    &scripting::said_of(&asked.text, build),
                    resumed,
                    &links::attached_names(dir, &asked.files),
                );
                links::add_footage(app, &job, id, dir, &asked, &urls, build).await
            }
            Self::Style {
                asked,
                build,
                learned,
            } => style_learn::learn(app, &job, dir, &asked, build, resumed, learned).await,
            Self::FollowUp {
                request,
                focus,
                say,
            } => {
                if say {
                    chat::asked(dir, &request, true, &[])
                }
                scripting::revise(
                    app,
                    &job,
                    id,
                    dir,
                    &Revision {
                        request,
                        focus,
                        said: None,
                        own: false,
                    },
                )
                .await
            }
            Self::Reuse { chosen } => reuse::run(app, &job, id, dir, &chosen, resumed).await,
            Self::Restore => {
                let data = super::data_of(app);
                if !archive::archived(&data, id) {
                    return Ok(("The footage is already restored.".into(), 0.));
                }
                archive::restore(app, &data, id, &job).await
            }
            Self::Exact => exact::manual(app, dir, &job).await,
            Self::Transcribe => work::complete_now(app, job, id, dir).await,
            Self::Speakers => work::speakers_now(app, job, dir).await,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Kept {
    task: Task,
    signature: String,
    at: u64,
    attempts: u64,
}

// A cloud pull can replace a script with one at the same revision.
fn signature(script: &Value) -> String {
    let mut hash = Sha256::new();
    for field in [
        "id",
        "revision",
        "channel",
        "clips",
        "words",
        "corrections",
        "parts",
        "durationMs",
        "sourceUrl",
        "reuses",
    ] {
        hash.update(field);
        hash.update(script.get(field).unwrap_or(&Value::Null).to_string());
    }
    format!("{:x}", hash.finalize())
}

impl Kept {
    fn new(task: Task, script: &Value) -> Self {
        Self {
            task,
            signature: signature(script),
            at: now_ms(),
            attempts: 0,
        }
    }
    fn valid(&self, script: &Value, now: u64) -> bool {
        self.at <= now
            && now - self.at <= MAX_AGE
            && self.attempts <= 2
            && store::text(script, "status") == "ready"
            && !store::truthy(script.get("stoppedAt"))
            && self.signature == signature(script)
    }
}

pub(crate) fn start(app: &Arc<App>, id: &str, task: Task) -> Result<Value, String> {
    work::not_importing(app, id)?;
    let (_, _, script) = work::script_of(app, id)?;
    let saved = Kept::new(task, &script);
    launch(app, id, &script, saved)
}

fn launch(app: &Arc<App>, id: &str, script: &Value, saved: Kept) -> Result<Value, String> {
    let data = super::data_of(app);
    let dir = store::script_dir(&data, id).map_err(|e| e.message)?;
    let (doing, which, owned) = (app.clone(), id.to_owned(), data.clone());
    let work = saved.task.work();
    let resumed = saved.attempts > 0;
    app.script.jobs.start_with_recovery(
        &data,
        id,
        store::text(script, "title"),
        work,
        Some(json!(saved)),
        move |job| async move {
            if resumed {
                job.stage("Carrying on after the update");
                if doing.relay.cloud_enabled()
                    && !super::locks::may_push(&doing, &which, &super::cloud::lock_holder(&doing))
                        .await
                {
                    return Err("The script is open elsewhere. Finish the work there.".into());
                }
                job.check()?;
                let current = doing
                    .script
                    .read_for(&doing, &owned, &which)
                    .map_err(|e| e.message)?;
                if !saved.valid(&current, now_ms()) || doing.script.importing(&which) {
                    return Err(CHANGED.into());
                }
                if let Task::Build { asked, .. }
                | Task::Link { asked, .. }
                | Task::Hunt { asked, .. }
                | Task::Style { asked, .. } = &saved.task
                {
                    if let Some(kind) = &asked.kind {
                        super::can::require_kind(&current, kind, &doing.store.signed.snapshot())?;
                    }
                }
            }
            let done = Box::pin(saved.task.run(&doing, job, &which, &dir, resumed)).await;
            // Stopped or failed between the draft's save and its final read: the check doesn't stay running.
            ready::close(&doing, &dir);
            done
        },
    )
}

pub(super) fn checkpoint(job: &Job, script: &Value, task: Option<Task>) {
    job.checkpoint(|value| {
        let Ok(mut saved) = serde_json::from_value::<Kept>(value.clone()) else {
            return;
        };
        saved.signature = signature(script);
        if let Some(task) = task {
            saved.task = task;
        }
        *value = json!(saved);
    });
}

pub(super) fn resume(app: &Arc<App>, data: &Path, id: &str) -> bool {
    let Ok(dir) = store::script_dir(data, id) else {
        return false;
    };
    if app.script.jobs.running(id) {
        return true;
    }
    let Some(status) = std::fs::read(dir.join("build.json"))
        .ok()
        .and_then(|v| serde_json::from_slice::<Value>(&v).ok())
    else {
        return false;
    };
    if status.get("running") != Some(&Value::Bool(true)) {
        return false;
    }
    let Some(mut saved) = status
        .get("resume")
        .and_then(|v| serde_json::from_value::<Kept>(v.clone()).ok())
    else {
        return false;
    };
    if matches!(&saved.task, Task::Hunt { .. })
        && app
            .jobs
            .get(&crate::jobs::key_of(super::finder::KIND, id, ""))
            .is_some()
    {
        return false;
    }
    saved.attempts = saved.attempts.saturating_add(1);
    let Ok(script) = app.script.read_for(app, data, id) else {
        return false;
    };
    if !saved.valid(&script, now_ms()) || app.script.importing(id) {
        return false;
    }
    launch(app, id, &script, saved).is_ok()
}

// A stop during the short window before adoption must preclude a restart,
// even if the table scanner already took a copy of the row.
static ADOPTING: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

pub(crate) fn stop(app: &App, id: &str) -> Result<bool, String> {
    let _held = ADOPTING.lock();
    let key = crate::jobs::key_of("writer", id, "");
    let pending = app.jobs.get(&key).is_some_and(|row| row.live());
    if pending {
        app.jobs.cancelled(&key);
        app.jobs.end(&key);
    }
    let running = app.script.jobs.running(id);
    if running {
        app.script.jobs.stop(id)?;
    } else if pending {
        let data = super::data_of(app);
        let dir = store::script_dir(&data, id).map_err(|e| e.message)?;
        let path = dir.join("build.json");
        let status = json!({"running":false,"stage":"Stopped","error":super::jobs::STOPPED,"finishedAt":now_ms()});
        crate::files::write_atomic(&path, status.to_string().as_bytes())
            .map_err(|e| e.to_string())?;
    }
    Ok(running || pending)
}

// Read the Bun job table once, then use the same bounded local record as
// work started here. The former build file and table row must agree: never
// restart work the producer stopped, or supersede a more recent request.
pub(super) fn legacy(app: &Arc<App>, listed: crate::jobs::Job) -> Result<(), String> {
    let _held = ADOPTING.lock();
    let id = &listed.project;
    if listed.key != crate::jobs::key_of("writer", id, "")
        || app
            .jobs
            .get(&listed.key)
            .is_none_or(|row| !row.live() || row.started_ms != listed.started_ms)
    {
        return Err(CHANGED.into());
    }
    let data = super::data_of(app);
    let script = app
        .script
        .read_for(app, &data, id)
        .map_err(|error| error.message)?;
    let dir = store::script_dir(&data, id).map_err(|error| error.message)?;
    if app.script.jobs.running(id) || app.script.importing(id) {
        return Err(CHANGED.into());
    }
    match std::fs::read(dir.join("build.json")) {
        Ok(raw) => {
            let status: Value = serde_json::from_slice(&raw).map_err(|_| CHANGED)?;
            if status.get("resume").is_some()
                || (status.get("running") != Some(&Value::Bool(true))
                    && store::text(&status, "error") != super::jobs::INTERRUPTED)
                || status
                    .get("startedAt")
                    .and_then(Value::as_u64)
                    .is_none_or(|at| at > listed.started_ms)
            {
                return Err(CHANGED.into());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(CHANGED.into()),
    }
    if script
        .get("updatedAt")
        .and_then(Value::as_u64)
        .is_some_and(|time| time > listed.updated_ms.max(listed.started_ms))
    {
        app.script.jobs.hold_legacy(&data, &listed, CHANGED);
        return Err(CHANGED.into());
    }
    let work = listed.args.get("work").unwrap_or(&Value::Null);
    let kept = listed.args.get("kept").unwrap_or(&Value::Null);
    let task = match from_bun(work, kept, &script) {
        Ok(task) => task,
        Err(error) => {
            let why = if store::text(work, "kind") == "review" {
                "The interrupted review could not be applied automatically. Check the open review notes and ask to apply the remaining feedback.".to_owned()
            } else {
                format!("{error} Review the saved script, then start the work again.")
            };
            app.script.jobs.hold_legacy(&data, &listed, &why);
            return Err(why);
        }
    };
    let saved = Kept {
        task,
        signature: signature(&script),
        at: listed.started_ms,
        attempts: listed.attempts.max(1),
    };
    if !saved.valid(&script, now_ms()) {
        app.script.jobs.hold_legacy(&data, &listed, CHANGED);
        return Err(CHANGED.into());
    }
    launch(app, id, &script, saved)?;
    app.jobs.end(&listed.key);
    Ok(())
}

fn from_bun(work: &Value, kept: &Value, script: &Value) -> Result<Task, String> {
    let kind = store::text(work, "kind");
    let build = work.get("build").and_then(Value::as_bool).unwrap_or(false);
    let mut asked = Message::new(store::text(
        work,
        if kind == "build" { "note" } else { "request" },
    ));
    let files = |key: &str| -> Result<Vec<String>, String> {
        work.get(key)
            .map(|v| serde_json::from_value(v.clone()).map_err(|_| CHANGED.to_owned()))
            .unwrap_or(Ok(vec![]))
    };
    asked.files = files("files")?;
    asked.kind = work
        .get("format")
        .and_then(Value::as_str)
        .map(str::to_owned);
    asked.review = work.get("review").and_then(Value::as_bool).unwrap_or(true);
    asked.focus = work.get("focus").cloned().unwrap_or_default();
    if let Some(built) = kept.get("built") {
        let report = built
            .get("report")
            .and_then(Value::as_str)
            .ok_or(CHANGED)?
            .to_owned();
        let cost = built.get("cost").and_then(Value::as_f64).ok_or(CHANGED)?;
        return Ok(Task::Fresh { report, cost });
    }
    if matches!(kind, "revise" | "link" | "hunt" | "style")
        && !work.get("request").is_some_and(Value::is_string)
    {
        return Err(CHANGED.into());
    }
    Ok(match kind {
        "build" if work.get("note").is_some_and(Value::is_string) => {
            Task::Build { asked, say: true }
        }
        "revise" => Task::FollowUp {
            say: true,
            request: asked.text,
            focus: asked.focus,
        },
        "link" => Task::Link {
            asked,
            urls: files("urls")?,
            build,
        },
        "hunt" => Task::Hunt { asked, build },
        "style" => Task::Style {
            asked,
            build,
            learned: kept
                .get("learned")
                .map(|v| serde_json::from_value(v.clone()))
                .transpose()
                .map_err(|_| CHANGED)?,
        },
        "reuse" if work.get("urls").is_some() => Task::Reuse {
            chosen: reuse::wanted(script, &files("urls")?)?,
        },
        "restore" => Task::Restore,
        "exact" => Task::Exact,
        "speakers" => Task::Speakers,
        "transcribe" => Task::Transcribe,
        _ => return Err("The old job has no supported request to carry on.".into()),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn same_revision_replacement_stop_and_expiry_prevent_replay() {
        let script = json!({"id":"aa11","status":"ready","revision":1,"words":[{"text":"hello"}]});
        let mut saved = Kept::new(Task::Exact, &script);
        assert!(saved.valid(&script, saved.at));
        let mut changed = script.clone();
        changed["words"][0]["text"] = json!("other");
        assert!(!saved.valid(&changed, saved.at));
        changed = script.clone();
        changed["stoppedAt"] = json!(1000);
        assert!(!saved.valid(&changed, saved.at));
        assert!(!saved.valid(&script, saved.at + MAX_AGE + 1));
        saved.attempts = 3;
        assert!(!saved.valid(&script, saved.at));
    }

    #[tokio::test]
    async fn restart_resumes_only_the_unfinished_step_and_hides_the_request() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let data = super::super::data_of(&app);
        let id = "aa11";
        let dir = store::script_dir(&data, id).unwrap();
        let script =
            json!({"id":id,"title":"Draft","status":"ready","revision":1,"words":[],"clips":[]});
        app.script.write(&dir, &script).unwrap();
        let script = store::read(&dir).unwrap();
        assert!(!store::written(&script));
        let task = from_bun(
            &json!({"kind":"build","note":"a private note"}),
            &json!({"built":{"report":"saved","cost":0.75}}),
            &script,
        )
        .unwrap();
        assert!(matches!(&task, Task::Fresh { .. }));
        let path = dir.join("build.json");
        std::fs::write(
            &path,
            json!({"running":true,"resume":Kept::new(task,&script)}).to_string(),
        )
        .unwrap();
        assert!(app
            .script
            .jobs
            .status(&data, id)
            .unwrap()
            .get("resume")
            .is_none());
        assert!(resume(&app, &data, id));
        app.script.jobs.finished(id).await;
        let status = app.script.jobs.status(&data, id).unwrap();
        assert_eq!(status["report"], "saved");
        assert_eq!(status["costUsd"], 0.75);
        assert!(!resume(&app, &data, id));
        assert!(!std::fs::read_to_string(&path).unwrap().contains("resume"));
    }

    #[tokio::test]
    async fn migrate_a_saved_style_without_learning_or_charging_again() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let data = super::super::data_of(&app);
        let id = "aa12";
        let dir = store::script_dir(&data, id).unwrap();
        let script =
            json!({"id":id,"title":"Draft","status":"ready","revision":1,"words":[],"clips":[]});
        app.script.write(&dir, &script).unwrap();
        std::fs::write(
            dir.join("build.json"),
            json!({"running":true,"startedAt":now_ms()}).to_string(),
        )
        .unwrap();
        let args = json!({"work":{"kind":"style","request":"learn a style"},"kept":{"learned":{"title":"Quiet","said":"Learned Quiet","costUsd":1.25,"also":""}}});
        let key = app
            .jobs
            .begin("writer", id, args.as_object().unwrap().clone(), "", None);
        legacy(&app, app.jobs.get(&key).unwrap()).unwrap();
        app.script.jobs.finished(id).await;
        assert!(app.jobs.get(&key).is_none());
        let status = app.script.jobs.status(&data, id).unwrap();
        assert_eq!(status["report"], "Learned Quiet");
        assert_eq!(status["costUsd"], 1.25);
        assert!(chat::read(&dir).is_empty());
    }
}

#[tokio::test]
#[allow(clippy::unwrap_used)]
async fn a_stop_before_legacy_adoption_cancels_the_row_already_seen() {
    let home = tempfile::tempdir().unwrap();
    let app = App::open(&crate::Config::new(home.path())).unwrap();
    let data = super::data_of(&app);
    let id = "ab12";
    let dir = store::script_dir(&data, id).unwrap();
    app.script
        .write(&dir, &json!({"id":id,"status":"ready","revision":1}))
        .unwrap();
    let args = json!({"work":{"kind":"exact"}});
    let key = app
        .jobs
        .begin("writer", id, args.as_object().unwrap().clone(), "", None);
    let row = app.jobs.get(&key).unwrap();
    assert!(stop(&app, id).unwrap());
    assert!(legacy(&app, row).is_err());
    assert_eq!(
        app.script.jobs.status(&data, id).unwrap().get("error"),
        Some(&json!(super::jobs::STOPPED))
    );
    assert!(app.jobs.get(&key).is_none());
}

#[tokio::test]
#[allow(clippy::unwrap_used)]
async fn old_review_is_held_for_manual_recovery_without_disclosing_the_note_ids() {
    let home = tempfile::tempdir().unwrap();
    let app = App::open(&crate::Config::new(home.path())).unwrap();
    let data = super::data_of(&app);
    let id = "ab13";
    let dir = store::script_dir(&data, id).unwrap();
    app.script
        .write(&dir, &json!({"id":id,"status":"ready","revision":1}))
        .unwrap();
    let args = json!({"work":{"kind":"review","notes":["private-note"]}});
    let key = app
        .jobs
        .begin("writer", id, args.as_object().unwrap().clone(), "", None);
    let row = app.jobs.get(&key).unwrap();
    assert!(legacy(&app, row).is_err());
    let status = app.script.jobs.status(&data, id).unwrap();
    assert_eq!(status.get("running"), Some(&Value::Bool(false)));
    assert!(store::text(&status, "error").contains("remaining feedback"));
    assert!(!status.to_string().contains("private-note"));
    assert!(std::fs::read_to_string(dir.join("build.json"))
        .unwrap()
        .contains("private-note"));
}
