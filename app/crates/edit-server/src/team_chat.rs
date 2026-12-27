//! A team document holds a conversation and the lease on its current turn.
//! The document supplies its picture type, access rule, history limit and
//! notification title. Recheck access on every optimistic cloud retry.
use parking_lot::Mutex;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::jobs::{Job, TURN_RESUME_MS};
use crate::run_lease::{self, Running, Runs, Save};
use crate::team_docs::{now, number, Doc, Failure, Spec, TeamDocs};
use crate::App;

/// Who's asking, as a team document names them.
pub fn by(app: &App) -> String {
    app.accounts
        .creator()
        .map(|creator| creator.name)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Edit".to_owned())
}

// Give the cloud the first say on a lease. With no reply, work from the local copy.
const LEASE_SETTLE_MS: u64 = 15_000;

/// A whole number from any JSON number (JavaScript writes times as numbers, sometimes with a fraction).
pub fn whole<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    Ok(crate::team_docs::number(&Value::deserialize(deserializer)?).unwrap_or(0))
}

pub fn whole_opt<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<i64>, D::Error> {
    Ok(crate::team_docs::number(&Value::deserialize(deserializer)?))
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Turn<P> {
    pub role: String,
    #[serde(default)]
    pub text: String,
    #[serde(default, deserialize_with = "whole")]
    pub at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    #[serde(
        default,
        deserialize_with = "whole_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub worked_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<P>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub what: String,
    pub state: String,
    #[serde(default)]
    pub holder: String,
    #[serde(default)]
    pub by: String,
    #[serde(default, deserialize_with = "whole")]
    pub started_at: i64,
    #[serde(
        default,
        deserialize_with = "whole_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub renewed_at: Option<i64>,
    #[serde(
        default,
        deserialize_with = "whole_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub ended_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub said: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<Vec<Value>>,
}

impl Run {
    fn elsewhere(&self, machine: &str) -> bool {
        run_lease::held_elsewhere(
            &self.state,
            &self.holder,
            self.started_at,
            self.renewed_at,
            machine,
            now(),
        )
    }
}

pub fn stale(run: &Run) -> Run {
    if run_lease::going(&run.state) && run_lease::lapsed(run.started_at, run.renewed_at, now()) {
        Run {
            state: "stopped".to_owned(),
            error: Some(run_lease::stale_error(&run.holder)),
            ..run.clone()
        }
    } else {
        run.clone()
    }
}

pub trait Conversation: Doc {
    type Name: Send + 'static;
    type Picture: Default;
    fn name_for_notice(&self) -> Self::Name;
    fn image_id(&self, source: &str) -> Option<&str>;
    fn permitted(&self, grants: Option<&HashSet<String>>) -> bool;
    fn run(&mut self) -> &mut Option<Run>;
    const KEPT_TURNS: usize;
    fn chat(&mut self) -> &mut Vec<Turn<Self::Picture>>;
    fn append(&mut self, turn: Turn<Self::Picture>) {
        let chat = self.chat();
        chat.push(turn);
        chat.drain(..chat.len().saturating_sub(Self::KEPT_TURNS));
    }
}

type Notice<T> = Arc<Mutex<Option<<T as Conversation>::Name>>>;

pub(crate) fn text_of(value: &Value, field: &str) -> String {
    value
        .get(field)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

impl<S: Spec> TeamDocs<S>
where
    S::Doc: Conversation,
{
    /// The document may be held by a teammate even when there is no local job.
    /// Starting a turn checks again against the freshest copy.
    pub(crate) async fn held_elsewhere(self: &Arc<Self>, id: &str, machine: &str) -> bool {
        self.get(id)
            .await
            .ok()
            .flatten()
            .is_some_and(|(mut doc, _)| {
                doc.run().as_ref().is_some_and(|run| run.elsewhere(machine))
            })
    }

    /// Reserve locally before waiting for the cloud, land the previous result,
    /// then save the person's message and the new lease in one document change.
    /// Only a successful change may publish the restart record.
    pub(crate) async fn start_turn(
        self: &Arc<Self>,
        app: &Arc<App>,
        runs: &Runs,
        id: &str,
        what: &'static str,
        extra: impl IntoIterator<Item = (&'static str, Value)>,
        prepare: impl Fn(&mut S::Doc) -> Result<(String, Vec<<S::Doc as Conversation>::Picture>), Failure>
            + Send
            + Sync
            + 'static,
    ) -> Result<(String, String), Failure> {
        let started_at = now();
        let kind = runs.kind;
        let reserved = runs.reserve(id, started_at).ok_or_else(|| {
            Failure::Said(format!(
                "Claude is already working on this {kind}: wait for it, or stop it."
            ))
        })?;
        let owner = app.accounts.who();
        let who = by(app);
        if !run_lease::land(
            app,
            &runs.key(id),
            self.save_for(app, id, None),
            runs.area,
            1,
        )
        .await
        {
            return Err(Failure::Said(
                "The last turn is still saving. Try again once it finishes.".to_owned(),
            ));
        }
        let weak = Arc::downgrade(app);
        let run = Run {
            what: what.to_owned(),
            state: "queued".to_owned(),
            holder: app.machine.clone(),
            by: who.clone(),
            started_at,
            renewed_at: Some(started_at),
            step: Some("Waiting for a turn".to_owned()),
            ..Run::default()
        };
        self.change(
            id,
            &who,
            Arc::new(move |doc| {
                let app = weak
                    .upgrade()
                    .ok_or_else(|| Failure::Said("Edit is closing.".into()))?;
                if owner != app.accounts.who()
                    || !doc.permitted(app.store.signed.granted().as_deref())
                {
                    return Err(Failure::Said(format!(
                        "Reopen this {kind} with the right account to continue."
                    )));
                }
                if let Some(other) = doc.run().as_ref().filter(|r| r.elsewhere(&run.holder)) {
                    return Err(Failure::Said(format!(
                        "Claude is working on this {kind} on {}: wait for it there.",
                        other.holder
                    )));
                }
                let (text, images) = prepare(doc)?;
                *doc.run() = Some(run.clone());
                doc.append(Turn {
                    role: "you".to_owned(),
                    text,
                    at: now(),
                    by: Some(run.by.clone()),
                    images: (!images.is_empty()).then_some(images),
                    ..Turn::default()
                });
                Ok(true)
            }),
            Some(LEASE_SETTLE_MS),
        )
        .await?;
        let mut args: serde_json::Map<_, _> = extra
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect();
        args.insert("holder".to_owned(), app.machine.clone().into());
        args.insert("by".to_owned(), who.clone().into());
        args.insert("startedAt".to_owned(), started_at.into());
        if !what.is_empty() {
            args.insert("what".to_owned(), what.into());
        }
        app.jobs.begin(kind, id, args, "", Some("queued"));
        reserved.hand_off();
        Ok((app.machine.clone(), who))
    }

    /// Claim a job left by a restart only while the same turn still belongs
    /// to this machine, both before and after the cloud request.
    pub(crate) async fn reclaim(
        self: &Arc<Self>,
        app: &Arc<App>,
        runs: &Runs,
        job: &Job,
    ) -> Result<Option<(String, String)>, String> {
        if crate::files::now_ms().saturating_sub(job.updated_ms) > TURN_RESUME_MS {
            return Ok(None);
        }
        let field = |key: &str| {
            job.args
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let holder = field("holder");
        let by = field("by");
        let started_at = job.args.get("startedAt").and_then(number).unwrap_or(0);
        if !run_lease::can_resume(app, job, &holder, started_at) {
            return Ok(None);
        }
        let Some(reserved) = runs.reserve(&job.project, started_at) else {
            return Ok(None);
        };
        let ours = Arc::new(AtomicBool::new(false));
        let noted = Arc::clone(&ours);
        let me = holder.clone();
        let signed = app.store.signed.clone();
        self.change(
            &job.project,
            &by,
            Arc::new(move |doc| {
                noted.store(false, Ordering::Release);
                if !doc.permitted(signed.granted().as_deref()) {
                    return Ok(false);
                }
                let Some(run) = doc.run().as_mut().filter(|run| {
                    run.holder == me && run.started_at == started_at && run_lease::going(&run.state)
                }) else {
                    return Ok(false);
                };
                noted.store(true, Ordering::Release);
                run.state = "queued".to_owned();
                run.renewed_at = Some(now());
                run.step = Some("Waiting for a turn".to_owned());
                Ok(true)
            }),
            Some(LEASE_SETTLE_MS),
        )
        .await
        .map_err(|error| error.message())?;
        if !ours.load(Ordering::Acquire) || !run_lease::can_resume(app, job, &holder, started_at) {
            return Ok(None);
        }
        reserved.hand_off();
        Ok(Some((holder, by)))
    }

    /// Stop only the exact local turn that lost the cloud lease. Holding its
    /// handle here also prevents a late response from stopping a newer turn.
    pub(crate) fn renew(
        self: &Arc<Self>,
        app: &Arc<App>,
        runs: &Runs,
        id: &str,
        holder: &str,
        by: &str,
        running: &Arc<Running>,
    ) -> run_lease::Renewing {
        let docs = Arc::clone(self);
        let (id, holder, by) = (id.to_owned(), holder.to_owned(), by.to_owned());
        let running = Arc::clone(running);
        run_lease::renewing(
            app,
            &runs.key(&id),
            Arc::new(move || {
                let (docs, running) = (Arc::clone(&docs), Arc::clone(&running));
                let (id, holder, by) = (id.clone(), holder.clone(), by.clone());
                Box::pin(async move {
                    let me = holder.clone();
                    let started_at = running.started_at;
                    let (mut current, _) = docs
                        .change(
                            &id,
                            &by,
                            Arc::new(move |doc| {
                                let Some(run) = doc.run().as_mut().filter(|run| {
                                    run.holder == me
                                        && run.started_at == started_at
                                        && run_lease::going(&run.state)
                                }) else {
                                    return Ok(false);
                                };
                                run.renewed_at = Some(now());
                                Ok(true)
                            }),
                            None,
                        )
                        .await
                        .map_err(|error| error.message())?;
                    if current
                        .run()
                        .as_ref()
                        .is_some_and(|run| run.elsewhere(&holder))
                    {
                        running.cancel();
                    }
                    Ok(())
                })
            }),
            runs.area,
        )
    }

    pub(crate) fn save_for(
        self: &Arc<Self>,
        app: &Arc<App>,
        id: &str,
        named: Option<Notice<S::Doc>>,
    ) -> Save {
        let docs = Arc::clone(self);
        let weak = Arc::downgrade(app);
        let id = id.to_owned();
        Arc::new(move |ending| {
            let (docs, weak, id, named) =
                (Arc::clone(&docs), weak.clone(), id.clone(), named.clone());
            Box::pin(async move {
                let Some(app) = weak.upgrade() else {
                    return Ok(false);
                };
                docs.save_ending(&app, &id, ending, named).await
            })
        })
    }

    async fn save_ending(
        self: &Arc<Self>,
        app: &Arc<App>,
        id: &str,
        ending: Value,
        named: Option<Notice<S::Doc>>,
    ) -> Result<bool, String> {
        let saved = Arc::new(AtomicBool::new(false));
        let noted = Arc::clone(&saved);
        let by = text_of(&ending, "by");
        let signed = app.store.signed.clone();
        let changed = self
            .change(
                id,
                &by,
                Arc::new(move |doc| {
                    noted.store(false, Ordering::Release);
                    if !doc.permitted(signed.granted().as_deref()) {
                        return Ok(false);
                    }
                    let holder = text_of(&ending, "holder");
                    let state = text_of(&ending, "state");
                    let time = |key: &str| ending.get(key).and_then(number).unwrap_or(0);
                    let (started_at, ended_at) = (time("startedAt"), time("endedAt"));
                    if let Some(run) = doc.run() {
                        if run.holder != holder || run.started_at != started_at {
                            return Ok(false);
                        }
                        if run.ended_at == Some(ended_at) && run.state == state {
                            noted.store(true, Ordering::Release);
                            return Ok(false);
                        }
                        if !run_lease::going(&run.state) {
                            return Ok(false);
                        }
                    }
                    if let Some(named) = &named {
                        *named.lock() = Some(doc.name_for_notice());
                    }
                    let tools = ending
                        .get("tools")
                        .and_then(Value::as_array)
                        .filter(|tools| !tools.is_empty())
                        .cloned();
                    *doc.run() = Some(Run {
                        what: text_of(&ending, "what"),
                        state: state.clone(),
                        holder,
                        by: text_of(&ending, "by"),
                        started_at,
                        ended_at: Some(ended_at),
                        error: ending
                            .get("error")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned),
                        tools: tools.clone(),
                        ..Run::default()
                    });
                    if ending.get("interrupted").and_then(Value::as_bool) != Some(true) {
                        doc.append(Turn {
                            role: "claude".to_owned(),
                            text: text_of(&ending, "text"),
                            at: ended_at,
                            worked_ms: Some(time("workedMs")),
                            tools,
                            failed: (state == "failed" || state == "stopped").then_some(true),
                            ..Turn::default()
                        });
                    }
                    noted.store(true, Ordering::Release);
                    Ok(true)
                }),
                None,
            )
            .await;
        match changed {
            Ok(_) => Ok(saved.load(Ordering::Acquire)),
            Err(Failure::Missing(_)) => Ok(false),
            Err(error) => Err(error.message()),
        }
    }
}
