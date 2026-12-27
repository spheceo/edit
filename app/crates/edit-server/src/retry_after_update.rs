//! On a new build retry failed exports, ready shares and previously stranded clean imports.
//! Take one per idle minute, shares first. Check the cloud without acquiring a lock,
//! and never replace a newer request while waiting for those checks.
use crate::{
    config::current_build,
    exports, failure,
    files::{now_ms, write_atomic},
    jobs::{Job, Jobs, State},
    reviews, App,
};
use serde_json::{json, Value};
use std::{collections::HashSet, sync::Arc, time::Duration};

const NOTE: &str = "Trying again after the update";
const WEEK: u64 = 7 * 86_400_000;

fn share(job: &Job, now: u64) -> bool {
    job.kind == "share"
        && job.state == State::Failed
        && now.saturating_sub(job.updated_ms) < WEEK
        && job.args.get("id").is_some_and(Value::is_string)
        && (!job.args.contains_key("export") || job.args.get("path").is_some_and(Value::is_string))
}

// Older builds left a ticketed clean failed when the last import ran out of
// room. Its recovered run uses the usual space checks and durable retry timer.
fn stranded(job: &Job, now: u64) -> bool {
    job.kind == "clean"
        && job.state == State::Failed
        && now.saturating_sub(job.updated_ms) < WEEK
        && job.args.get("ticket").is_some_and(Value::is_string)
        && job.args.get("request").is_some_and(Value::is_object)
        && job.error.as_deref().and_then(failure::surely_words) == Some(failure::Kind::Room)
}

fn note(jobs: &Jobs, build: &str, now: u64) -> std::io::Result<()> {
    let path = jobs.home().join("last-build.json");
    let last = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    if last
        .as_ref()
        .and_then(|v| v.get("build").and_then(Value::as_str))
        == Some(build)
    {
        return Ok(());
    }
    let rows = jobs.list();
    let shares: HashSet<_> = rows
        .iter()
        .filter(|j| share(j, now))
        .map(|j| j.project.as_str())
        .collect();
    for j in &rows {
        if j.state != State::Failed {
            continue;
        }
        let export = j.kind == "export"
            && !crate::ranges::is_batch(j)
            && !shares.contains(j.project.as_str())
            && j.args.get("options").is_some_and(Value::is_object)
            && exports::request(j).is_ok_and(|(_, _, extra)| !extra.share && !extra.stretch);
        let retry = ((share(j, now) || export || stranded(j, now))
            && j.build.as_deref() != Some(build))
        .then_some(build);
        if j.retry.as_deref() != retry {
            jobs.queue_retry(&j.key, retry);
        }
    }
    write_atomic(
        &path,
        json!({"build":build,"at":now}).to_string().as_bytes(),
    )
}

fn next(jobs: &Jobs, build: &str) -> Option<Job> {
    jobs.list()
        .into_iter()
        .filter(|j| {
            j.state == State::Failed
                && j.retry.as_deref() == Some(build)
                && matches!(j.kind.as_str(), "share" | "export" | "clean")
        })
        .min_by_key(|j| (j.kind != "share", j.updated_ms))
}

fn busy(app: &App) -> bool {
    !crate::remote_actions::busy_with(app).is_empty()
        || crate::feedback::readying_any(app)
        || !app.reviews.going().is_empty()
        || app.jobs.list().iter().any(|j| {
            j.state == State::Running
                && matches!(
                    j.kind.as_str(),
                    "export" | "case" | "script" | "fix" | "import" | "clean"
                )
        })
}

async fn available(app: &App, id: &str) -> Result<(), String> {
    if app.cloud_projects.is_cloud(id) {
        let meta = crate::cloud_projects::remote_get(app, id)
            .await
            .map_err(|_| "couldn't verify project ownership")?
            .ok_or("project gone from the cloud")?;
        if meta
            .holder
            .as_deref()
            .is_some_and(|h| h != app.cloud_projects.holder())
        {
            return Err("open elsewhere".into());
        }
    }
    Ok(())
}

async fn allowed(app: &App, j: &Job) -> Result<(), String> {
    let id = &j.project;
    available(app, id).await?;

    if j.kind == "clean" && (!stranded(j, now_ms()) || !app.store.unchanged_since(id, j.updated_ms))
    {
        return Err("clean expired or edit changed since".into());
    }
    if j.kind == "share" {
        if !share(j, now_ms()) {
            return Err("share expired".into());
        }
        let target = j.args.get("into").and_then(Value::as_str).unwrap_or(id);
        if target != id.as_str() {
            available(app, target).await?;
        }
        let review = app
            .cloud
            .query("reviews:get", &json!({"sourceId":target}))
            .await
            .map_err(|e| e.message())?;
        if reviews::approved_version(app, target).is_some()
            || review.get("approved").is_some_and(|a| !a.is_null())
        {
            return Err("review approved".into());
        }
        let own = j
            .args
            .get("languages")
            .and_then(|v| v.get(0).and_then(Value::as_str))
            .unwrap_or(crate::in_language::ORIGINAL);
        let listed = app.exports.list(app.store.home(), id);
        let chosen = reviews::shareable(&listed, j.args.get("path").and_then(Value::as_str), own)
            .ok_or("export missing")?;
        let live = app.store.get(id).ok_or("project gone")?;
        if chosen.timeline.as_deref()
            != Some(
                exports::timeline_hash(&crate::in_language::in_language(&live.project, own))
                    .as_str(),
            )
        {
            return Err("edit changed since export".into());
        }
    } else if app
        .exports
        .list(app.store.home(), id)
        .iter()
        .any(|(r, _)| r.finished_ms > j.updated_ms)
        || app.store.get(id).is_none()
    {
        return Err("project gone or exported since".into());
    }
    Ok(())
}

async fn step(app: &Arc<App>) -> Result<(), String> {
    let Some(job) = next(&app.jobs, current_build()) else {
        return Ok(());
    };
    if (!app.cloud.enabled() && (job.kind != "clean" || app.cloud_projects.is_cloud(&job.project)))
        || busy(app)
    {
        return Ok(());
    }
    let resume = job.kind != "export";
    let safe = allowed(app, &job).await;
    if busy(app) || !app.jobs.take_retry(&job, resume && safe.is_ok()) {
        return Ok(());
    }
    if let Err(reason) = safe {
        crate::diag::info("update", &format!("{} skipped: {reason}", job.key));
        return Ok(());
    }
    crate::diag::info("update", &format!("{}: {NOTE}", job.key));
    if !resume {
        let (options, path, mut extra) = exports::request(&job)?;
        extra.note = Some(NOTE.into());
        extra.fresh_chunks = matches!(
            job.error.as_deref().and_then(failure::surely_words),
            None | Some(failure::Kind::Broken)
        );
        let mark = match &extra.watermark {
            Some(w) => Some(exports::resolve_mark(app, w).await?),
            None => None,
        };

        let mut claimed = job.clone();
        claimed.retry = None;
        if app.jobs.get(&job.key).as_ref() == Some(&claimed) {
            exports::start_ready(app, &job.project, options, path, extra, mark).await?;
        }
    } else {
        let mut handlers = if job.kind == "clean" {
            crate::clean::resumers(app)
        } else {
            reviews::resumers(app)
        };
        let resume = handlers.remove(&job.kind).ok_or("missing resumer")?;
        if let Err(reason) = resume(job.clone()).await {
            app.jobs.settle(
                &job.key,
                State::Failed,
                Some(&format!("couldn't resume {}: {reason:?}", job.kind)),
                Some(current_build()),
            );
        }
    }
    Ok(())
}

pub fn start(app: &Arc<App>) {
    if let Err(e) = note(&app.jobs, current_build(), now_ms()) {
        crate::diag::warn("update", &e.to_string());
        return;
    }
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        // Give the startup resumers their first turn before checking for idle time.
        tokio::time::sleep(Duration::from_secs(90)).await;
        while let Some(app) = weak.upgrade() {
            if next(&app.jobs, current_build()).is_none() {
                break;
            }
            if let Err(e) = step(&app).await {
                crate::diag::warn("update", &e)
            }
            drop(app);
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(jobs: &Jobs, kind: &str, project: &str, args: Value) -> String {
        let key = jobs.begin(
            kind,
            project,
            args.as_object().unwrap().clone(),
            "",
            Some("uploading"),
        );
        jobs.settle(&key, State::Failed, Some("failed"), Some("old"));
        key
    }

    #[test]
    fn shares_first_once_per_build_without_replacing_new_work() {
        let home = tempfile::tempdir().unwrap();
        let jobs = Jobs::new(home.path());
        let export = json!({"options": {}, "output": "video.mp4"});
        let key = failed(&jobs, "export", "one", export.clone());
        failed(&jobs, "export", "two", export);
        failed(
            &jobs,
            "share",
            "two",
            json!({"id":"asked","path":"video.mp4","export":{}}),
        );
        failed(&jobs, "share", "three", json!({"id":"early","export":{}}));
        failed(
            &jobs,
            "export",
            "four",
            json!({"options": {}, "output":"share.mp4","share":true}),
        );
        note(&jobs, "new", now_ms()).unwrap();
        let job = next(&jobs, "new").unwrap();
        assert_eq!(job.key, "share:two");
        assert!(!share(&job, job.updated_ms + WEEK));
        assert!(jobs.take_retry(&job, true));
        let resumed = jobs.get(&job.key).unwrap();
        assert!(resumed.live());
        assert_eq!(resumed.step, job.step);
        assert_eq!(resumed.args, job.args);
        assert!(!jobs.take_retry(&job, true));
        let pending = next(&jobs, "new").unwrap();
        assert_eq!(pending.key, key);
        jobs.begin("export", "one", Default::default(), "", None);
        assert!(!jobs.take_retry(&pending, false));
        assert!(jobs.get(&key).unwrap().live());
        jobs.settle(&job.key, State::Failed, Some("again"), Some("new"));
        note(&jobs, "new", now_ms()).unwrap();
        assert!(next(&jobs, "new").is_none());
        note(&jobs, "newer", now_ms()).unwrap();
        assert_eq!(next(&jobs, "newer").unwrap().key, job.key);
    }

    #[tokio::test]
    async fn a_stranded_clean_can_resume_only_while_its_project_is_unchanged() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let jobs = &app.jobs;
        let project = edit_core::Project::new("one".into(), "One".into(), Default::default());
        app.store.put(project, "test").unwrap();
        let ticket = json!({"ticket":"keep","request":{"media":"m1"}});
        let key = failed(jobs, "clean", "one", ticket.clone());
        failed(jobs, "clean", "manual", json!({}));
        failed(jobs, "clean", "other", ticket);
        let room = "not enough disk space to keep the source and its working copy (at least 207 MB more needed for this file)";
        for key in [&key[..], "clean:manual"] {
            jobs.settle(key, State::Failed, Some(room), Some("old"));
        }
        note(jobs, "new", now_ms()).unwrap();
        let job = next(jobs, "new").unwrap();
        assert_eq!(job.key, key);
        assert!(allowed(&app, &job).await.is_ok());
        assert!(!stranded(&job, job.updated_ms + WEEK));
        assert!(jobs.get("clean:manual").unwrap().retry.is_none());
        assert!(jobs.get("clean:other").unwrap().retry.is_none());
        let path = home.path().join("projects/one.json");
        std::fs::File::open(path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() + Duration::from_secs(3))
            .unwrap();
        assert!(allowed(&app, &job).await.is_err());
    }

    #[test]
    fn a_skipped_retry_stays_skipped_after_restart() {
        let home = tempfile::tempdir().unwrap();
        let jobs = Jobs::new(home.path());
        failed(
            &jobs,
            "export",
            "one",
            json!({"options": {}, "output":"video.mp4"}),
        );
        note(&jobs, "new", now_ms()).unwrap();
        let pending = next(&jobs, "new").unwrap();
        assert!(jobs.take_retry(&pending, false));
        drop(jobs);
        let jobs = Jobs::new(home.path());
        note(&jobs, "new", now_ms()).unwrap();
        assert!(next(&jobs, "new").is_none());
        assert_eq!(jobs.get(&pending.key).unwrap().state, State::Failed);
    }
}
