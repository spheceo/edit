//! Archived scripts (script/archive.ts). A script's footage goes from the cloud to free space: the footage sweep's
//! archive (the relay's script-archive.ts: untouched 15 days, every recording told to come back), or Repack's page
//! before it. Its row says `archived: {at, by, freedBytes}`; when the cloud says so, this Mac deletes the script's
//! footage too: after the sweep's, only what the cloud named at the script's own keys (what the sweep took), so a
//! recording only this Mac has stays for the restore. The script, its transcripts, versions, chat and every other small
//! file stay, so it still lists and reads, read-only. A file from the Mac's disk outside the script's folder is never
//! touched.
//!
//! It comes back as it's opened, with nothing asked (`on_open` as the page says it has it open, and each `react`
//! round): only on the Mac working on it (its page open here and its lease ours, or the cloud keeping none), as
//! refetch.rs heals only on the Mac editing a project, so one Mac fetches and a teammate who only looks never downloads
//! anything. The restore (storage.rs `bring_back`) fetches the recordings from where they came from and makes the
//! preview again, and the archive comes off (`scripts:clearRestore` with `back`) only once the preview is here. When it
//! can't come back the page says why (`failure`), with Try again and Go on without it (`go_on`: the script back without
//! its footage); a try that failed isn't made again by itself for AGAIN_MS, nor at all when it can't change
//! (`settled`). `restore` set on Repack's page starts one on any Mac.
//!
//! `<data>/cloud/archive.json`: `{id: {archived, restore}}` as the pull heard it; `archive-local.json`: `{id:
//! {purgedFor, restoredFor, back, told, missing, failure, failedAt, settled, gone}}`, this Mac's side. `back`: restored
//! by a build that makes the preview again. Whether it's coming back is its job here (never kept on disk, so an Edit
//! that quits partway leaves nothing stuck). `settled`: the last try failed in a way trying again by itself won't
//! change (storage.rs `settled`), so it's tried again only when asked. `gone`: what the archive deleted from the cloud
//! that didn't come back, by its dead key, which no push names again. A `restoredFor` without `back` (nightly-139 or
//! before, whose restore couldn't make a compilation's preview) doesn't end the footage sweep's archive here, and the
//! relay keeps that archive too.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Map, Value};

use super::locks::{self, State};
use super::{cloud, jobs, storage, store};
use crate::cloud::SCRIPT_KEYS;
use crate::files::{now_ms, write_atomic};
use crate::{diag, App};

/// Who the relay's footage sweep says archived a script (script-archive-plan.ts `ARCHIVED_BY`).
pub const SWEEP: &str = "the footage sweep";
/// A restore that failed by itself isn't tried by itself again for this long.
const AGAIN_MS: u64 = 10 * 60_000;

fn states_path(data: &Path) -> PathBuf {
    data.join("cloud").join("archive.json")
}

fn local_path(data: &Path) -> PathBuf {
    data.join("cloud").join("archive-local.json")
}

fn read(path: &Path) -> Map<String, Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

fn change_local(data: &Path, id: &str, edit: impl FnOnce(&mut Map<String, Value>)) {
    let mut all = read(&local_path(data));
    let mut local = all
        .get(id)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    edit(&mut local);
    all.insert(id.to_owned(), Value::Object(local));
    let _ = std::fs::create_dir_all(data.join("cloud"));
    let _ = write_atomic(&local_path(data), Value::Object(all).to_string().as_bytes());
}

/// The rows' archive states, as the cloud's pull reads them.
pub fn keep_states(data: &Path, rows: &[Value]) {
    let set =
        |value: Option<&Value>| value.is_some_and(|one| !one.is_null() && one != &json!(false));
    let states: Map<String, Value> = rows
        .iter()
        .filter_map(|row| {
            let id = row.get("scriptId")?.as_str()?;
            (set(row.get("archived")) || set(row.get("restore"))).then(|| {
                (
                    id.to_owned(),
                    json!({"archived": row.get("archived").cloned().unwrap_or(Value::Null), "restore": row.get("restore").cloned().unwrap_or(Value::Null)}),
                )
            })
        })
        .collect();
    let path = states_path(data);
    let text = Value::Object(states).to_string();
    // Written only when it says something new.
    if std::fs::read_to_string(&path).ok().as_deref() == Some(text.as_str()) {
        return;
    }
    let _ = std::fs::create_dir_all(data.join("cloud"));
    let _ = write_atomic(&path, text.as_bytes());
}

fn archived_at(state: Option<&Value>) -> Option<f64> {
    state?.get("archived")?.get("at")?.as_f64()
}

fn archived_by(state: Option<&Value>) -> &str {
    state
        .and_then(|one| one.get("archived"))
        .and_then(|one| one.get("by"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn restored_for(local: Option<&Value>) -> Option<f64> {
    local?.get("restoredFor")?.as_f64()
}

fn flag(local: Option<&Value>, name: &str) -> bool {
    local.and_then(|one| one.get(name)) == Some(&json!(true))
}

/// Whether this Mac brought the archive `state` names back (a footage sweep's archive only by a build that makes the
/// preview again).
fn restored(state: Option<&Value>, local: Option<&Value>) -> bool {
    let Some(at) = archived_at(state) else {
        return false;
    };
    restored_for(local) == Some(at) && (flag(local, "back") || archived_by(state) != SWEEP)
}

/// Whether it may be tried by itself now: not after a failure a retry won't change (`settled`: what came back wasn't the
/// video, or it can't be fetched), nor within AGAIN_MS of one that may.
fn may_try(local: Option<&Value>, now: u64) -> bool {
    !flag(local, "settled") && !failed_lately(local, now)
}

/// Whether a try that failed is recent enough that it isn't made again by itself.
fn failed_lately(local: Option<&Value>, now: u64) -> bool {
    local
        .and_then(|one| one.get("failedAt"))
        .and_then(Value::as_f64)
        .is_some_and(|at| (now as f64) - at < AGAIN_MS as f64)
}

/// Whether the script is archived and not restored here since.
pub fn archived(data: &Path, id: &str) -> bool {
    let states = states_path(data);
    if !states.exists() {
        return false;
    }
    let all = read(&states);
    let state = all.get(id);
    archived_at(state).is_some() && !restored(state, read(&local_path(data)).get(id))
}

/// The script's archive, for the page to show, if it's archived: what it has to say only when the footage can't come
/// back (`failure`).
pub fn state(app: &App, data: &Path, id: &str) -> Option<Value> {
    let states = read(&states_path(data));
    let found = states.get(id);
    let at = archived_at(found)?;
    let all = read(&local_path(data));
    let local = all.get(id);
    if restored(found, local) {
        return None;
    }
    let archived = found.and_then(|one| one.get("archived"));
    // Its job here, never a mark kept on disk: one left by an Edit that quit partway would hold it forever.
    let restoring = app.script.jobs.running(id);
    let failure = local
        .and_then(|one| one.get("failure"))
        .filter(|_| !restoring)
        .cloned()
        .unwrap_or(Value::Null);
    Some(json!({
        "at": at,
        "by": archived_by(found),
        "freedBytes": archived.and_then(|one| one.get("freedBytes")).and_then(Value::as_f64).unwrap_or(0.0),
        "restoring": restoring,
        "failure": failure,
        "missing": local.and_then(|one| one.get("missing")).cloned().unwrap_or_else(|| json!([])),
    }))
}

/// Whether this Mac is the one working on the script, and so brings it back by itself: its page is open here and its
/// lease is ours (or the cloud keeps none).
fn works_here(app: &App, id: &str) -> bool {
    app.script.locks.open_here(id, &app.cloud_projects.timing())
        && matches!(app.script.locks.state(id), Some(State::Held | State::None))
}

/// Acts on archives and restores heard from the cloud: frees an archived script's footage here, restores one asked
/// back, and brings back one this Mac is working on.
pub fn react(app: &Arc<App>, data: &Path) {
    let now = now_ms();
    for (id, found) in read(&states_path(data)) {
        if app.script.working(&id) || !store::id_ok(&id) {
            continue;
        }
        let Ok(dir) = store::script_dir(data, &id) else {
            continue;
        };
        if !dir.exists() {
            continue;
        }
        let all = read(&local_path(data));
        let local = all.get(&id);
        let at = archived_at(Some(&found));
        if restored(Some(&found), local) {
            // Back here, and the cloud hasn't heard (the last word didn't get through): said again.
            if flag(local, "back")
                && local
                    .and_then(|one| one.get("told"))
                    .and_then(Value::as_f64)
                    != at
            {
                let (app, data, id) = (Arc::clone(app), data.to_path_buf(), id.clone());
                tokio::spawn(async move { clear_restore(&app, &data, &id).await });
            }
            continue;
        }
        if found.get("restore").is_some_and(Value::is_object) && may_try(local, now) {
            if let Err(error) = start_restore(app, data, &id) {
                diag::warn(
                    "script",
                    &format!(
                        "{}: its restore didn't start: {error}",
                        cloud::named(&id, "")
                    ),
                );
            }
            continue;
        }
        let purged_for = local
            .and_then(|one| one.get("purgedFor"))
            .and_then(Value::as_f64);
        // Restored here by a build before `back`: what came back isn't deleted again.
        if let Some(at) =
            at.filter(|at| purged_for != Some(*at) && restored_for(local) != Some(*at))
        {
            // The sweep took only the footage the cloud named at the script's own keys: only that goes here. A
            // recording only this Mac has (a joined case's, a compilation's copy) stays, for the restore to use.
            let freed = if archived_by(Some(&found)) == SWEEP {
                storage::purge_named(&dir, &own_footage(app, data, &id))
            } else {
                storage::purge(&dir)
            };
            diag::info(
                "script",
                &format!(
                    "{}: archived by {}; its footage deleted here ({} MB)",
                    cloud::named(&id, ""),
                    match archived_by(Some(&found)) {
                        "" => "Repack",
                        by => by,
                    },
                    freed / 1_000_000
                ),
            );
            change_local(data, &id, |one| {
                one.insert("purgedFor".to_owned(), json!(at));
            });
        }
        if at.is_some() && may_try(local, now) && works_here(app, &id) {
            if let Err(error) = start_restore(app, data, &id) {
                diag::warn(
                    "script",
                    &format!(
                        "{}: bringing it back didn't start: {error}",
                        cloud::named(&id, "")
                    ),
                );
            }
        }
    }
}

/// A script page here says it has `id` open: an archived one this Mac is working on starts coming back at once (its
/// lease asked for first when it isn't known yet).
pub async fn on_open(app: Arc<App>, id: String) {
    let data = super::data_of(&app);
    let due = {
        let (app, data, id) = (Arc::clone(&app), data.clone(), id.clone());
        tokio::task::spawn_blocking(move || {
            let local = read(&local_path(&data));
            let local = local.get(&id);
            store::id_ok(&id)
                && archived(&data, &id)
                && !app.script.working(&id)
                && may_try(local, now_ms())
        })
        .await
        .unwrap_or(false)
    };
    if !due || !locks::may_push(&app, &id, &cloud::lock_holder(&app)).await {
        return;
    }
    let _ = tokio::task::spawn_blocking(move || {
        if works_here(&app, &id) && archived(&data, &id) && !app.script.working(&id) {
            if let Err(error) = start_restore(&app, &data, &id) {
                diag::warn(
                    "script",
                    &format!(
                        "{}: bringing it back didn't start: {error}",
                        cloud::named(&id, "")
                    ),
                );
            }
        }
    })
    .await;
}

/// Restores the script: starts bringing its footage back.
pub fn start_restore(app: &Arc<App>, data: &Path, id: &str) -> Result<Value, String> {
    if !archived(data, id) {
        return Err("That script isn't archived.".to_owned());
    }
    let dir = store::script_dir(data, id).map_err(|error| error.message)?;
    let title = store::read(&dir)
        .map(|script| store::text(&script, "title").to_owned())
        .map_err(|error| error.message)?;
    let (working, data_owned, id_owned) = (Arc::clone(app), data.to_path_buf(), id.to_owned());
    // Nothing is written unless it starts: one that loses to a running job leaves the page as that job has it.
    app.script.jobs.start(
        data,
        id,
        &title,
        jobs::Work::restore(),
        move |job| async move { restore(&working, &data_owned, &id_owned, &job).await },
    )
}

/// The footage the cloud names for the script at its own keys (`SCRIPT_KEYS` + `scripts/<id>/`), as this Mac last synced it:
/// what the footage sweep's archive takes from R2.
fn own_footage(app: &App, data: &Path, id: &str) -> Vec<String> {
    let prefix = format!("{SCRIPT_KEYS}scripts/{id}/");
    app.script
        .sync
        .file_names(data, id)
        .into_iter()
        .filter(|name| storage::is_footage(name))
        .filter(|name| {
            app.script
                .sync
                .file_key(data, id, name)
                .is_some_and(|kept| kept.key.starts_with(&prefix))
        })
        .collect()
}

/// The script's footage the archive deleted from the cloud that isn't back here: each name and its dead key, which no
/// push names again (cloud.rs `carry_cloud_files`), so the row stops naming bytes that are gone.
fn gone_now(app: &App, data: &Path, id: &str) -> Map<String, Value> {
    let Ok(dir) = store::script_dir(data, id) else {
        return Map::new();
    };
    own_footage(app, data, id)
        .into_iter()
        .filter(|name| !dir.join(name).is_file())
        .filter_map(|name| {
            let key = app.script.sync.file_key(data, id, &name)?.key;
            Some((name, json!(key)))
        })
        .collect()
}

/// Names a push leaves out of the script's files when the cloud still has them at the key the archive deleted.
pub fn gone(data: &Path, id: &str) -> std::collections::HashMap<String, String> {
    read(&local_path(data))
        .get(id)
        .and_then(|one| one.get("gone"))
        .and_then(Value::as_object)
        .map(|all| {
            all.iter()
                .filter_map(|(name, key)| Some((name.clone(), key.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

/// Whether the preview is back, or the script never had one in the cloud.
fn preview_back(app: &App, data: &Path, id: &str) -> bool {
    app.script.sync.file_key(data, id, "proxy.mp4").is_none()
        || store::script_dir(data, id).is_ok_and(|dir| store::proxy_path(&dir).is_file())
}

/// Brings an archived script's footage back, as a job. One that can't come back is said on the page (`failure`), and
/// the archive stays.
async fn restore(app: &Arc<App>, data: &Path, id: &str, job: &jobs::Job) -> jobs::Outcome {
    {
        let (data, id) = (data.to_path_buf(), id.to_owned());
        let _ = tokio::task::spawn_blocking(move || {
            change_local(&data, &id, |local| {
                local.remove("restoring");
                local.insert("failure".to_owned(), Value::Null);
                local.insert("settled".to_owned(), Value::Null);
            });
        })
        .await;
    }
    let result = storage::bring_back(app, data, id, Some(job), false).await;
    let back = {
        let (app, data, id) = (Arc::clone(app), data.to_path_buf(), id.to_owned());
        tokio::task::spawn_blocking(move || preview_back(&app, &data, &id))
            .await
            .unwrap_or(false)
    };
    let failure = match &result {
        Err(error) => Some(
            format!(
                "The footage couldn't come back: {}",
                error.trim_end_matches('.')
            ) + ".",
        ),
        Ok(missing) if !back => Some(if missing.is_empty() {
            "The footage couldn't come back: the preview couldn't be made again.".to_owned()
        } else {
            format!(
                "{} can't come back, so the preview can't be made again.",
                missing.join(", ")
            )
        }),
        Ok(_) => None,
    };
    if let Some(why) = failure {
        let stopped = job.is_stopped();
        let local = {
            let (data, id, why) = (data.to_path_buf(), id.to_owned(), why.clone());
            tokio::task::spawn_blocking(move || {
                change_local(&data, &id, |local| {
                    local.insert("settled".to_owned(), json!(storage::settled(&why)));
                    local.insert("failure".to_owned(), json!(why));
                    local.insert("failedAt".to_owned(), json!(now_ms()));
                });
            })
        };
        let _ = local.await;
        diag::warn(
            "script",
            &format!(
                "{}: the footage didn't come back: {why}",
                cloud::named(id, "")
            ),
        );
        // Said on the page with what to do; a stop stays a stop.
        return if stopped {
            Err(jobs::STOPPED.to_owned())
        } else {
            Ok((why, 0.0))
        };
    }
    let missing = result.unwrap_or_default();
    let done = {
        let (app, data, id, missing) = (
            Arc::clone(app),
            data.to_path_buf(),
            id.to_owned(),
            missing.clone(),
        );
        tokio::task::spawn_blocking(move || mark_back(&app, &data, &id, &missing))
    };
    let _ = done.await;
    clear_restore(app, data, id).await;
    app.script.sync.sync_soon();
    Ok((
        if missing.is_empty() {
            "The footage is back.".to_owned()
        } else {
            format!("The footage is back but for {}.", missing.join(", "))
        },
        0.0,
    ))
}

/// This Mac's side of an archive it's done with: the footage back (`missing` aside), or the person going on without it.
/// What the archive deleted that isn't back is `gone`: the next push leaves it out, so the row names no dead key (a
/// share would wait on it, and the sweep would take the script again as if it had footage in the cloud).
fn mark_back(app: &App, data: &Path, id: &str, missing: &[String]) {
    let at = archived_at(read(&states_path(data)).get(id));
    let gone = gone_now(app, data, id);
    change_local(data, id, |local| {
        local.insert("restoredFor".to_owned(), json!(at));
        local.insert("back".to_owned(), json!(true));
        local.insert("purgedFor".to_owned(), Value::Null);
        local.remove("restoring");
        local.insert("missing".to_owned(), json!(missing));
        local.insert("failure".to_owned(), Value::Null);
        local.insert("failedAt".to_owned(), Value::Null);
        local.insert("settled".to_owned(), Value::Null);
        local.insert("gone".to_owned(), Value::Object(gone));
    });
}

/// The person goes on without the footage that can't come back: the script is theirs to change again, its preview as
/// it is (none, where it couldn't be made).
pub fn go_on(app: &Arc<App>, data: &Path, id: &str) -> Result<Value, String> {
    if !archived(data, id) {
        return Err("That script isn't archived.".to_owned());
    }
    if app.script.working(id) {
        return Err("Its footage is coming back now.".to_owned());
    }
    let dir = store::script_dir(data, id).map_err(|error| error.message)?;
    let missing: Vec<String> = app
        .script
        .sync
        .file_names(data, id)
        .into_iter()
        .filter(|name| storage::is_footage(name) && !dir.join(name).is_file())
        .collect();
    mark_back(app, data, id, &missing);
    let (app, data, id) = (Arc::clone(app), data.to_path_buf(), id.to_owned());
    tokio::spawn(async move {
        clear_restore(&app, &data, &id).await;
        app.script.sync.sync_soon();
    });
    Ok(json!({"ok": true}))
}

/// Tells the cloud the footage is back: Repack's row no longer asked back, and the archive off. A relay from before
/// `back` refuses it, and is told as it was. Kept (`told`) once it's heard.
async fn clear_restore(app: &Arc<App>, data: &Path, id: &str) {
    let mut heard = matches!(
        cloud::convex(
            app,
            "mutation",
            "scripts:clearRestore",
            json!({"scriptId": id, "back": true}),
        )
        .await,
        Ok(cloud::Answer::Ok(_))
    );
    if !heard {
        heard = matches!(
            cloud::convex(
                app,
                "mutation",
                "scripts:clearRestore",
                json!({"scriptId": id})
            )
            .await,
            Ok(cloud::Answer::Ok(_))
        );
    }
    if heard {
        let (data, id) = (data.to_path_buf(), id.to_owned());
        let _ = tokio::task::spawn_blocking(move || {
            let at = archived_at(read(&states_path(&data)).get(&id));
            change_local(&data, &id, |local| {
                local.insert("told".to_owned(), json!(at));
            });
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sweeps_archive_ends_here_only_once_the_preview_is_back() {
        let swept = json!({"archived": {"at": 5.0, "by": SWEEP}});
        let repack = json!({"archived": {"at": 5.0, "by": "Repack"}});
        let old = json!({"restoredFor": 5.0});
        let back = json!({"restoredFor": 5.0, "back": true});
        // nightly-139's restore said it was back without making a compilation's preview: the sweep's archive stays.
        assert!(!restored(Some(&swept), Some(&old)));
        assert!(restored(Some(&swept), Some(&back)));
        assert!(restored(Some(&repack), Some(&old)));
        // A later archive of the same script isn't the one restored.
        let again = json!({"archived": {"at": 9.0, "by": SWEEP}});
        assert!(!restored(Some(&again), Some(&back)));
        // A mark left on disk by an Edit that quit mid-restore never holds it; a failure a retry can't change does.
        assert!(may_try(Some(&json!({"restoring": true})), 1_000));
        assert!(!may_try(Some(&json!({"settled": true})), u64::MAX));
        assert!(!may_try(
            Some(&json!({"failedAt": 1_000.0})),
            1_000 + AGAIN_MS - 1
        ));
        assert!(may_try(
            Some(&json!({"failedAt": 1_000.0, "settled": null})),
            1_000 + AGAIN_MS
        ));
        assert!(failed_lately(
            Some(&json!({"failedAt": 1_000.0})),
            1_000 + AGAIN_MS - 1
        ));
        assert!(!failed_lately(
            Some(&json!({"failedAt": 1_000.0})),
            1_000 + AGAIN_MS
        ));
    }
}
