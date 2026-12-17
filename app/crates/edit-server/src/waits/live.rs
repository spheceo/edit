//! The same local sources the dialogs read. CLI and watch checks run on blocking workers.
use super::*;
use crate::{
    effects::render,
    reviews,
    script::{store, store::text},
};

pub(super) struct Live(pub(super) Weak<App>);

fn script(data: &Path, id: &str) -> Option<Value> {
    store::read(&store::script_dir(data, id).ok()?).ok()
}

fn string(value: &Value, field: &str) -> Option<String> {
    value.get(field)?.as_str().map(str::to_owned)
}

fn note(row: &Value) -> Note {
    let created_at = row["createdAt"].as_u64().unwrap_or_default();
    Note {
        id: text(row, "id").into(),
        parent_id: string(row, "parentId"),
        status: text(row, "status").into(),
        from_app: row["fromApp"] == true,
        author: text(row, "author").into(),
        text: text(row, "text").into(),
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
                text(q, "asks"),
                text(state, "short"),
                text(q, "id"),
                text(q, "answers")
            ))
            .with(json!({"questions":state["questions"]})),
        );
    }
    let job = state.get("import").filter(|job| job.is_object())?;
    let total = job["total"].as_u64().unwrap_or_default();
    let line = text(job, "line");
    Some(match text(job, "state") {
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

impl Others for Live {
    fn script_title(&self, id: &str) -> Option<String> {
        let app = self.0.upgrade()?;
        string(&script(&store::data_dir(app.store.home()), id)?, "title")
    }

    fn script(&self, spec: &Spec) -> Outcome {
        let Some(app) = self.0.upgrade() else {
            return Outcome::none("server stopped");
        };
        let id = spec
            .script
            .as_deref()
            .or(spec.project.as_deref())
            .unwrap_or_default();
        let data = store::data_dir(app.store.home());
        let Some(body) = script(&data, id) else {
            return Outcome::none(format!("no script {id} (edit scripts lists them)"));
        };
        let title = text(&body, "title");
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
        let share = app.script.share_state(id);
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
        let recent = |at: &Value| {
            at.as_u64()
                .is_some_and(|at| at >= spec.since.saturating_sub(RECENT_MS))
        };
        let failure = share.get("shareFailed").unwrap_or(&Value::Null);
        if recent(&failure["at"]) {
            return Outcome::failed(format!("share failed: {}", text(failure, "error")));
        }
        let review = body.get("review").unwrap_or(&Value::Null);
        if job.get("finishedAt").is_some_and(recent) {
            let error = text(&job, "error");
            if !error.is_empty() {
                return Outcome::failed(error);
            }
            let proposals = body
                .get("proposals")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let mut line = one_line(text(&job, "report"));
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
        if recent(&review["sharedAt"]) {
            return Outcome::done(format!("{} v{}",text(review,"url"),review["version"])).with(json!({"url":review["url"],"version":review["version"],"revision":body.get("revision")}));
        }
        Outcome::none(format!(
            "no build, revision, or share of {title} is running or just ended"
        ))
    }

    fn import(&self, project: &str) -> Option<Outcome> {
        let app = self.0.upgrade()?;
        import_outcome(&crate::project_state::state_of(&app, project, &None, None)?)
    }

    fn notes(&self, spec: &Spec) -> Result<Notes, Outcome> {
        let app = self
            .0
            .upgrade()
            .ok_or_else(|| Outcome::none("server stopped"))?;
        let (review, items) = if let Some(id) = &spec.script {
            let data = store::data_dir(app.store.home());
            let body = script(&data, id).ok_or_else(|| Outcome::none(format!("no script {id}")))?;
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
            let state = reviews::read(&app);
            (
                state
                    .get("shared")
                    .and_then(|all| all.get(id))
                    .cloned()
                    .unwrap_or_default(),
                state
                    .get("notes")
                    .and_then(Value::as_object)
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

    fn shared(&self, project: &str) -> Option<Shared> {
        let app = self.0.upgrade()?;
        let state = reviews::read(&app);
        Some(Shared {
            url: state
                .get("shared")
                .and_then(|all| all.get(project))
                .and_then(|row| string(row, "url")),
            newest: reviews::newest_version(&app, project).and_then(|v| v.get("n")?.as_u64()),
        })
    }

    fn share_line(&self, project: &str) -> Option<String> {
        let app = self.0.upgrade()?;
        reviews::share_now(&app, project, None).0
    }

    fn cloud_review(&self, project: &str) -> Result<Option<CloudReview>, String> {
        let app = self.0.upgrade().ok_or("server stopped")?;
        if !app.cloud.enabled() {
            return Ok(None);
        }
        let runtime = tokio::runtime::Handle::try_current().map_err(|e| e.to_string())?;
        let review = runtime
            .block_on(app.cloud.query("reviews:get", &json!({"sourceId":project})))
            .map_err(|e| e.message())?;
        Ok(Some(CloudReview {
            url: string(&review, "url"),
            versions: review
                .get("versions")
                .and_then(Value::as_array)
                .map(|rows| {
                    rows.iter()
                        .filter_map(|v| {
                            Some(Version {
                                n: v.get("n")?.as_u64()?,
                                deleted: v["deleted"] == true,
                                meta: v["meta"].as_object().cloned().unwrap_or_default(),
                            })
                        })
                        .collect()
                }),
        }))
    }

    fn upload(&self, project: &str) -> Option<Upload> {
        let app = self.0.upgrade()?;
        let jobs = app.jobs.list_kind("full");
        let mut journals = app.cloud.upload_journals();
        journals.retain(|j| {
            jobs.iter().any(|job| {
                job.project == project
                    && job.live()
                    && job.args.get("key").and_then(Value::as_str) == Some(j.key.as_str())
            })
        });
        (!journals.is_empty()).then(|| Upload {
            done: journals.iter().map(|j| j.up).sum(),
            total: journals.iter().map(|j| j.size).sum(),
            left_ms: None,
        })
    }

    fn render_states(&self, project: &str) -> Vec<RenderState> {
        let Some(app) = self.0.upgrade() else {
            return Vec::new();
        };
        app.effects
            .needed(&app.store, project)
            .into_iter()
            .map(|one| {
                let state = match one.current {
                    Some(current) => app.effects.renders.state(project, &one.name, &current.key),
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

    fn rendering_projects(&self) -> Vec<String> {
        self.0
            .upgrade()
            .map(|app| app.effects.renders.busy_projects())
            .unwrap_or_default()
    }

    fn rendering_line(&self, project: &str, names: &[String]) -> Option<String> {
        let app = self.0.upgrade()?;
        let rows = render::under_way(&app);
        let lines: Vec<_> = rows
            .iter()
            .filter(|row| {
                row["project"] == project && names.iter().any(|name| name == text(row, "effect"))
            })
            .map(|row| {
                format!(
                    "{} rendering, {} of {} frames",
                    text(row, "effect"),
                    row["drawn"],
                    row["frames"]
                )
            })
            .collect();
        (!lines.is_empty()).then(|| lines.join("; "))
    }

    fn ensure_rendering(&self, project: &str, effect: Option<&str>) -> Result<(), String> {
        let app = self.0.upgrade().ok_or("server stopped")?;
        let runtime = tokio::runtime::Handle::try_current().map_err(|e| e.to_string())?;
        // Wait only for admission, so a refused cloud lease ends the wait with its reason.
        runtime
            .block_on(render::start_renders(
                &app,
                project,
                effect,
                render::Trigger::Manual { force: false },
            ))
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn graphics(&self, project: &str) -> Option<(String, Value)> {
        let app = self.0.upgrade()?;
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

    fn drawing(&self) -> Vec<String> {
        self.rendering_projects()
            .into_iter()
            .map(|id| format!("rendering effects for {id}"))
            .collect()
    }

    fn running(&self) -> Vec<String> {
        let Some(app) = self.0.upgrade() else {
            return Vec::new();
        };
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

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> (tempfile::TempDir, Arc<App>) {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        connect(&app);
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
        assert!(app.waits.others().drawing().is_empty());

        struct Refused;
        impl Others for Refused {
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
        app.waits.use_others(Arc::new(Refused));
        let result = render_project(&app, "p", None, true);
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
        app.script
            .set_share_state(|_| json!({"shareFailed":{"error":"offline","at":now_ms()}}));
        assert_eq!(wait().state, OutcomeState::Failed);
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
