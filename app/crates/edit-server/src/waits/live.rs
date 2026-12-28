//! The same local sources the dialogs read. CLI and watch checks run on blocking workers.
use super::*;
use crate::{effects::render, reviews, script::store, ResultMessage};

pub(super) struct Live<'a>(pub(super) &'a App);

/// Estimate from work observed in this attempt, excluding bytes recovered from
/// disk. Concurrent part callbacks may arrive out of order.
pub(super) struct UploadMeter {
    first_ms: u64,
    from: u64,
    latest_ms: u64,
    done: u64,
    total: u64,
}

impl UploadMeter {
    fn progress(&self, now: u64) -> Upload {
        let elapsed = now.saturating_sub(self.first_ms);
        let sent = self.done.saturating_sub(self.from);
        let left_ms = (elapsed >= 1_000
            && sent > 0
            && self.done < self.total
            && now.saturating_sub(self.latest_ms) < 60_000)
            .then(|| {
                (((self.total - self.done) as f64 / sent as f64 * elapsed as f64) as u64).max(1_000)
            });
        Upload {
            done: self.done,
            total: self.total,
            left_ms,
        }
    }
}

impl Waits {
    pub(crate) fn note_upload(&self, job: &str, done: u64, total: u64) {
        self.note_upload_at(job, done, total, now_ms());
    }

    pub(crate) fn note_upload_at(&self, job: &str, done: u64, total: u64, now: u64) {
        if total == 0 {
            return;
        }
        let done = done.min(total);
        let mut uploads = self.uploads.lock();
        if let Some(meter) = uploads.get_mut(job).filter(|meter| meter.total == total) {
            if done > meter.done {
                meter.done = done;
                meter.latest_ms = now;
            }
            return;
        }
        uploads.retain(|_, meter| now.saturating_sub(meter.latest_ms) < 3_600_000);
        uploads.insert(
            job.to_owned(),
            UploadMeter {
                first_ms: now,
                from: done,
                latest_ms: now,
                done,
                total,
            },
        );
    }

    /// The review copy's live byte counter. The full-quality file's
    /// independent upload must never determine the share's time left.
    pub(crate) fn share_upload(&self, project: &str, now: u64) -> Option<Upload> {
        self.uploads
            .lock()
            .get(&crate::reviews::share_key(project))
            .map(|meter| meter.progress(now))
    }

    /// A remote waiter uses the time bytes moved, not the time it polled.
    pub(crate) fn uploaded(&self, job: &str) -> Option<(u64, u64)> {
        self.uploads
            .lock()
            .get(job)
            .map(|meter| (meter.done, meter.latest_ms))
    }

    pub(crate) fn clear_upload(&self, job: &str) {
        self.uploads.lock().remove(job);
    }
}

fn string(value: &Value, field: &str) -> Option<String> {
    value.get(field)?.as_str().map(str::to_owned)
}

fn note(row: &Value) -> Note {
    let created_at = row["createdAt"].as_u64().unwrap_or_default();
    Note {
        id: row.text("id").into(),
        parent_id: string(row, "parentId"),
        status: row.text("status").into(),
        from_app: row["fromApp"] == true,
        author: row.text("author").into(),
        text: row.text("text").into(),
        created_at,
        updated_at: row["updatedAt"]
            .as_u64()
            .filter(|at| *at > 0)
            .unwrap_or(created_at),
    }
}

fn import_outcome(state: &Value) -> Option<Outcome> {
    if let Some(q) = state["questions"]
        .as_array()
        .and_then(|items| items.first())
    {
        return Some(
            Outcome::failed(format!(
                "it asks: {} (edit answer {} {} <{}>)",
                q.text("asks"),
                state.text("short"),
                q.text("id"),
                q.text("answers")
            ))
            .with(json!({"questions":state["questions"]})),
        );
    }
    let job = state.get("import").filter(|job| job.is_object())?;
    let total = job["total"].as_u64().unwrap_or_default();
    let line = job.text("line");
    Some(match job.text("state") {
        "done" => Outcome::done(format!(
            "imported: {total} file{} in and laid out",
            if total == 1 { "" } else { "s" }
        )),
        "failed" => Outcome::failed(line),
        _ if total > 0 => Outcome::pending(line)
            .with(json!({"progress":job["done"].as_f64().unwrap_or_default()/total as f64})),
        _ => Outcome::pending(line),
    })
}

impl Live<'_> {
    pub(super) fn script_title(&self, id: &str) -> Option<String> {
        let app = self.0;
        app.script
            .header_for(app, &store::data_dir(app.store.home()), id)
            .ok()?
            .owned_string("title")
    }

    pub(super) fn script(&self, spec: &Spec) -> Outcome {
        let app = self.0;
        let id = spec
            .script
            .as_deref()
            .or(spec.project.as_deref())
            .unwrap_or_default();
        let data = store::data_dir(app.store.home());
        let Ok(body) = app.script.header_for(app, &data, id) else {
            return Outcome::none(format!("no script {id} (edit scripts lists them)"));
        };
        let title = body.text("title");
        if app.script.importing(id) {
            let stage = string(&body, "stage")
                .filter(|s| !s.is_empty())
                .map(|s| format!(": {s}"))
                .unwrap_or_default();
            return Outcome::pending(format!("importing {title}{stage}"));
        }
        if body.get("firstBuild").is_some_and(|v| !v.is_null()) {
            return Outcome::pending(format!("starting {title}'s build"));
        }
        if let Some(row) = app.jobs.get(&key_of("script", id, "")).filter(Job::live) {
            let stage = row
                .step
                .or_else(|| string(&body, "stage"))
                .unwrap_or_else(|| "under way".into());
            return Outcome::pending(format!("importing {title}: {stage}"));
        }
        let working = || format!("working on {title}");
        if let Some(row) = app.jobs.get(&key_of("writer", id, "")).filter(Job::live) {
            return Outcome::pending(row.step.unwrap_or_else(working));
        }
        let shared_at = store::shared_at(&body);
        let share = app.script.current_share(id, shared_at);
        if let Some(sharing) = share.get("sharing").filter(|s| s.is_object()) {
            return Outcome::pending(format!(
                "sharing {title}: {}",
                sharing["stage"].as_str().unwrap_or("under way")
            ));
        }
        let job = app.script.jobs.status(&data, id).unwrap_or_default();
        if job.get("running") == Some(&Value::Bool(true)) {
            return Outcome::pending(
                string(&job, "stage")
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(working),
            );
        }
        // A script wait follows both writing and sharing. When both finished
        // recently, report the last result. Ties keep a failure visible.
        let recent = |at: &u64| *at >= spec.since.saturating_sub(RECENT_MS);
        let finished = job.unsigned("finishedAt").filter(recent);
        let failure = share.child("shareFailed");
        if failure
            .unsigned("at")
            .filter(recent)
            .is_some_and(|at| Some(at) >= finished)
        {
            return Outcome::failed(format!("share failed: {}", failure.text("error")));
        }
        let review = body.child("review");
        if shared_at.filter(recent) > finished {
            return Outcome::done(format!("{} v{}",review.text("url"),review["version"])).with(json!({"url":review["url"],"version":review["version"],"revision":body.get("revision")}));
        }
        if finished.is_some() {
            let error = job.text("error");
            if !error.is_empty() {
                return Outcome::failed(error);
            }
            let proposals = body.unsigned("proposalsCount").unwrap_or(0);
            let mut line = one_line(job.text("report"));
            if line.is_empty() {
                line = format!("{title} done");
                if proposals > 0 {
                    line.push_str(&format!(
                        " ({proposals} proposal{} pending)",
                        if proposals == 1 { "" } else { "s" }
                    ))
                }
            }
            return Outcome::done(line).with(json!({"report":job.get("report"),"proposals":proposals,"revision":body.get("revision"),"url":review["url"],"version":review["version"]}));
        }
        Outcome::none(format!(
            "no build, revision, or share of {title} is running or just ended"
        ))
    }

    pub(super) fn import(&self, project: &str) -> Option<Outcome> {
        let app = self.0;
        import_outcome(&crate::project_state::state_of(app, project, &None, None)?)
    }

    pub(super) fn notes(&self, spec: &Spec) -> Result<Notes, Outcome> {
        let app = self.0;
        let (review, items) = if let Some(id) = &spec.script {
            let data = store::data_dir(app.store.home());
            let body = app
                .script
                .header_for(app, &data, id)
                .map_err(|_| Outcome::none(format!("no script {id}")))?;
            (
                body.get("review").cloned().unwrap_or_default(),
                crate::script::reviews::notes_of(&data, id)
                    .iter()
                    .filter(|n| n["deleted"] != true)
                    .map(note)
                    .collect(),
            )
        } else {
            let id = spec.project.as_deref().unwrap_or_default();
            let state = reviews::read(app);
            (
                state
                    .get("shared")
                    .and_then(|all| all.get(id))
                    .cloned()
                    .unwrap_or_default(),
                state
                    .object("notes")
                    .into_iter()
                    .flat_map(|rows| rows.values())
                    .filter(|n| n["project"] == id)
                    .map(note)
                    .collect(),
            )
        };
        Ok(Notes {
            has_review: review.is_object(),
            url: string(&review, "url"),
            items,
        })
    }

    pub(super) fn shared(&self, project: &str) -> Option<Shared> {
        let app = self.0;
        let state = reviews::read(app);
        Some(Shared {
            url: state
                .get("shared")
                .and_then(|all| all.get(project))
                .and_then(|row| string(row, "url")),
            newest: reviews::newest_version(&state, project).and_then(|v| v.get("n")?.as_u64()),
        })
    }

    pub(super) fn share_line(&self, project: &str) -> Option<String> {
        let app = self.0;
        reviews::share_now(app, project).0
    }

    pub(super) fn cloud_review(&self, project: &str) -> Result<Option<CloudReview>, String> {
        let app = self.0;
        if !app.cloud.enabled() {
            return Ok(None);
        }
        let runtime = tokio::runtime::Handle::try_current().or_message()?;
        let review =
            runtime.block_on(app.cloud.query("reviews:get", &json!({"sourceId":project})))?;
        Ok(Some(CloudReview {
            url: string(&review, "url"),
            versions: review.array("versions").map(|rows| {
                rows.iter()
                    .filter_map(|v| {
                        Some(Version {
                            n: v.unsigned("n")?,
                            deleted: v["deleted"] == true,
                            meta: v["meta"].as_object().cloned().unwrap_or_default(),
                        })
                    })
                    .collect()
            }),
        }))
    }

    pub(super) fn upload(&self, project: &str) -> Option<Upload> {
        let app = self.0;
        let jobs = app.jobs.snapshot();
        let mut result = Upload::default();
        let mut missing = HashSet::new();
        {
            let uploads = app.waits.uploads.lock();
            let now = now_ms();
            for job in jobs
                .iter()
                .filter(|job| job.kind == "full" && job.project == project && job.live())
            {
                if let Some(meter) = uploads.get(&job.key) {
                    let upload = meter.progress(now);
                    result.done = result.done.saturating_add(upload.done);
                    result.total = result.total.saturating_add(upload.total);
                    // Files for multiple languages upload in parallel.
                    result.left_ms = result.left_ms.max(upload.left_ms);
                } else if let Some(key) = job.args.string("key") {
                    missing.insert(key);
                }
            }
        }
        // Until the first progress callback after a restart, show the bytes
        // already acknowledged by storage. Never count one file twice.
        if !missing.is_empty() {
            for journal in app.cloud.upload_journals() {
                if missing.remove(journal.key.as_str()) {
                    result.done = result.done.saturating_add(journal.up.min(journal.size));
                    result.total = result.total.saturating_add(journal.size);
                }
            }
        }
        (result.total > 0).then_some(result)
    }

    pub(super) fn rendering_projects(&self) -> Vec<String> {
        self.0.effects.renders.busy_projects()
    }

    pub(super) fn graphics(&self, project: &str) -> Option<(String, Value)> {
        let app = self.0;
        if !["export", "share"].iter().any(|kind| {
            app.jobs
                .get(&key_of(kind, project, ""))
                .is_some_and(|job| job.live())
        }) {
            return None;
        }
        let pending: Vec<_> = self
            .render_states(project)
            .into_iter()
            .filter(|r| !r.fresh)
            .collect();
        if pending.is_empty() {
            return None;
        }
        let mut lines = Vec::new();
        let graphics: Vec<_> = pending
            .iter()
            .map(|row| {
                let state = row.state.as_deref().unwrap_or("queued");
                lines.push(format!("{} {state}", row.name));
                json!({"name":row.name,"state":state})
            })
            .collect();
        Some((
            format!(
                "waiting on {} graphic{}: {}",
                graphics.len(),
                if graphics.len() == 1 { "" } else { "s" },
                lines.join("; ")
            ),
            json!({"graphics":graphics}),
        ))
    }

    pub(super) fn drawing(&self) -> Vec<String> {
        self.rendering_projects()
            .into_iter()
            .map(|id| format!("rendering effects for {id}"))
            .collect()
    }

    pub(super) fn running(&self) -> Vec<String> {
        let app = self.0;
        let mut running = Vec::new();
        if app.agent.has_running_turns(&app.jobs) {
            running.push("an agent turn".into())
        }
        if !app.script.imports.list().is_empty() {
            running.push("a script's import".into())
        }
        if !app.script.jobs.running_list().is_empty() {
            running.push("Claude on a script".into())
        }
        if crate::drive::uploading(None) {
            running.push("an upload to Drive".into())
        }
        if app
            .store
            .list()
            .iter()
            .any(|p| app.project_scripts.working(&p.id))
        {
            running.push("a footage import".into())
        }
        running
    }
}

impl RenderStatus for Live<'_> {
    fn render_states(&self, project: &str) -> Vec<RenderState> {
        let app = self.0;
        app.effects
            .needed(&app.store, project)
            .into_iter()
            .map(|one| {
                let state = match one.current {
                    Some(current) => app.render_state(project, &one.name, &current.key),
                    None if !one.fresh => Some(
                        "not made yet: made on another computer and never rendered there".into(),
                    ),
                    None => None,
                };
                RenderState {
                    name: one.name,
                    state,
                    fresh: one.fresh,
                    note: None,
                }
            })
            .collect()
    }

    fn rendering_line(&self, project: &str, names: &[String]) -> Option<String> {
        let app = self.0;
        let rows = render::under_way(app);
        let lines: Vec<_> = rows
            .iter()
            .filter(|row| {
                row["project"] == project && names.iter().any(|name| name == row.text("effect"))
            })
            .map(|row| {
                format!(
                    "{} rendering, {} of {} frames",
                    row.text("effect"),
                    row["drawn"],
                    row["frames"]
                )
            })
            .collect();
        (!lines.is_empty()).then(|| lines.join("; "))
    }

    fn ensure_rendering(&self, project: &str, effect: Option<&str>) -> Result<(), String> {
        let app = self.0.waits.owner.upgrade().ok_or("server stopped")?;
        let runtime = tokio::runtime::Handle::try_current().or_message()?;
        // Wait only for admission, so a refused cloud lease ends the wait with its reason.
        runtime
            .block_on(render::start_renders(
                &app,
                project,
                effect,
                render::Trigger::Manual { force: false },
            ))
            .map(|_| ())
            .or_message()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> (tempfile::TempDir, Arc<App>) {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        (home, app)
    }

    #[tokio::test]
    async fn idle_sees_render_preparation_and_render_wait_reports_refusal() {
        let (_home, app) = app();
        let preparation = app.effects.renders.begin_preparation("p").unwrap();
        let idle = Spec {
            what: "idle".into(),
            ..Default::default()
        };
        let pending = check(&app, &idle).unwrap();
        assert_eq!(pending.state, OutcomeState::Pending);
        assert!(pending.line.contains("rendering effects for p"));
        drop(preparation);
        assert!(Live(&app).drawing().is_empty());

        struct Refused;
        impl RenderStatus for Refused {
            fn render_states(&self, _: &str) -> Vec<RenderState> {
                vec![RenderState {
                    name: "Title".into(),
                    ..Default::default()
                }]
            }
            fn ensure_rendering(&self, _: &str, _: Option<&str>) -> Result<(), String> {
                Err("project locked".into())
            }
        }
        let result = render_project(&Refused, "p", None, true);
        assert_eq!(result.state, OutcomeState::Failed);
        assert_eq!(result.line, "project locked");
    }

    #[tokio::test]
    async fn script_follows_first_build_durable_work_share_and_report() {
        let (_home, app) = app();
        let id = "abc";
        let spec = Spec {
            what: "script".into(),
            script: Some(id.into()),
            since: now_ms(),
            ..Default::default()
        };
        let wait = || check(&app, &spec).unwrap();
        assert_eq!(wait().state, OutcomeState::None);
        let dir = store::script_dir(&store::data_dir(app.store.home()), id).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("script.json");
        std::fs::write(&file, json!({"title":"Trial","firstBuild":""}).to_string()).unwrap();
        assert_eq!(wait().line, "starting Trial's build");
        std::fs::write(
            &file,
            json!({"title":"Trial","revision":3,"proposals":[{}]}).to_string(),
        )
        .unwrap();
        for (kind, line) in [
            ("script", "importing Trial: listening"),
            ("writer", "listening"),
        ] {
            let key = app.jobs.begin(kind, id, Map::new(), "", Some("listening"));
            assert_eq!(wait().line, line);
            app.jobs.end(&key);
        }
        std::fs::write(
            dir.join("build.json"),
            json!({"running":false,"finishedAt":now_ms(),"report":"One\n  change"}).to_string(),
        )
        .unwrap();
        let result = wait();
        assert_eq!(result.state, OutcomeState::Done);
        assert_eq!(result.line, "One change");
        assert_eq!(result.data.unwrap()["proposals"], 1);
        app.script
            .set_share_state(|_| json!({"sharing":{"stage":"uploading"}}));
        assert_eq!(wait().line, "sharing Trial: uploading");
        let failed = now_ms();
        app.script
            .set_share_state(move |_| json!({"shareFailed":{"error":"offline","at":failed}}));
        assert_eq!(wait().state, OutcomeState::Failed);
        let link = "https://review.example.test/s/next";
        for (at, expected) in [
            (failed, OutcomeState::Failed),
            (failed + 1, OutcomeState::Done),
        ] {
            let script = json!({"id":id,"title":"Trial","revision":3,"review":{"url":link,"version":2,"sharedAt":at}});
            std::fs::write(&file, script.to_string()).unwrap();
            let result = wait();
            assert_eq!(result.state, expected);
            let detail = app
                .script
                .detail(&app, &store::data_dir(app.store.home()), script);
            assert_eq!(detail.get("shareFailed").is_some(), at == failed);
            if at > failed {
                assert_eq!(result.line, format!("{link} v2"));
            }
        }
        std::fs::write(
            dir.join("build.json"),
            json!({"finishedAt":failed+2,"error":"write failed"}).to_string(),
        )
        .unwrap();
        assert_eq!(wait().line, "write failed");
        app.script
            .set_share_state(|_| json!({"sharing":{"stage":"retrying"}}));
        assert_eq!(wait().line, "sharing Trial: retrying");
    }

    #[test]
    fn import_reports_progress_then_stops_for_a_question() {
        let mut state = json!({"short":"abc","import":{"state":"downloading","line":"fetching","done":1,"total":4}});
        assert_eq!(
            import_outcome(&state).unwrap().data.unwrap()["progress"],
            0.25
        );
        state["questions"] = json!([{"asks":"Skip?","id":"f","answers":"yes/no"}]);
        let answer = import_outcome(&state).unwrap();
        assert_eq!(answer.state, OutcomeState::Failed);
        assert_eq!(answer.line, "it asks: Skip? (edit answer abc f <yes/no>)");
        assert_eq!(
            import_outcome(&json!({"import":{"state":"done","total":1}}))
                .unwrap()
                .line,
            "imported: 1 file in and laid out"
        );
    }

    #[test]
    fn resumed_bytes_do_not_inflate_the_transfer_rate() {
        let waits = Waits::new(Weak::new());
        waits.note_upload_at("job", 500, 1_000, 1_000);
        waits.note_upload_at("job", 600, 1_000, 3_000);
        waits.note_upload_at("job", 550, 1_000, 3_001);
        let uploads = waits.uploads.lock();
        let meter = uploads.get("job").unwrap();
        assert_eq!(meter.progress(3_000).left_ms, Some(8_000));
        assert_eq!(meter.progress(70_000).left_ms, None);
        assert_eq!(meter.progress(3_000).done, 600);
    }

    #[tokio::test]
    async fn full_wait_follows_the_projects_live_uploads_and_their_failures() {
        let (_home, app) = app();
        let spec = Spec {
            what: "full".into(),
            project: Some("p".into()),
            since: now_ms(),
            ..Default::default()
        };
        let args = Map::from_iter([("version".to_owned(), json!(7))]);
        let en = app
            .jobs
            .begin("full", "p", args.clone(), "en", Some("uploading"));
        let fr = app.jobs.begin("full", "p", args, "fr", Some("uploading"));
        app.waits.note_upload(&en, 30, 100);
        app.waits.note_upload(&fr, 70, 100);
        app.waits.note_upload("other", 999, 1_000);
        let pending = check(&app, &spec).unwrap();
        assert_eq!(pending.state, OutcomeState::Pending);
        assert_eq!(pending.data.unwrap()["progress"], 0.5);
        app.jobs.settle(&fr, State::Done, None, None);
        assert_eq!(check(&app, &spec).unwrap().data.unwrap()["progress"], 0.3);
        app.waits.clear_upload(&en);
        assert_eq!(
            check(&app, &spec).unwrap().line,
            "the full-quality file going up"
        );
        app.jobs.settle(&en, State::Failed, Some("broken"), None);
        let failed = check(&app, &spec).unwrap();
        assert_eq!(failed.state, OutcomeState::Failed);
        assert!(failed.line.contains("broken"));
    }

    #[tokio::test]
    async fn completed_share_reads_its_url_and_latest_version() {
        let (_home, app) = app();
        reviews::update(&app, |state| {
            state.insert(
                "shared".into(),
                json!({"p":{"url":"review","versions":[{"n":3},{"n":1}]}}),
            );
        });
        let key = app
            .jobs
            .begin("share", "p", Map::new(), "", Some("publishing"));
        let spec = Spec {
            what: "review".into(),
            project: Some("p".into()),
            since: now_ms(),
            ..Default::default()
        };
        assert_eq!(check(&app, &spec).unwrap().line, "publishing");
        app.jobs.settle(&key, State::Done, None, None);
        let data = check(&app, &spec).unwrap().data.unwrap();
        assert_eq!(data["url"], "review");
        assert_eq!(data["version"], 3);
    }

    #[tokio::test]
    async fn reviewer_reply_reopens_the_wait_and_app_replies_do_not_delay_it() {
        let (_home, app) = app();
        reviews::update(&app, |state| {
            state.insert("shared".into(), json!({"p":{"url":"review"}}));
            state.insert(
                "notes".into(),
                json!({
                    "a":{"project":"p","id":"a","author":"Pat","status":"open","createdAt":1},
                    "b":{"project":"p","id":"b","parentId":"a","createdAt":12},
                    "c":{"project":"p","id":"c","parentId":"a","createdAt":18,"fromApp":true}
                }),
            );
        });
        let spec = Spec {
            what: "feedback".into(),
            project: Some("p".into()),
            since: 10,
            idle_ms: Some(10.0),
            ..Default::default()
        };
        assert_eq!(check_feedback(&app, &spec, 21).state, OutcomeState::Pending);
        let result = check_feedback(&app, &spec, 22);
        assert_eq!(result.state, OutcomeState::Done);
        let data = result.data.unwrap();
        assert_eq!(data["notes"], json!(["a"]));
        assert_eq!(data["url"], "review");
    }

    #[tokio::test]
    async fn clean_wait_follows_detection_and_live_removal_over_previous_results() {
        let (_home, app) = app();
        let spec = Spec {
            what: "clean".into(),
            project: Some("p".into()),
            since: now_ms(),
            ..Default::default()
        };
        let wait = || check(&app, &spec).unwrap();
        let scan = app
            .jobs
            .begin("clean", "p", Map::new(), "detect", Some("file 1"));
        let pending = wait();
        assert_eq!(pending.state, OutcomeState::Pending);
        assert_eq!(pending.data.unwrap()["job"], "clean:p:detect");
        app.jobs
            .settle(&scan, State::Failed, Some("no footage"), None);
        assert_eq!(wait().line, "the scan failed: no footage");
        app.jobs.begin("clean", "p", Map::new(), "detect", None);
        app.jobs.settle(&scan, State::Done, None, None);
        assert_eq!(wait().state, OutcomeState::Done);
        let removal = app.jobs.begin("clean", "p", Map::new(), "", None);
        assert_eq!(wait().data.unwrap()["job"], removal);
        app.jobs.settle(&removal, State::Done, None, None);
    }
}
