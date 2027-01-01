//! A team document holds a conversation and the lease on its current turn.
//! The document supplies its picture type, access rule, history limit and
//! notification title. Recheck access on every optimistic cloud retry.

use crate::mcp::scoped::{Server, Session};
use crate::run_lease::Ending;
use crate::team_turn::{self, Question};
use std::future::Future;
use std::path::PathBuf;
use tokio::sync::Semaphore;

use crate::fields::Fields as _;
use parking_lot::Mutex;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::jobs::{Job, TURN_RESUME_MS};
use crate::run_lease::{self, Running, Runs, Save};
use crate::team_docs::{now, number, Doc, Failure, TeamDocs};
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
    /// What the person changed on it themselves before sending this, for Claude (thumbnails/by_hand.rs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_hand: Option<String>,
}

pub(crate) const CHAT_FORMAT:&str="# The chat\nThe person reads your words as Markdown, and it shows pictures: ![what it is](a picture's file path or image id).";

/// The current request is sent separately. Each workspace chooses how far back to go.
pub(crate) fn recent<P>(chat: &[Turn<P>], limit: usize) -> Option<String> {
    use edit_formats::JoinText as _;
    let (_, before) = chat.split_last()?;
    let turns = before.get(before.len().saturating_sub(limit)..)?;
    if turns.is_empty() {
        return None;
    }
    let text = turns
        .iter()
        .map(|turn| {
            let who = if turn.role == "you" {
                turn.by.as_deref().unwrap_or("Producer")
            } else {
                "You (Claude)"
            };
            let by_hand = turn
                .by_hand
                .as_ref()
                .map(|one| format!("\n(What they had changed by hand before that:\n{one})"));
            format!("{who}: {}{}", turn.text, by_hand.unwrap_or_default())
        })
        .join_text("\n\n");
    Some(format!("# The conversation so far\n{text}"))
}

#[test]
fn the_current_request_is_never_repeated_in_team_history() {
    let turn = |role: &str, text: &str, by: Option<&str>| Turn::<String> {
        role: role.to_owned(),
        text: text.to_owned(),
        by: by.map(str::to_owned),
        ..Default::default()
    };
    let chat = [
        turn("you", "older", None),
        turn("you", "first", Some("Mary")),
        turn("reply", "second", None),
        turn("you", "third", None),
        turn("you", "now", None),
    ];
    assert_eq!(
        recent(&chat, 3).unwrap(),
        "# The conversation so far\nMary: first\n\nYou (Claude): second\n\nProducer: third"
    );
    assert_eq!(recent(&chat, 0), None);
    assert_eq!(recent(&chat[..1], 10), None);
    assert_eq!(recent::<String>(&[], 10), None);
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
    fn owns(&self, machine: &str, started: i64) -> bool {
        self.holder == machine && self.started_at == started && run_lease::going(&self.state)
    }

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
    fn permitted(&self, grants: Option<&HashSet<String>>) -> bool {
        crate::kinds::may_idea(self.workspace().unwrap_or_default(), self.channel(), grants)
    }
    fn run(&mut self) -> &mut Option<Run>;
    const KEPT_TURNS: usize;
    fn chat(&mut self) -> &mut Vec<Turn<Self::Picture>>;
    /// What people changed on it themselves since the last message, taken by the one it goes with.
    fn by_hand(&mut self) -> Option<String> {
        None
    }
    fn append(&mut self, mut turn: Turn<Self::Picture>) {
        if turn.role == "you" {
            turn.by_hand = self.by_hand();
        }
        let chat = self.chat();
        chat.push(turn);
        chat.drain(..chat.len().saturating_sub(Self::KEPT_TURNS));
    }
}

type Notice<T> = Arc<Mutex<Option<<T as Conversation>::Name>>>;

impl<S: Conversation> TeamDocs<S> {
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
        id: &str,
        what: &'static str,
        extra: impl IntoIterator<Item = (&'static str, Value)>,
        prepare: impl Fn(&mut S) -> Result<(String, Vec<S::Picture>), Failure> + Send + Sync + 'static,
    ) -> Result<(), Failure>
    where
        S: Workspace,
    {
        let (_, runs, _) = S::local(app);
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
        let input = S::request(&args)
            .ok_or_else(|| Failure::Said("This turn is missing its request.".into()))?;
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
        app.jobs.begin(kind, id, args, "", Some("queued"));
        let lease = Lease {
            running: reserved.hand_off(),
            what: what.to_owned(),
            by: who,
        };
        launch::<S>(app, id, lease, input, false);
        Ok(())
    }

    /// Claim a job left by a restart only while the same turn still belongs
    /// to this machine, both before and after the cloud request.
    async fn reclaim(
        self: &Arc<Self>,
        app: &Arc<App>,
        runs: &Runs,
        job: &Job,
    ) -> Result<Option<Lease>, String> {
        if crate::files::now_ms().saturating_sub(job.updated_ms) > TURN_RESUME_MS {
            return Ok(None);
        }
        let field = |key: &str| job.args.text(key).to_owned();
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
                let Some(run) = doc.run().as_mut().filter(|run| run.owns(&me, started_at)) else {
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
        .await?;
        if !ours.load(Ordering::Acquire) || !run_lease::can_resume(app, job, &holder, started_at) {
            return Ok(None);
        }
        Ok(Some(Lease {
            running: reserved.hand_off(),
            what: field("what"),
            by,
        }))
    }

    /// Stop only the exact local turn that lost the cloud lease. Holding its
    /// handle here also prevents a late response from stopping a newer turn.
    fn renew(
        self: &Arc<Self>,
        app: &Arc<App>,
        runs: &Runs,
        id: &str,
        by: &str,
        running: &Arc<Running>,
    ) -> run_lease::Renewing {
        let docs = Arc::clone(self);
        let (id, holder, by) = (id.to_owned(), app.machine.clone(), by.to_owned());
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
                                let Some(run) =
                                    doc.run().as_mut().filter(|run| run.owns(&me, started_at))
                                else {
                                    return Ok(false);
                                };
                                run.renewed_at = Some(now());
                                Ok(true)
                            }),
                            None,
                        )
                        .await?;
                    if current
                        .run()
                        .as_ref()
                        .is_none_or(|run| !run.owns(&holder, started_at))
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
        named: Option<Notice<S>>,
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
        named: Option<Notice<S>>,
    ) -> Result<bool, String> {
        let saved = Arc::new(AtomicBool::new(false));
        let noted = Arc::clone(&saved);
        let by = ending.text("by").to_owned();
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
                    let holder = ending.text("holder").to_owned();
                    let state = ending.text("state").to_owned();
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
                        .array("tools")
                        .filter(|tools| !tools.is_empty())
                        .cloned();
                    *doc.run() = Some(Run {
                        what: ending.text("what").to_owned(),
                        state: state.clone(),
                        holder,
                        by: ending.text("by").to_owned(),
                        started_at,
                        ended_at: Some(ended_at),
                        error: ending.nonempty("error").map(str::to_owned),
                        tools: tools.clone(),
                        ..Run::default()
                    });
                    if ending.boolean("interrupted") != Some(true) {
                        doc.append(Turn {
                            role: "claude".to_owned(),
                            text: ending.text("text").to_owned(),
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

/// Both fresh turns and restarts decode the job we save. A workspace supplies
/// its own inputs, scoped tools, prompt and definition of a finished answer.
pub(crate) trait Workspace: Conversation {
    const SERVER: Server;
    type Input: Send + 'static;
    fn local(app: &App) -> (&Arc<TeamDocs<Self>>, &Runs, &Semaphore);
    fn request(args: &serde_json::Map<String, Value>) -> Option<Self::Input>;
    fn turn(
        cx: &Context<'_, Self>,
        input: Self::Input,
    ) -> impl Future<Output = Result<Ending, String>> + Send;
    fn notify(app: &App, id: &str, what: &str, ending: &Ending, named: Option<Self::Name>);
}

pub(crate) struct Context<'a, S: Workspace> {
    pub app: &'a Arc<App>,
    pub id: &'a str,
    pub by: &'a str,
    pub running: &'a Running,
    pub carried: bool,
    pub what: &'a str,
    pub folder: PathBuf,
    docs: &'a Arc<TeamDocs<S>>,
}

impl<S: Workspace> Context<'_, S> {
    /// A late step must never replace a completed turn, or a newer turn on
    /// this same machine. Recheck against the copy returned by the cloud.
    pub async fn step(&self, text: &str) -> Result<S, String> {
        self.running.stop.check()?;
        *self.running.step.lock() = text.to_owned();
        let holder = self.app.machine.clone();
        let started = self.running.started_at;
        let signed = self.app.store.signed.clone();
        let text = text.to_owned();
        let (mut doc, _) = self
            .docs
            .change(
                self.id,
                self.by,
                Arc::new(move |doc| {
                    if !doc.permitted(signed.granted().as_deref()) {
                        return Ok(false);
                    }
                    let Some(run) = doc.run().as_mut().filter(|r| r.owns(&holder, started)) else {
                        return Ok(false);
                    };
                    run.state = "running".to_owned();
                    run.step = Some(text.clone());
                    Ok(true)
                }),
                None,
            )
            .await?;
        if !doc.permitted(self.app.store.signed.granted().as_deref())
            || !doc
                .run()
                .as_ref()
                .is_some_and(|r| r.owns(&self.app.machine, started))
        {
            self.running.cancel();
            return Err("This turn is no longer active.".into());
        }
        Ok(doc)
    }

    /// Keep the tools alive across retries, and revoke them before publishing
    /// any pictures. Only files from this turn's folder may be attached.
    pub async fn ask(
        &self,
        session: Arc<dyn Session>,
        question: impl FnOnce(String) -> Question + Send,
    ) -> Result<String, String> {
        let answer = {
            let grant = self.app.mcp.scoped.grant(S::SERVER, session)?;
            let url = format!(
                "http://127.0.0.1:{}/mcp/{}/{}",
                self.app.port(),
                S::SERVER.path(),
                grant.token
            );
            team_turn::ask_patiently(
                self.app,
                &question(url),
                &self.running.live,
                &self.running.stop,
            )
            .await?
        };
        let text = answer
            .text
            .unwrap_or_else(|| self.running.live.lock().text.clone());
        Ok(self
            .docs
            .place_pictures(
                self.app,
                self.id,
                text.trim(),
                std::slice::from_ref(&self.folder),
            )
            .await)
    }
}

fn launch<S: Workspace>(app: &Arc<App>, id: &str, lease: Lease, input: S::Input, carried: bool) {
    let app = Arc::clone(app);
    let id = id.to_owned();
    tokio::spawn(async move {
        let (docs, runs, slots) = S::local(&app);
        let Lease { running, by, what } = lease;
        let renewing = docs.renew(&app, runs, &id, &by, &running);
        let work = async {
            let _slot = tokio::select! {
                slot = slots.acquire() => slot.map_err(|_| "Edit is stopping.".to_owned())?,
                () = running.stop.wait() => return Ok(running.stopped_ending()),
            };
            if running.stop.stopped() {
                return Ok(running.stopped_ending());
            }
            let cache = app.store.cache_dir().join(runs.area);
            let folder = crate::blocking(move || crate::files::Scratch::new(&cache, "run-"))
                .await?
                .map_err(|e| format!("The run's folder: {e}"))?;
            let cx = Context::<S> {
                app: &app,
                docs,
                id: &id,
                by: &by,
                running: &running,
                what: &what,
                carried,
                folder: folder.path().to_owned(),
            };
            let result = S::turn(&cx, input).await;
            let _ = crate::spawn_blocking(move || drop(folder)).await;
            result
        };
        let ending = work
            .await
            .unwrap_or_else(|e| running.failure(runs.area, &id, e));
        drop(renewing);
        let named = Arc::new(Mutex::new(None));
        let save = docs.save_for(&app, &id, Some(Arc::clone(&named)));
        if runs.finish(&app, &id, &running, &ending, save).await && ending.state != "stopped" {
            S::notify(&app, &id, &what, &ending, named.lock().take());
        }
    });
}

struct Lease {
    running: Arc<Running>,
    what: String,
    by: String,
}

pub(crate) async fn resume<S: Workspace>(app: Arc<App>, job: Job) {
    let (docs, runs, _) = S::local(&app);
    let id = &job.project;
    let save = docs.save_for(&app, id, None);
    runs.resume(&app, &job, save, async {
        let Some(input) = S::request(&job.args) else {
            return Ok(false);
        };
        let Some(lease) = docs.reclaim(&app, runs, &job).await? else {
            return Ok(false);
        };
        crate::diag::info!(
            runs.area,
            "{id}: carrying on the turn the restart cut short"
        );
        launch::<S>(&app, id, lease, input, true);
        Ok(true)
    })
    .await;
}

pub(crate) fn message(text: &str, has_pictures: bool, empty: &str) -> Result<String, Failure> {
    let text = text.trim();
    if text.is_empty() && !has_pictures {
        return Err(Failure::Said(empty.to_owned()));
    }
    if text.chars().count() > 4000 {
        return Err(Failure::Said(
            "Keep the message under 4,000 characters.".into(),
        ));
    }
    Ok(text.to_owned())
}
