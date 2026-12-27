//! One waiting list per person, machine, workspace and document. The next turn
//! runs here even if the page closes. Opening the chat resumes a saved list.
//! The regular send paths still check permissions, uploads, versions and locks.
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::accounts::who::Who;
use crate::chat_queue::{Action, Message, Queue};
use crate::http::error::{bad, failed, ApiResult};
use crate::{diag, files, script, App};

#[derive(Default)]
pub(crate) struct Workers(Mutex<HashSet<PathBuf>>);

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Lane {
    Idea,
    Thumbnail,
    Script,
}

struct Chat {
    lane: Lane,
    id: String,
    owner: Who,
    path: PathBuf,
}

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new().route("/api/chat-queue/{lane}/{id}", get(read).post(change))
}

async fn read(
    State(app): State<Arc<App>>,
    Path(key): Path<(Lane, String)>,
) -> ApiResult<Json<Vec<Message>>> {
    request(app, key, None).await
}

async fn change(
    State(app): State<Arc<App>>,
    Path(key): Path<(Lane, String)>,
    Json(action): Json<Action>,
) -> ApiResult<Json<Vec<Message>>> {
    request(app, key, Some(action)).await
}

async fn request(
    app: Arc<App>,
    (lane, id): (Lane, String),
    action: Option<Action>,
) -> ApiResult<Json<Vec<Message>>> {
    let owner = app.accounts.who();
    let sub = match &owner {
        Who::Nobody => return Err(bad("Sign in to use the queue.")),
        Who::Unknown => None,
        Who::Person(sub) => Some(sub),
    };
    let name = Sha256::digest(json!([lane, id, sub]).to_string().as_bytes());
    let path = app
        .store
        .home()
        .join("chat-queues")
        .join(format!("{name:x}.json"));
    let chat = Arc::new(Chat {
        lane,
        id,
        owner,
        path,
    });
    chat.check(&app).await?;
    // Finish the command even when the client drops the response. A published
    // worker slot always has a matching task.
    tokio::spawn(async move {
        let (messages, start, steer) = chat
            .edit(&app, move |q, active| {
                if !*active {
                    q.recover();
                }
                let steer = action.map(|a| q.apply(a)).transpose()?.unwrap_or(false);
                let start = !*active && q.ready();
                *active |= start;
                Ok((q.pending.clone(), start, steer))
            })
            .await?;
        let stopped = if steer { chat.stop(&app) } else { Ok(()) };
        if start {
            tokio::spawn(chat.run(app));
        }
        stopped?;
        Ok(Json(messages))
    })
    .await
    .map_err(|e| failed(e.to_string()))?
}

pub(super) fn answer(
    result: Result<(), crate::team_docs::Failure>,
    failed: fn(crate::team_docs::Failure) -> crate::http::error::ApiError,
) -> ApiResult<()> {
    match result {
        Err(crate::team_docs::Failure::Said(message))
            if ["Write what", "Keep the message", "Claude is"]
                .iter()
                .any(|prefix| message.starts_with(prefix)) =>
        {
            Err(bad(message))
        }
        other => other.map_err(failed),
    }
}

impl Chat {
    fn here(&self, app: &App) -> bool {
        !app.cloud_media.stopping.load(Ordering::Acquire) && self.owner == app.accounts.who()
    }

    async fn check(&self, app: &Arc<App>) -> ApiResult<()> {
        match self.lane {
            Lane::Idea => super::ideas::guard_id(app, &self.id).await?,
            Lane::Thumbnail => super::thumbnails::guard(app)?,
            Lane::Script => app.script.check_for(app, &script::data_of(app), &self.id)?,
        }
        if !self.here(app) {
            return Err(bad("Reopen the chat to continue."));
        }
        Ok(())
    }

    // Serialize claims, cancellation and removal with the write, off the async
    // runtime. The last worker releases the slot in the same step as finding it empty.
    async fn edit<T: Send + 'static>(
        self: &Arc<Self>,
        app: &Arc<App>,
        f: impl FnOnce(&mut Queue, &mut bool) -> ApiResult<T> + Send + 'static,
    ) -> ApiResult<T> {
        let (chat, app) = (self.clone(), app.clone());
        tokio::task::spawn_blocking(move || {
            let mut workers = app.chat_workers.0.lock();
            let path = &chat.path;
            let mut active = workers.contains(path);
            let old: Queue = files::read_state(path)
                .map_err(failed)?
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| failed(format!("Can't read the chat queue: {e}")))?
                .unwrap_or_default();
            let mut q = old.clone();
            let result = f(&mut q, &mut active)?;
            if q != old {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir).map_err(|e| failed(e.to_string()))?;
                }
                let bytes = serde_json::to_vec(&q).map_err(|e| failed(e.to_string()))?;
                files::write_atomic(path, &bytes)
                    .map_err(|e| failed(format!("Can't save the chat queue: {e}")))?;
            }
            if active {
                workers.insert(path.clone());
            } else {
                workers.remove(path);
            }
            Ok(result)
        })
        .await
        .map_err(|e| failed(e.to_string()))?
    }

    fn stop(&self, app: &App) -> ApiResult<()> {
        if !self.here(app) {
            return Err(bad("Reopen the chat to continue."));
        }
        match self.lane {
            Lane::Idea => {
                app.ideas.runs.stop(&self.id);
            }
            Lane::Thumbnail => {
                app.thumbnails.runs.stop(&self.id);
            }
            Lane::Script => app.script.jobs.stop(&self.id).map_err(bad)?,
        }
        Ok(())
    }

    async fn send(&self, app: &Arc<App>, message: &Message) -> ApiResult<()> {
        self.check(app).await?;
        let files: Vec<_> = message.files.iter().map(|f| &f.landed).collect();
        match self.lane {
            Lane::Idea => {
                super::ideas::send_chat(app, &self.id, &message.text, Some(&json!(files))).await
            }
            Lane::Thumbnail => {
                super::thumbnails::send_chat(
                    app,
                    &self.id,
                    &message.text,
                    Some(&json!(files)),
                    message.version.clone(),
                )
                .await
            }
            Lane::Script => {
                let asked = script::scripting::Message {
                    files: files
                        .iter()
                        .filter_map(|f| f.get("upload")?.as_str().map(str::to_owned))
                        .collect(),
                    focus: message.focus.clone().unwrap_or(Value::Null),
                    ..script::scripting::Message::new(&message.text)
                };
                if asked.files.len() != files.len() {
                    return Err(bad("An attached file is missing."));
                }
                crate::script_agent::follow_up(app, &self.id, &asked)
                    .await
                    .map_err(bad)
            }
        }
    }

    async fn run(self: Arc<Self>, app: Arc<App>) {
        if let Err(error) = self.drain(&app).await {
            app.chat_workers.0.lock().remove(&self.path);
            diag::warn("chat", &error.message);
        }
    }

    async fn drain(self: &Arc<Self>, app: &Arc<App>) -> ApiResult<()> {
        loop {
            // A turn releases its slot after saving. Never sleep for an assumed duration.
            match self.lane {
                Lane::Idea => app.ideas.runs.finished(&self.id).await,
                Lane::Thumbnail => app.thumbnails.runs.finished(&self.id).await,
                Lane::Script => app.script.jobs.finished(&self.id).await,
            }
            let here = self.here(app);
            let next = self
                .edit(app, move |queue, active| {
                    let next = if here { queue.claim() } else { None };
                    *active = next.is_some();
                    Ok(next)
                })
                .await?;
            let Some(message) = next else { return Ok(()) };
            let failure = self.send(app, &message).await.err().map(|e| e.message);
            let more = self
                .edit(app, move |queue, active| {
                    queue.settle(&message.id, failure);
                    *active = queue.ready();
                    Ok(*active)
                })
                .await?;
            if !more {
                return Ok(());
            }
        }
    }
}
