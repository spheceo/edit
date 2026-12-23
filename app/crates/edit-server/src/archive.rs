//! Archived projects (apps/server/src/archive.ts): a member archives an Edit
//! project on Repack's Projects page to free its big files; this machine,
//! hearing it (the cloud's list, read every 5 minutes), deletes the exports
//! Edit made for itself and the footage the cloud has whole
//! (cache_cleanup/archived.rs), keeping the project and what was paid to hear
//! and watch (`<home>/cloud/archived.json`). A restore (on Repack, or the
//! card's button) brings the footage back and tells the cloud it's back.
//!
//! Cleared footage: the footage sweep marks a project's row `footageCleared`
//! once it's been done and untouched for a while. Opening it brings the
//! footage back at once with nothing asked (`/api/projects/{id}/footage`,
//! `…/footage/back`): each source fetched again from where it came from
//! (refetch.rs), or from a link the person gave for it, the progress said as
//! an import's (`{type: "script", id, job}`, a row a source, a copy that stands
//! in for its file said on its row as `note`). It runs as a durable job (kind
//! `back`, jobs.rs): a restart carries it on.
//!
//! A source that doesn't come back holds up none of the others. It's said at
//! the top bar's cloud with why and tried again by itself (missing_media.rs),
//! without the progress over the picture (`quiet`). The cloud's mark stays
//! until every source is back or no clip uses the ones that aren't: footage is
//! never left behind by an answer (Dec 21: files a person went on without were
//! gone for good, their clips black and the export failing).
//!
//! The same job brings back what a live project's cloud lost, when someone
//! gives a link for it or presses Retry: those sources only.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::cloud_media;
use crate::diag;
use crate::files::{now_ms, write_atomic};
use crate::jobs::{Job, Resume, Resumers};
use crate::App;

/// The durable job footage is brought back in, one a project.
pub const BACK: &str = "back";

/// How often the cloud's list is read for archives and restores.
pub const POLL_MS: u64 = 300_000;
/// The first look, after the start.
const FIRST_POLL: Duration = Duration::from_secs(8);

/// What happened here to an archived project.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct Here {
    /// When it was archived here (its files freed).
    pub at: u64,
    /// Bytes freed on this machine.
    pub freed: u64,
    /// A restore under way, or why the last one failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restoring: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Media a restore couldn't bring back (from a disk).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lost: Option<Vec<String>>,
}

/// This server's archive work.
#[derive(Default)]
pub struct Archive {
    restoring: Mutex<HashSet<String>>,
    file: Mutex<()>,
    /// The projects whose footage is cleared, as the cloud last said.
    cleared: Mutex<HashMap<String, Value>>,
    /// Bringing footage back: each project's job, while it runs and once it's ended (until it's opened again).
    back_jobs: Mutex<HashMap<String, Value>>,
    started: AtomicBool,
}

fn file(home: &Path) -> PathBuf {
    home.join("cloud").join("archived.json")
}

/// The projects archived here, as `<home>/cloud/archived.json` has them.
pub fn archived(home: &Path) -> BTreeMap<String, Here> {
    std::fs::read_to_string(file(home))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn change(app: &App, edit: impl FnOnce(&mut BTreeMap<String, Here>)) {
    let home = app.store.home();
    let _held = app.archive.file.lock();
    let mut all = archived(home);
    edit(&mut all);
    let written = std::fs::create_dir_all(home.join("cloud")).and_then(|()| {
        write_atomic(
            &file(home),
            serde_json::to_string(&all).unwrap_or_default().as_bytes(),
        )
    });
    if let Err(error) = written {
        diag::warn("cloud", &format!("noting the archived projects: {error}"));
    }
}

/// Frees an archived project here (blocking): the exports Edit made for itself, never one someone saved
/// (exports/managed.rs), then its footage and previews. Bytes freed.
pub fn archive_here(app: &App, id: &str) -> u64 {
    let home = app.store.home();
    let mut freed = 0;
    for (record, _) in app.exports.list(home, id) {
        match app.exports.delete_managed(home, id, &record.path) {
            Ok(bytes) => freed += bytes.unwrap_or(0),
            Err(why) => diag::warn("cloud", &format!("archiving {id}: {}: {why}", record.path)),
        }
    }
    let here: HashSet<String> = archived(home).into_keys().collect();
    freed += cloud_media::archive_here(app, id, &here);
    change(app, |all| {
        all.insert(
            id.to_owned(),
            Here {
                at: now_ms(),
                freed,
                ..Here::default()
            },
        );
    });
    freed
}

/// Brings an archived project's footage back (once at a time per project), then tells the cloud it's back.
pub async fn restore(app: &Arc<App>, id: &str) {
    if !app.archive.restoring.lock().insert(id.to_owned()) {
        return;
    }
    change(app, |all| {
        if let Some(one) = all.get_mut(id) {
            one.restoring = Some(true);
            one.error = None;
        }
    });
    match cloud_media::restore_here(app, id).await {
        Ok(lost) => {
            if let Err(failure) = app
                .cloud
                .mutation("edit:clearRestore", &json!({ "projectId": id }))
                .await
            {
                diag::warn(
                    "cloud",
                    &format!("restore of {id}: telling the cloud: {}", failure.message()),
                );
            }
            change(app, |all| {
                all.remove(id);
            });
            let (app, owned) = (Arc::clone(app), id.to_owned());
            tokio::spawn(async move {
                let _ = cloud_media::ensure_local(&app, &owned).await;
            });
            diag::info(
                "cloud",
                &format!(
                    "{id}: restored{}",
                    if lost.is_empty() {
                        String::new()
                    } else {
                        format!("; can't come back: {}", lost.join(", "))
                    }
                ),
            );
        }
        Err(why) => {
            change(app, |all| {
                if let Some(one) = all.get_mut(id) {
                    one.restoring = Some(false);
                    one.error = Some(why.clone());
                }
            });
            diag::warn("cloud", &format!("restoring {id}: {why}"));
        }
    }
    app.archive.restoring.lock().remove(id);
}

fn present(value: Option<&Value>) -> bool {
    value.is_some_and(|value| !value.is_null())
}

/// One look at the cloud's list: archives freed here, restores asked for started, cleared footage known.
pub async fn poll(app: &Arc<App>) -> Result<(), String> {
    let rows = app
        .cloud
        .query("edit:listProjects", &json!({}))
        .await
        .map_err(|failure| failure.message())?;
    let here = archived(app.store.home());
    for row in rows.as_array().into_iter().flatten() {
        let Some(id) = row.get("projectId").and_then(Value::as_str) else {
            continue;
        };
        know(app, id, row.get("footageCleared"));
        let exists = {
            let (app, id) = (Arc::clone(app), id.to_owned());
            tokio::task::spawn_blocking(move || app.store.get(&id).is_some())
                .await
                .unwrap_or(false)
        };
        if !exists {
            continue;
        }
        let is_archived = present(row.get("archived"));
        let asked = present(row.get("restore"));
        let known = here.get(id);
        if is_archived && known.is_none() && !asked {
            let (app, id) = (Arc::clone(app), id.to_owned());
            let _ = tokio::task::spawn_blocking(move || archive_here(&app, &id)).await;
        }
        let restoring = known.is_some_and(|one| one.restoring == Some(true));
        if asked && known.is_some() && !restoring {
            let (app, id) = (Arc::clone(app), id.to_owned());
            tokio::spawn(async move { restore(&app, &id).await });
        }
        // Brought back from another machine: nothing archived here any more.
        if !is_archived && !asked && known.is_some() && !restoring {
            change(app, |all| {
                all.remove(id);
            });
            cloud_media::set_no_footage(app.store.home(), id, false);
        }
    }
    Ok(())
}

/// Follows archives and restores from the start, whenever the cloud is on.
pub fn start(app: &Arc<App>) {
    if app.archive.started.swap(true, Ordering::SeqCst) {
        return;
    }
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        tokio::time::sleep(FIRST_POLL).await;
        loop {
            let Some(app) = weak.upgrade() else {
                return;
            };
            if let Some(round) = app
                .cloud
                .enabled()
                .then(|| app.relay.outages.relay_poll())
                .flatten()
            {
                if let Err(why) = poll(&app).await {
                    if !round.quiet(&why) {
                        diag::warn("cloud", &format!("following archives: {why}"));
                    }
                }
            }
            drop(app);
            tokio::time::sleep(Duration::from_millis(POLL_MS)).await;
        }
    });
}

// ---------------------------------------------------------------------------
// Cleared footage, brought back.

fn know(app: &App, id: &str, value: Option<&Value>) {
    let given = value.filter(|value| {
        value.get("at").is_some_and(Value::is_number)
            && value.get("media").is_some_and(Value::is_array)
    });
    let mut cleared = app.archive.cleared.lock();
    match given {
        Some(value) => {
            cleared.insert(
                id.to_owned(),
                json!({ "at": value.get("at"), "media": value.get("media") }),
            );
        }
        None => {
            cleared.remove(id);
        }
    }
}

/// A project's cleared footage, as last heard; `None` when it isn't cleared.
pub fn cleared_of(app: &App, id: &str) -> Option<Value> {
    app.archive.cleared.lock().get(id).cloned()
}

/// Asks the cloud about `id` now (on opening); what it last said when it can't be reached.
pub async fn look_up(app: &App, id: &str) -> Option<Value> {
    if !app.cloud.enabled() {
        return None;
    }
    match app
        .cloud
        .query("edit:getProject", &json!({ "projectId": id }))
        .await
    {
        Ok(row) => know(app, id, row.get("footageCleared")),
        Err(failure) => diag::warn(
            "cloud",
            &format!(
                "{id}: asking whether its footage was cleared: {}",
                failure.message()
            ),
        ),
    }
    cleared_of(app, id)
}

/// Why `id`'s footage isn't the project's to keep in the cloud now (cleared, archived, a restore asked), asked of the
/// cloud afresh (what's heard is kept too); `None` when it is. `Err` when the cloud can't be asked: nothing assumed.
pub async fn footage_state(app: &App, id: &str) -> Result<Option<String>, String> {
    if !app.cloud.enabled() {
        return Err("the cloud is off".to_owned());
    }
    let row = app
        .cloud
        .query("edit:getProject", &json!({ "projectId": id }))
        .await
        .map_err(|failure| failure.message())?;
    know(app, id, row.get("footageCleared"));
    Ok(if present(row.get("footageCleared")) {
        Some("its footage was cleared".to_owned())
    } else if present(row.get("archived")) {
        Some("it's archived".to_owned())
    } else if present(row.get("restore")) {
        Some("its restore is under way".to_owned())
    } else {
        None
    })
}

fn finished(job: &Value) -> bool {
    matches!(
        job.get("state").and_then(Value::as_str),
        Some("done" | "failed")
    )
}

/// A single lock covers admission, progress and the final status. Publishing a
/// terminal state is the last write by this attempt, so a retry can immediately
/// reuse the same durable job key without the old worker crossing it off.
pub fn back_running(app: &App, id: &str) -> bool {
    app.archive
        .back_jobs
        .lock()
        .get(id)
        .is_some_and(|job| !finished(job))
}

/// Consume only the terminal status we actually observed.
pub fn back_job(app: &App, id: &str) -> Option<Value> {
    let mut jobs = app.archive.back_jobs.lock();
    let job = jobs.get(id)?;
    if finished(job) {
        jobs.remove(id)
    } else {
        Some(job.clone())
    }
}

pub(crate) struct BringBack {
    app: Arc<App>,
    id: String,
    ended: bool,
}

pub(crate) fn reserve_back(app: &Arc<App>, id: &str) -> Result<BringBack, String> {
    let mut jobs = app.archive.back_jobs.lock();
    if jobs.get(id).is_some_and(|job| !finished(job)) {
        return Err("Its footage is already coming back.".to_owned());
    }
    jobs.insert(
        id.to_owned(),
        json!({"state":"downloading","back":true,"files":[]}),
    );
    Ok(BringBack {
        app: app.clone(),
        id: id.to_owned(),
        ended: false,
    })
}

impl Drop for BringBack {
    fn drop(&mut self) {
        if !self.ended {
            self.app.archive.back_jobs.lock().remove(&self.id);
        }
    }
}

fn said(app: &App, id: &str, job: &Value) {
    app.archive
        .back_jobs
        .lock()
        .insert(id.to_owned(), job.clone());
    if job.get("quiet") == Some(&json!(true)) {
        return;
    }
    app.store
        .events
        .emit_value(&json!({ "type": "script", "id": id, "job": job }));
}

/// Brings `id`'s cleared footage back (one at a time a project): each source fetched again from where it came from, or
/// from the link in `replacements` given for it. Once every one a clip uses is back, the cloud's mark goes.
pub async fn bring_back(
    app: &Arc<App>,
    id: &str,
    replacements: &BTreeMap<String, String>,
) -> Result<(), String> {
    reserve_back(app, id)?.run(replacements).await
}

impl BringBack {
    pub(crate) async fn run(
        mut self,
        replacements: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        let app = &self.app;
        let id = self.id.as_str();
        let mut args = Map::new();
        args.insert("replacements".to_owned(), json!(replacements));
        let key = app.jobs.begin(BACK, id, args, "", Some("fetching again"));
        let result = bring_back_now(app, id, replacements, &key).await;
        // Ended either way: a source that didn't come back is tried again by missing_media.rs's own row.
        app.jobs.end(&key);
        let terminal = match &result {
            Ok(job) => job.clone(),
            Err(why) => {
                let mut job = back_job(app, id).unwrap_or_else(|| json!({"back":true,"files":[]}));
                set(&mut job, "state", json!("failed"));
                set(&mut job, "error", json!(why));
                job
            }
        };
        self.ended = true;
        said(app, id, &terminal);
        if result.is_err() && cleared_of(app, id).is_some() {
            crate::missing_media::keep_trying(app, id);
        }
        result.map(|_| ())
    }
}

/// The link given for `source`, as where to fetch it from; an error when it names nothing Edit fetches.
fn link_for(
    replacements: &BTreeMap<String, String>,
    source: &str,
) -> Result<Option<String>, String> {
    match replacements
        .get(source)
        .map(|url| url.trim())
        .filter(|url| !url.is_empty())
    {
        None => Ok(None),
        Some(url) => crate::refetch::of_link(url).map(Some).ok_or_else(|| {
            "That link isn't a Google Drive file, a YouTube video or a post.".to_owned()
        }),
    }
}

async fn bring_back_now(
    app: &Arc<App>,
    id: &str,
    replacements: &BTreeMap<String, String>,
    key: &str,
) -> Result<Value, String> {
    let read = || {
        let (app, id) = (Arc::clone(app), id.to_owned());
        async move {
            tokio::task::spawn_blocking(move || {
                let lost = crate::missing_media::lost_sources(app.store.home(), &id);
                app.store.get(&id).map(|live| (live.project, lost))
            })
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "no such project".to_owned())
        }
    };
    let (project, lost) = read().await?;
    // A cleared project's footage is all looked at; a live one's, only what's lost or has a link given for it.
    let cleared = look_up(app, id).await.is_some();
    let groups: Vec<(String, Vec<edit_core::Media>)> = cloud_media::footage_by_source(&project)
        .into_iter()
        .filter(|(source, media)| {
            cleared
                || replacements.contains_key(source)
                || media.iter().any(|one| {
                    one.cloud
                        .as_ref()
                        .is_some_and(|cloud| lost.contains(&cloud.source))
                })
        })
        .collect();
    let files: Vec<Value> = groups
        .iter()
        .map(|(source, media)| {
            let name = media
                .first()
                .map(|one| one.name.clone())
                .unwrap_or_default();
            json!({ "file": source, "name": name, "bytes": 0, "state": "queued" })
        })
        .collect();
    let mut job = json!({ "state": "downloading", "back": true, "files": files });
    // The rest came back already, and the person is working: tried again without covering the picture.
    if !lost.is_empty() || !replacements.is_empty() {
        set(&mut job, "quiet", json!(true));
    }
    said(app, id, &job);
    let count = groups.len();
    let mut outcomes: Vec<(edit_core::Media, Option<String>)> = Vec::new();
    for (at, (source, media)) in groups.iter().enumerate() {
        file_at(&mut job, at, "state", json!("downloading"));
        said(app, id, &job);
        let mut notes = Vec::new();
        let mut error = None;
        let link = link_for(replacements, source);
        for one in media {
            let back = match &link {
                Ok(link) => crate::refetch::bring(app, id, one, link.as_deref(), key, true).await,
                Err(why) => Err(why.clone()),
            };
            let why = match back {
                Ok(crate::refetch::Back::Same) => None,
                Ok(crate::refetch::Back::New(note)) => {
                    notes.push(note);
                    None
                }
                Err(why) => Some(why),
            };
            error = error.or_else(|| why.clone());
            outcomes.push((one.clone(), why));
        }
        app.jobs.progressed(key);
        match error {
            Some(why) => {
                diag::warn("cloud", &format!("{id}: {source} didn't come back: {why}"));
                file_at(&mut job, at, "state", json!("failed"));
                file_at(&mut job, at, "error", json!(why));
            }
            None => {
                file_at(&mut job, at, "state", json!("done"));
                if let Some(note) = notes.first() {
                    file_at(&mut job, at, "note", json!(note));
                }
            }
        }
        said(app, id, &job);
    }
    // What no clip uses holds nothing up: the edit as it is now, not as it was when this began.
    let (now, _) = read().await?;
    let used: HashSet<&str> = now
        .clips
        .iter()
        .filter_map(edit_core::Clip::media_id)
        .collect();
    let mut failed: Vec<(String, String)> = Vec::new();
    for (media, why) in &mut outcomes {
        if !used.contains(media.id.as_str()) {
            *why = None;
        }
        if let Some(why) = why {
            failed.push((media.name.clone(), why.clone()));
        }
    }
    crate::missing_media::came_back(app, id, outcomes).await;
    if let Some((name, why)) = failed.first() {
        let error = if failed.len() == 1 {
            format!("{name}: {why}")
        } else {
            format!("{} files couldn't be fetched.", failed.len())
        };
        set(&mut job, "state", json!("failed"));
        set(&mut job, "error", json!(error));
        return Ok(job);
    }
    if cleared {
        app.cloud
            .mutation("edit:clearRestore", &json!({ "projectId": id }))
            .await
            .map_err(|failure| failure.message())?;
        app.archive.cleared.lock().remove(id);
    }
    diag::info(
        "cloud",
        &format!("{id}: its footage is back ({count} sources)"),
    );
    set(&mut job, "state", json!("done"));
    let (app, id) = (Arc::clone(app), id.to_owned());
    tokio::spawn(async move {
        let _ = cloud_media::ensure_local(&app, &id).await;
    });
    Ok(job)
}

fn set(value: &mut Value, key: &str, to: Value) {
    if let Some(map) = value.as_object_mut() {
        map.insert(key.to_owned(), to);
    }
}

fn file_at(job: &mut Value, at: usize, key: &str, to: Value) {
    if let Some(file) = job
        .get_mut("files")
        .and_then(Value::as_array_mut)
        .and_then(|files| files.get_mut(at))
    {
        set(file, key, to);
    }
}

/// A bring-back a restart cut short, carried on while the cloud still says the footage is cleared, or a person gave a
/// link for some of it.
pub fn resumers(app: &Arc<App>) -> Resumers {
    let mut out: Resumers = HashMap::new();
    let weak = Arc::downgrade(app);
    out.insert(
        BACK.to_owned(),
        Arc::new(move |job: Job| {
            let weak = weak.clone();
            Box::pin(async move {
                let Some(app) = weak.upgrade() else {
                    return Err(Resume::Gone("Edit is stopping".to_owned()));
                };
                let id = job.project.clone();
                if app.store.get(&id).is_none() {
                    return Err(Resume::Gone("the project is gone".to_owned()));
                }
                let replacements: BTreeMap<String, String> = job
                    .args
                    .get("replacements")
                    .and_then(Value::as_object)
                    .into_iter()
                    .flatten()
                    .filter_map(|(source, url)| Some((source.clone(), url.as_str()?.to_owned())))
                    .collect();
                if replacements.is_empty() && look_up(&app, &id).await.is_none() {
                    return Err(Resume::Gone("its footage isn't cleared now".to_owned()));
                }
                tokio::spawn(async move {
                    if let Err(why) = bring_back(&app, &id, &replacements).await {
                        diag::warn(
                            "cloud",
                            &format!("{id}: bringing its footage back after a restart: {why}"),
                        );
                    }
                });
                Ok(())
            })
        }),
    );
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[tokio::test]
    async fn a_failed_restore_is_immediately_retryable_and_a_cancel_releases_its_slot() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let id = "missing";
        let first = reserve_back(&app, id).unwrap();
        assert!(back_running(&app, id));
        assert!(reserve_back(&app, id).is_err());
        assert!(first.run(&BTreeMap::new()).await.is_err());
        assert!(!back_running(&app, id));
        assert!(app.jobs.get(&crate::jobs::key_of(BACK, id, "")).is_none());
        let second = reserve_back(&app, id).unwrap();
        assert_eq!(back_job(&app, id).unwrap()["state"], "downloading");
        assert!(reserve_back(&app, id).is_err());
        drop(second);
        assert!(!back_running(&app, id));
        assert!(bring_back(&app, id, &BTreeMap::new()).await.is_err());
        assert_eq!(back_job(&app, id).unwrap()["state"], "failed");
        assert!(back_job(&app, id).is_none());
        app.jobs.stop();
    }

    #[test]
    fn here_reads_and_writes_as_bun_does() {
        let here: BTreeMap<String, Here> =
            serde_json::from_str(r#"{"p1-1":{"at":5,"freed":10,"restoring":true}}"#).unwrap();
        assert_eq!(here.get("p1-1").unwrap().restoring, Some(true));
        assert_eq!(
            serde_json::to_string(&here).unwrap(),
            r#"{"p1-1":{"at":5,"freed":10,"restoring":true}}"#
        );
    }
}
