//! Archived scripts (script/archive.ts). Repack's page archives a script to free space: its server deletes the
//! footage on R2 and marks the script's row `archived: {at, by, freedBytes}`. When the cloud says so, this Mac deletes
//! the script's footage too; the script, its transcripts, versions, chat and every other small file stay, so it still
//! lists and reads, read-only. A file from the Mac's disk outside the script's folder is never touched.
//!
//! Restore (the banner's button, or `restore` set on Repack's page) brings the footage back (storage.rs `bring_back`)
//! as a job; what can't come back is listed as missing.
//!
//! `<data>/cloud/archive.json`: `{id: {archived, restore}}` as the pull heard it; `archive-local.json`: `{id:
//! {purgedFor, restoredFor, restoring, missing}}`, this Mac's side.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Map, Value};

use super::{cloud, jobs, storage, store};
use crate::files::write_atomic;
use crate::{diag, App};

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

fn restored_for(local: Option<&Value>) -> Option<f64> {
    local?.get("restoredFor")?.as_f64()
}

/// Whether the script is archived and not restored here since.
pub fn archived(data: &Path, id: &str) -> bool {
    let states = states_path(data);
    if !states.exists() {
        return false;
    }
    let Some(at) = archived_at(read(&states).get(id)) else {
        return false;
    };
    restored_for(read(&local_path(data)).get(id)) != Some(at)
}

/// The script's archive, for the page to show, if it's archived.
pub fn state(app: &App, data: &Path, id: &str) -> Option<Value> {
    let states = read(&states_path(data));
    let found = states.get(id);
    let at = archived_at(found)?;
    let all = read(&local_path(data));
    let local = all.get(id);
    if restored_for(local) == Some(at) {
        return None;
    }
    let archived = found.and_then(|one| one.get("archived"));
    let asked_back = found
        .and_then(|one| one.get("restore"))
        .is_some_and(Value::is_object);
    let restoring = local.and_then(|one| one.get("restoring")) == Some(&json!(true))
        || (app.script.jobs.running(id) && asked_back);
    Some(json!({
        "at": at,
        "by": archived.and_then(|one| one.get("by")).and_then(Value::as_str).unwrap_or(""),
        "freedBytes": archived.and_then(|one| one.get("freedBytes")).and_then(Value::as_f64).unwrap_or(0.0),
        "restoring": restoring,
        "missing": local.and_then(|one| one.get("missing")).cloned().unwrap_or_else(|| json!([])),
    }))
}

/// Acts on archives and restores heard from the cloud: frees an archived script's footage here, restores one asked
/// back.
pub fn react(app: &Arc<App>, data: &Path) {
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
        if at.is_some() && restored_for(local) == at {
            continue;
        }
        let restoring = local.and_then(|one| one.get("restoring")) == Some(&json!(true));
        if found.get("restore").is_some_and(Value::is_object) && !restoring {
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
        if let Some(at) = at.filter(|at| purged_for != Some(*at)) {
            let freed = storage::purge(&dir);
            diag::info(
                "script",
                &format!(
                    "{}: archived by {}; its footage deleted here ({} MB)",
                    cloud::named(&id, ""),
                    found
                        .get("archived")
                        .and_then(|one| one.get("by"))
                        .and_then(Value::as_str)
                        .unwrap_or("Repack"),
                    freed / 1_000_000
                ),
            );
            change_local(data, &id, |one| {
                one.insert("purgedFor".to_owned(), json!(at));
            });
        }
    }
}

/// Restores the script: starts bringing its footage back.
pub fn start_restore(app: &Arc<App>, data: &Path, id: &str) -> Result<Value, String> {
    if state(app, data, id).is_none() {
        return Err("That script isn't archived.".to_owned());
    }
    let dir = store::script_dir(data, id).map_err(|error| error.message)?;
    let title = store::read(&dir)
        .map(|script| store::text(&script, "title").to_owned())
        .map_err(|error| error.message)?;
    change_local(data, id, |local| {
        local.insert("restoring".to_owned(), json!(true));
    });
    let (working, data_owned, id_owned) = (Arc::clone(app), data.to_path_buf(), id.to_owned());
    let started = app.script.jobs.start(
        data,
        id,
        &title,
        jobs::Work::restore(),
        move |job| async move { restore(&working, &data_owned, &id_owned, &job).await },
    );
    if started.is_err() {
        change_local(data, id, |local| {
            local.insert("restoring".to_owned(), json!(false));
        });
    }
    started
}

/// Brings an archived script's footage back, as a job.
async fn restore(app: &Arc<App>, data: &Path, id: &str, job: &jobs::Job) -> jobs::Outcome {
    let missing = storage::bring_back(app, data, id, Some(job), false).await;
    change_local(data, id, |local| {
        local.insert("restoring".to_owned(), json!(false));
    });
    let missing = missing?;
    let at = archived_at(read(&states_path(data)).get(id));
    change_local(data, id, |local| {
        local.insert("restoredFor".to_owned(), json!(at));
        local.insert("purgedFor".to_owned(), Value::Null);
        local.insert("missing".to_owned(), json!(missing));
    });
    // Repack's row: no longer asked back, and the footage is here again.
    let _ = cloud::convex(
        app,
        "mutation",
        "scripts:clearRestore",
        json!({"scriptId": id}),
    )
    .await;
    app.script.sync.sync_soon();
    Ok((
        if missing.is_empty() {
            "The footage is back, and the transcripts as they were: nothing was heard again."
                .to_owned()
        } else {
            format!(
                "The footage is back, but not {}: it came from {}'s disk, and the archive deleted it.",
                missing.join(", "),
                app.machine
            )
        },
        0.0,
    ))
}
