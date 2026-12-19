//! An edit's footage that isn't here (apps/server/src/missing_media.ts): a file no longer on this machine with no
//! cloud copy. The top bar's cloud says it with Retry now and Go on without it; Edit tries again by itself meanwhile
//! (failure.rs's passing schedule, from one row a project in the job table, `media:<id>`); export waits for it.
//! A silent drive appears under `unavailable` and is checked again when the
//! page polls. Its files aren't candidates for a relink or for going on without.
//! Going on without a file is remembered per file (`<home>/footage-gone-without.json`) and never asked again.
//!
//!   GET  /api/projects/{id}/missing                  {used, missing: [{id, name, path, asked?}]}
//!   POST /api/projects/{id}/missing/retry            the same, after trying again
//!   POST /api/projects/{id}/missing/{media}/without  the same, `media` gone on without
//!
//! Footage streamed from the cloud whose files the cloud lost is fetched again from where it came from by refetch.rs
//! (`heal`). Script placeholders are filled in place by project_script::refill.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use edit_core::{ClipContent, Media, Project};
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::diag;
use crate::failure::{self, Kind};
use crate::files::{now_ms, write_atomic};
use crate::jobs::{self, Job, Resume, Resumers, Settled, State};
use crate::App;

/// The row a project's missing footage waits in.
const KIND: &str = "media";
const STEP: &str = "trying again by itself";

fn waived_file(home: &Path) -> std::path::PathBuf {
    home.join("footage-gone-without.json")
}

fn read_waived(home: &Path) -> HashMap<String, Vec<String>> {
    std::fs::read(waived_file(home))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Map<String, Value>>(&bytes).ok())
        .map(|found| {
            found
                .into_iter()
                .filter_map(|(id, media)| {
                    let list = media.as_array()?;
                    Some((
                        id,
                        list.iter()
                            .filter_map(|one| one.as_str().map(str::to_owned))
                            .collect(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The media of `id` the person went on without.
pub fn waived(home: &Path, id: &str) -> Vec<String> {
    read_waived(home).remove(id).unwrap_or_default()
}

/// The media the timeline uses.
pub(crate) fn used_ids(project: &Project, start: i64, end: i64) -> HashSet<&str> {
    project
        .clips
        .iter()
        .filter(|clip| clip.start < end && clip.start + clip.duration > start)
        .flat_map(|clip| {
            let mut pictures: Vec<_> = project
                .clip_picture_spans(clip, start..end)
                .into_iter()
                .map(|(id, _)| id)
                .collect();
            if pictures.is_empty() {
                pictures.extend(clip.media_id());
            }
            pictures
        })
        .collect()
}

/// Whether a picture is a map shot's stand-in (broll.ts `isMapStandIn`).
pub fn is_map_stand_in(path: &str) -> bool {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("map-") && name.ends_with("-first.jpg"))
}

/// Whether `media` is something Edit makes for the edit rather than footage (a coded effect, a map shot or its
/// stand-in, smoothed slow motion, a strip with words taken out): Edit's to make again, never "didn't come in".
fn made_here(home: &Path, media: &Media) -> bool {
    static MADE_HERE: std::sync::LazyLock<Option<Regex>> =
        std::sync::LazyLock::new(|| Regex::new(r"^[^/]+/(?:effect-renders|maps|smooth)/").ok());
    if media.effect.is_some() || media.cleans.is_some() || is_map_stand_in(&media.path) {
        return true;
    }
    let own = format!("{}/", home.join("media").display());
    media
        .path
        .strip_prefix(&own)
        .is_some_and(|rest| MADE_HERE.as_ref().is_some_and(|made| made.is_match(rest)))
}

/// What the timeline plays whose file isn't here and that the cloud can't bring back (store.ts `missingMedia`).
pub fn missing_media(project: &Project) -> Vec<&Media> {
    missing_in(project, &used_ids(project, 0, project.duration()))
}

fn missing_in<'a>(project: &'a Project, used: &HashSet<&str>) -> Vec<&'a Media> {
    project
        .media
        .iter()
        .filter(|media| used.contains(media.id.as_str()))
        .filter(|media| {
            media.cloud.is_none()
                && crate::drives::present_blocking(Path::new(&media.path)).is_ok_and(|here| !here)
        })
        .collect()
}

/// How many media the timeline uses, and those not here and not Edit's own (`all`: those gone on without too).
pub fn missing_of<'a>(home: &Path, project: &'a Project, all: bool) -> (usize, Vec<&'a Media>) {
    let used = used_ids(project, 0, project.duration());
    let left: HashSet<String> = if all {
        HashSet::new()
    } else {
        waived(home, &project.id).into_iter().collect()
    };
    let missing = missing_in(project, &used)
        .into_iter()
        .filter(|media| !made_here(home, media) && !left.contains(&media.id))
        .collect();
    let count = project
        .media
        .iter()
        .filter(|media| used.contains(media.id.as_str()))
        .count();
    (count, missing)
}

/// "1 file didn't come in: CH03.avi", "3 files didn't come in: a.mp4, b.mp4 and c.mp4".
pub fn line(names: &[&str]) -> String {
    let listed = match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    format!(
        "{} {} didn't come in: {listed}",
        names.len(),
        if names.len() == 1 { "file" } else { "files" }
    )
}

/// A temporarily silent drive holds work without sending it into missing-file recovery.
pub(crate) fn drive_hold(project: &Project) -> Option<String> {
    drive_hold_in(project, &used_ids(project, 0, project.duration()))
}

fn drive_hold_in(project: &Project, used: &HashSet<&str>) -> Option<String> {
    project
        .media
        .iter()
        .filter(|media| used.contains(media.id.as_str()))
        .find_map(|media| {
            let path = Path::new(&media.path);
            crate::drives::drive_of(path)?;
            crate::drives::present_blocking(path)
                .err()
                .map(|why| why.to_string())
        })
}

/// Why an export of `project` waits, or `None` when its footage is all here (or gone on without).
pub fn held(home: &Path, project: &Project) -> Option<String> {
    held_for(home, project, 0, project.duration())
}

pub fn held_for(home: &Path, project: &Project, start: i64, end: i64) -> Option<String> {
    let used = used_ids(project, start, end);
    if let Some(why) = drive_hold_in(project, &used) {
        return Some(format!("The export waits: {why}"));
    }
    let without = waived(home, &project.id);
    let missing: Vec<_> = missing_in(project, &used)
        .into_iter()
        .filter(|media| !made_here(home, media) && !without.contains(&media.id))
        .collect();
    if missing.is_empty() {
        return None;
    }
    let names: Vec<&str> = missing.iter().map(|media| media.name.as_str()).collect();
    Some(format!(
        "The export waits: {}. Retry it at the cloud in the top bar, or go on without it there.",
        line(&names)
    ))
}

/// `project` as an export reads it: footage gone on without plays nothing (missing_media.ts `playable`): each of its
/// pictures an empty card of the same length, its sound left out.
pub fn playable(home: &Path, project: &Project) -> Project {
    let without: HashSet<String> = waived(home, &project.id).into_iter().collect();
    let gone: HashSet<&str> = project
        .media
        .iter()
        .filter(|media| {
            without.contains(&media.id)
                && crate::drives::present_blocking(Path::new(&media.path)).is_ok_and(|here| !here)
        })
        .map(|media| media.id.as_str())
        .collect();
    if gone.is_empty() {
        return project.clone();
    }
    let mut out = project.clone();
    // A waived original leaves only the copy's clean pictures. Evaluation
    // skips the video layer when the original is absent and keeps the copy's sound.
    out.media.retain(|media| !gone.contains(media.id.as_str()));
    out.clips = project
        .clips
        .iter()
        .filter_map(|clip| {
            let Some(media) = clip.media_id() else {
                return Some(clip.clone());
            };
            if !gone.contains(media) {
                return Some(clip.clone());
            }
            if !matches!(clip.content, ClipContent::Video { .. }) {
                return None;
            }
            let mut card = clip.clone();
            card.keyframes.clear();
            card.content = serde_json::from_value(json!({
                "type": "solid",
                "fill": [0, 0, 0, 0],
                "opacity": 0,
            }))
            .ok()?;
            Some(card)
        })
        .collect();
    out
}

fn key_of(id: &str) -> String {
    jobs::key_of(KIND, id, "")
}

/// Project `id`'s missing footage waits in the job table to be tried again by itself, its `tries` so far counted.
fn wait_to_try(app: &App, id: &str, tries: u64) -> Option<u64> {
    let key = key_of(id);
    if !app.jobs.get(&key).is_some_and(|job| job.live()) {
        app.jobs.begin(KIND, id, Map::new(), "", Some(STEP));
    }
    let at = failure::next_try(Kind::Passing, tries, now_ms(), None, false);
    let mut args = Map::new();
    args.insert("waiting_on".to_owned(), json!("passing"));
    args.insert("tries".to_owned(), json!(tries));
    app.jobs.settle_with(
        &key,
        State::Waiting,
        Settled {
            step: Some(STEP.to_owned()),
            retry_at: at,
            args,
            ..Settled::default()
        },
    );
    at
}

/// Project `id` has footage missing: tried again later by itself.
pub fn keep_trying(app: &App, id: &str) {
    if app.jobs.get(&key_of(id)).is_some_and(|job| job.live()) {
        return;
    }
    wait_to_try(app, id, 0);
}

/// Start recovery even when nobody has the project open to poll the top bar.
pub(crate) fn follow_unanswered(app: &App, id: &str) {
    if app.store.get(id).is_some_and(|live| {
        crate::project_state::unanswered_files(&live.project)
            .iter()
            .any(|(_, _, why)| !broken(why))
    }) {
        keep_trying(app, id);
    }
}

fn broken(why: &str) -> bool {
    failure::kind_of(&failure::Failure::new(why)) == Kind::Broken
}

/// Where `id`'s footage stands, as the top bar's cloud shows it (keys sorted, as stableStringify writes them); with
/// `follow`, missing footage is tried again by itself. `None`: no such project.
pub fn state(app: &App, id: &str, follow: bool) -> Option<Value> {
    let live = app.store.get(id)?;
    let home = app.store.home();
    let used_ids = used_ids(&live.project, 0, live.project.duration());
    let waived = waived(home, id);
    let mut rows = Vec::new();
    let mut unavailable = Vec::new();
    let mut used = 0;
    let mut retry = false;
    for media in &live.project.media {
        if !used_ids.contains(media.id.as_str()) {
            continue;
        }
        used += 1;
        match crate::drives::present_blocking(Path::new(&media.path)) {
            Ok(false) if media.cloud.is_none() && !made_here(home, media) => {
                retry = true;
                if !waived.contains(&media.id) {
                    rows.push(json!({"id": media.id, "name": media.name, "path": media.path, "asked": true}));
                }
            }
            Err(why) => unavailable.push(json!({
                "id": media.id, "name": media.name, "path": media.path, "why": why.to_string()
            })),
            _ => {}
        }
    }
    for (file, name, why) in crate::project_state::unanswered_files(&live.project) {
        let ref_id = format!("file:{file}");
        let path = Path::new(&file);
        if crate::drives::drive_of(path).is_some() {
            if let Err(why) = crate::drives::present_blocking(path) {
                unavailable
                    .push(json!({"id":ref_id,"name":name,"path":file,"why":why.to_string()}));
                continue;
            }
        }
        retry |= !broken(&why);
        let mut row =
            json!({"id":ref_id,"name":name,"path":file,"asked":true,"link":true,"why":why});
        if let (true, Some(fields)) = (broken(&why), row.as_object_mut()) {
            fields.insert("same".into(), json!(true));
        }
        rows.push(row);
    }
    if follow && retry {
        keep_trying(app, id);
    }
    let mut answer = json!({ "used": used, "missing": rows });
    if let Some(fields) = answer.as_object_mut().filter(|_| !unavailable.is_empty()) {
        fields.insert("unavailable".to_owned(), json!(unavailable));
    }
    Some(answer)
}

/// Tries `id`'s missing footage again: asked again, and tried later if anything is still missing.
pub async fn try_again(app: &Arc<App>, id: &str) -> Option<Value> {
    let live = app.store.get(id)?;
    let mut project = (*live.project).clone();
    crate::cloud_media::recover::check(app, &mut project).await;
    for (file, name, why) in crate::project_state::unanswered_files(&live.project) {
        if broken(&why) {
            continue;
        }
        let path = Path::new(&file);
        if crate::drives::drive_of(path).is_some() && crate::drives::present(path).await.is_err() {
            continue;
        }
        if let Err(error) = crate::project_script::refill::retry(app, id, &file).await {
            diag::warn(
                "cloud",
                &format!("{id}: {name} wasn't tried again: {error}"),
            );
        }
    }
    let (app, id) = (app.clone(), id.to_owned());
    tokio::task::spawn_blocking(move || after_retry(&app, &id))
        .await
        .ok()
        .flatten()
}

fn after_retry(app: &App, id: &str) -> Option<Value> {
    let live = app.store.get(id)?;
    let before = app
        .jobs
        .get(&key_of(id))
        .and_then(|job| job.args.get("tries").and_then(Value::as_u64));
    let now = state(app, id, false)?;
    let project = app
        .store
        .get(id)
        .map_or_else(|| Arc::clone(&live.project), |live| live.project);
    let (_, still) = missing_of(app.store.home(), &project, true);
    let gone = crate::project_state::unanswered_files(&project);
    if still.is_empty() && gone.iter().all(|(_, _, why)| broken(why)) {
        app.jobs.end(&key_of(id));
        return Some(now);
    }
    let tries = before.map_or(0, |tries| tries + 1);
    let at = wait_to_try(app, id, tries);
    let names: Vec<&str> = still
        .iter()
        .map(|media| media.name.as_str())
        .chain(gone.iter().map(|(_, name, _)| name.as_str()))
        .collect();
    diag::info(
        "cloud",
        &format!(
            "{id}: {}; tried again{}",
            line(&names),
            at.map_or_else(
                || " later".to_owned(),
                |at| format!(" at {}", jobs::iso(at))
            )
        ),
    );
    Some(now)
}

/// Why going on without `media` was refused.
pub enum Without {
    NoProject,
    NoMedia,
    Failed(String),
}

/// Exports `id` with `media`'s parts black (the person's answer): the export stops waiting for it.
pub fn go_without(app: &App, id: &str, media: &str) -> Result<(), Without> {
    let live = app.store.get(id).ok_or(Without::NoProject)?;
    if let Some(file) = media.strip_prefix("file:") {
        if file == "*" {
            return Err(Without::NoMedia);
        }
        let path = Path::new(file);
        if crate::drives::drive_of(path).is_some() {
            crate::drives::present_blocking(path)
                .map_err(|why| Without::Failed(why.to_string()))?;
        }
        return crate::project_script::refill::keep_black(app, id, file).map_err(Without::Failed);
    }
    let Some(found) = live.project.media(media) else {
        return Err(Without::NoMedia);
    };
    crate::drives::present_blocking(Path::new(&found.path))
        .map_err(|why| Without::Failed(why.to_string()))?;
    let home = app.store.home();
    let mut all = read_waived(home);
    let list = all.entry(id.to_owned()).or_default();
    if !list.iter().any(|one| one == media) {
        list.push(media.to_owned());
    }
    let ordered: Map<String, Value> = all
        .into_iter()
        .map(|(id, media)| (id, json!(media)))
        .collect();
    let text = serde_json::to_string_pretty(&ordered)
        .map_err(|error| Without::Failed(error.to_string()))?;
    write_atomic(&waived_file(home), text.as_bytes())
        .map_err(|error| Without::Failed(error.to_string()))?;
    diag::info(
        "cloud",
        &format!(
            "{id}: exporting with {}'s parts black, as asked; still trying to bring it in",
            found.name
        ),
    );
    Ok(())
}

/// What starts a project's tries again after a restart, or when its wait falls due.
pub fn resumers(app: &Arc<App>) -> Resumers {
    let weak = Arc::downgrade(app);
    let mut out: Resumers = HashMap::new();
    out.insert(
        KIND.to_owned(),
        Arc::new(move |job: Job| {
            let weak = weak.clone();
            Box::pin(async move {
                let Some(app) = weak.upgrade() else {
                    return Err(Resume::Gone("Edit is stopping".to_owned()));
                };
                let project = job.project.clone();
                if app.store.get(&project).is_none() {
                    return Err(Resume::Gone("the project is gone".into()));
                }
                try_again(&app, &project).await.ok_or_else(|| {
                    Resume::from("Couldn't check the project's missing media.".to_owned())
                })?;
                Ok(())
            })
        }),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_files_are_said_in_a_line() {
        assert_eq!(line(&["CH03.avi"]), "1 file didn't come in: CH03.avi");
        assert_eq!(
            line(&["a.mp4", "b.mp4", "c.mp4"]),
            "3 files didn't come in: a.mp4, b.mp4 and c.mp4"
        );
    }

    #[test]
    fn map_stand_ins_are_edits_own() {
        assert!(is_map_stand_in("/x/map-12-first.jpg"));
        assert!(!is_map_stand_in("/x/map-12.jpg"));
    }
}
