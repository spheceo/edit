//! An edit's footage that isn't here: a file no longer on this machine with no cloud copy, footage the cloud lost (or a
//! sweep cleared) that couldn't be fetched back, and a script's file its import laid out without. The top bar's cloud
//! says each with why, how many clips it covers and when (MissingCloud.tsx), and there are two ways on: a link to the
//! same video, or asking the agent to close the gaps or cover them. Nothing goes on without footage: Edit tries again by
//! itself meanwhile (failure.rs's passing schedule, from one row a project in the job table, `media:<id>`), and an
//! export waits, until it's here or no clip uses it.
//!
//! Footage the cloud lost is noted as each fetch back fails (`<home>/cloud/footage-lost.json`, by its source: archive.rs
//! `bring_back` for a cleared project or one a person answered, refetch.rs `heal` for a live one) and crossed off as one
//! works. A note holds only for the copy it was made of, so one put right on another Mac is over here too. Dec 21: a
//! project's five files gone from the cloud were nowhere on screen, only black clips and an export that failed.
//!
//! An export (and a share's) asks the cloud's records first whether the originals it reads are there (`before_export`).
//! Gone ones are fetched back at once, as if a person had pressed Retry, whether or not the project is open, and the
//! export waits for them and then starts by itself. Dec 22: one edit's exports kept failing, each rendering until
//! it reached footage the cloud no longer had.
//!
//! A silent drive appears under `unavailable` and is checked again when the page polls. Its files aren't candidates for
//! a relink. Files gone on without before that answer was taken away (`<home>/footage-gone-without.json`) stay so.
//!
//!   GET  /api/projects/{id}/missing                  {used, missing: [{id, name, path, clips, at, asked?…}]}
//!   POST /api/projects/{id}/missing/retry            the same, after trying again
//!
//! Script placeholders are filled in place by project_script::refill.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use edit_core::{Clip, ClipContent, Media, Project};
use parking_lot::Mutex;
use regex::Regex;
use serde::{Deserialize, Serialize};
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

/// The media of `id` a person went on without, when Edit still offered it.
pub fn waived(home: &Path, id: &str) -> Vec<String> {
    read_waived(home).remove(id).unwrap_or_default()
}

/// Footage the cloud lost that didn't come back: why, and the copy that was gone.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
struct Lost {
    why: String,
    original: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proxy: Option<String>,
}

type LostBySource = BTreeMap<String, Lost>;

static LOST: Mutex<()> = Mutex::new(());

fn lost_file(home: &Path) -> std::path::PathBuf {
    home.join("cloud").join("footage-lost.json")
}

fn read_lost(home: &Path) -> BTreeMap<String, LostBySource> {
    std::fs::read(lost_file(home))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Notes how each of `media` came out of a fetch back: why it didn't, or `None`, it did (blocking). True when it's news.
fn note(home: &Path, id: &str, outcomes: &[(Media, Option<String>)]) -> Result<bool, String> {
    let _held = LOST.lock();
    let mut all = read_lost(home);
    let before = all.get(id).cloned().unwrap_or_default();
    let mut now = before.clone();
    for (media, why) in outcomes {
        let Some(cloud) = &media.cloud else {
            continue;
        };
        match why {
            Some(why) => {
                now.insert(
                    cloud.source.clone(),
                    Lost {
                        why: why.clone(),
                        original: cloud.original.clone(),
                        proxy: cloud.proxy.clone(),
                    },
                );
            }
            None => {
                now.remove(&cloud.source);
            }
        }
    }
    if now == before {
        return Ok(false);
    }
    if now.is_empty() {
        all.remove(id);
    } else {
        all.insert(id.to_owned(), now);
    }
    let path = lost_file(home);
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    }
    let text = serde_json::to_string(&all).map_err(|error| error.to_string())?;
    write_atomic(&path, text.as_bytes()).map_err(|error| error.to_string())?;
    Ok(true)
}

/// Keeps how a fetch back of `id`'s footage came out, tells the page, and tries again later what the edit still misses.
pub(crate) async fn came_back(app: &Arc<App>, id: &str, outcomes: Vec<(Media, Option<String>)>) {
    let (worker, own) = (Arc::clone(app), id.to_owned());
    let noted = tokio::task::spawn_blocking(move || {
        let news = note(worker.store.home(), &own, &outcomes)?;
        if worker
            .store
            .get(&own)
            .is_some_and(|live| !lost_media(worker.store.home(), &live.project).is_empty())
        {
            keep_trying(&worker, &own);
        }
        Ok::<bool, String>(news)
    })
    .await;
    match noted {
        Ok(Ok(true)) => app
            .store
            .events
            .emit_value(&json!({ "type": "footage-missing", "id": id })),
        Ok(Ok(false)) => {}
        Ok(Err(why)) => diag::warn("cloud", &format!("{id}: noting its lost footage: {why}")),
        Err(why) => diag::warn("cloud", &format!("{id}: noting its lost footage: {why}")),
    }
}

/// The sources of `id` noted as lost.
pub(crate) fn lost_sources(home: &Path, id: &str) -> HashSet<String> {
    read_lost(home)
        .remove(id)
        .unwrap_or_default()
        .into_keys()
        .collect()
}

/// The timeline's footage the cloud lost that didn't come back, each with why.
fn lost_media<'a>(home: &Path, project: &'a Project) -> Vec<(&'a Media, String)> {
    let Some(lost) = read_lost(home).remove(&project.id) else {
        return Vec::new();
    };
    let used = used_ids(project);
    project
        .media
        .iter()
        .filter(|media| used.contains(media.id.as_str()))
        .filter_map(|media| {
            let cloud = media.cloud.as_ref()?;
            let found = lost.get(&cloud.source)?;
            (found.original == cloud.original && found.proxy == cloud.proxy)
                .then(|| (media, found.why.clone()))
        })
        .collect()
}

/// How many clips `ours` picks out, and the seconds of the edit they cover: its pictures', or its sounds' when it has
/// none (a picture and its own sound are one clip to a person).
fn covers(project: &Project, ours: impl Fn(&Clip) -> bool) -> (usize, Vec<[f64; 2]>) {
    let found: Vec<&Clip> = project.clips.iter().filter(|clip| ours(clip)).collect();
    let pictures: Vec<&Clip> = found
        .iter()
        .copied()
        .filter(|clip| !matches!(clip.content, ClipContent::Audio { .. }))
        .collect();
    let mut clips = if pictures.is_empty() { found } else { pictures };
    clips.sort_by_key(|clip| clip.start);
    let mut spans: Vec<(i64, i64)> = Vec::new();
    for clip in &clips {
        match spans.last_mut() {
            Some((_, end)) if clip.start <= *end => *end = (*end).max(clip.end()),
            _ => spans.push((clip.start, clip.end())),
        }
    }
    let seconds = |frame: i64| (frame as f64 / project.fps() * 1000.0).round() / 1000.0;
    (
        clips.len(),
        spans
            .into_iter()
            .map(|(from, to)| [seconds(from), seconds(to)])
            .collect(),
    )
}

/// The media the timeline uses.
pub(crate) fn used_ids(project: &Project) -> HashSet<&str> {
    project
        .clips
        .iter()
        .filter_map(|clip| clip.media_id())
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

/// What the timeline plays whose file isn't here and that was never in the cloud (store.ts `missingMedia`).
pub fn missing_media(project: &Project) -> Vec<&Media> {
    let used = used_ids(project);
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

/// How many media the timeline uses, and those not here and not Edit's own: files gone from this machine, then footage the
/// cloud lost (`all`: those once gone on without too).
pub fn missing_of<'a>(home: &Path, project: &'a Project, all: bool) -> (usize, Vec<&'a Media>) {
    let used = used_ids(project);
    let left: HashSet<String> = if all {
        HashSet::new()
    } else {
        waived(home, &project.id).into_iter().collect()
    };
    let missing = missing_media(project)
        .into_iter()
        .filter(|media| !made_here(home, media) && !left.contains(&media.id))
        .chain(
            lost_media(home, project)
                .into_iter()
                .map(|(media, _)| media),
        )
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
    let used = used_ids(project);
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

/// How long an export's look at the cloud's records may take: past it the export goes on as if all were there.
const LOOK: std::time::Duration = std::time::Duration::from_secs(20);

/// Before an export of `edit` (the live edit, or a share's frozen one): the footage it uses that the cloud lost, noted
/// and fetched back in the background. The ids of what was gone; `edit` takes the live edit's copy of any put back
/// already as a new file.
pub(crate) async fn before_export(app: &Arc<App>, edit: &mut Project) -> Vec<String> {
    let id = edit.id.clone();
    if !app.cloud.enabled() || !crate::cloud_media::cloud_project(app, &id) {
        return Vec::new();
    }
    let used: HashSet<String> = used_ids(edit).into_iter().map(str::to_owned).collect();
    let footage: Vec<Media> = crate::cloud_media::footage_by_source(edit)
        .into_values()
        .flatten()
        .filter(|media| used.contains(&media.id))
        .collect();
    let gone = tokio::time::timeout(LOOK, crate::refetch::originals_gone(app, footage))
        .await
        .unwrap_or_default();
    let ids: Vec<String> = gone.iter().map(|media| media.id.clone()).collect();
    let live = take_live(app, edit, &ids).await;
    let Some(live) = live else {
        return ids;
    };
    let noted = {
        let (app, id) = (Arc::clone(app), id.clone());
        tokio::task::spawn_blocking(move || lost_sources(app.store.home(), &id))
            .await
            .unwrap_or_default()
    };
    // Only what the live edit still has is Edit's to fetch, and a note already there says more.
    let news: Vec<(Media, Option<String>)> = gone
        .into_iter()
        .filter(|media| {
            media.cloud.as_ref().is_some_and(|cloud| {
                !noted.contains(&cloud.source)
                    && live
                        .media(&media.id)
                        .is_some_and(|now| now.cloud.as_ref() == Some(cloud))
            })
        })
        .map(|media| (media, Some("Its copy in the cloud is gone.".to_owned())))
        .collect();
    if !news.is_empty() {
        diag::warn(
            "cloud",
            &format!(
                "{id}: {} of the files this export reads are gone from the cloud: fetching them back first",
                news.len()
            ),
        );
        came_back(app, &id, news).await;
    }
    fetch_lost(app, &id, &live, true).await;
    ids
}

/// `edit`'s media `ids` read from where the live edit has them now, when they came back as new files; the live edit.
pub(crate) async fn take_live(
    app: &Arc<App>,
    edit: &mut Project,
    ids: &[String],
) -> Option<Arc<Project>> {
    let (worker, id) = (Arc::clone(app), edit.id.clone());
    let live = tokio::task::spawn_blocking(move || worker.store.get(&id).map(|live| live.project))
        .await
        .ok()
        .flatten()?;
    for media in edit.media.iter_mut().filter(|one| ids.contains(&one.id)) {
        if let Some(now) = live.media(&media.id).filter(|now| now.cloud.is_some()) {
            media.path.clone_from(&now.path);
            media.cloud.clone_from(&now.cloud);
            media.origin.clone_from(&now.origin);
        }
    }
    Some(live)
}

/// What an export says while `count` files it needs are being fetched back.
pub(crate) fn coming_line(count: usize) -> String {
    format!(
        "The export starts once {} downloaded again",
        if count == 1 {
            "1 file is".to_owned()
        } else {
            format!("{count} files are")
        }
    )
}

/// What an export says while it waits for `names`.
pub(crate) fn waits_for(names: &[&str]) -> String {
    format!(
        "The export waits: {}. The cloud in the top bar says why: give a link to the same video there, or ask the agent to fix it.",
        line(names)
    )
}

/// Why an export of `project` waits, or `None` when its footage is all here (or was gone on without).
pub fn held(home: &Path, project: &Project) -> Option<String> {
    if let Some(why) = drive_hold(project) {
        return Some(format!("The export waits: {why}"));
    }
    let (_, missing) = missing_of(home, project, false);
    if missing.is_empty() {
        return None;
    }
    let names: Vec<&str> = missing.iter().map(|media| media.name.as_str()).collect();
    Some(waits_for(&names))
}

/// Why an export of `project` waits, as it says it when it's asked for (`held`, or what's being fetched back now).
pub(crate) fn held_now(app: &App, project: &Project) -> Option<String> {
    let home = app.store.home();
    if drive_hold(project).is_none() && crate::archive::back_running(app, &project.id) {
        let (_, missing) = missing_of(home, project, false);
        if !missing.is_empty() && missing.iter().all(|media| media.cloud.is_some()) {
            return Some(coming_line(missing.len()));
        }
    }
    held(home, project)
}

/// `project` as an export reads it: footage once gone on without plays nothing, each of its pictures an empty card of
/// the same length, its sound left out.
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
    if gone.is_empty()
        || !project
            .clips
            .iter()
            .any(|clip| clip.media_id().is_some_and(|id| gone.contains(id)))
    {
        return project.clone();
    }
    let mut out = project.clone();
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
    let used_ids = used_ids(&live.project);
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
                    let (clips, at) = covers(&live.project, |clip| {
                        clip.media_id() == Some(media.id.as_str())
                    });
                    rows.push(json!({"id": media.id, "name": media.name, "path": media.path, "clips": clips, "at": at, "asked": true}));
                }
            }
            Err(why) => unavailable.push(json!({
                "id": media.id, "name": media.name, "path": media.path, "why": why.to_string()
            })),
            _ => {}
        }
    }
    let lost = lost_rows(app, id, &live.project);
    // What cleared it isn't undone until its footage is back, or no clip uses what isn't (archive.rs).
    let cleared =
        crate::archive::cleared_of(app, id).is_some() && app.cloud_projects.holds_here(id);
    retry |= cleared || !lost.is_empty();
    rows.extend(lost);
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
        let cards = crate::project_state::cards_of(&live.project, &file);
        let (clips, at) = covers(&live.project, |clip| cards.contains(clip.id.as_str()));
        let mut row = json!({"id":ref_id,"name":name,"path":file,"clips":clips,"at":at,"asked":true,"link":true,"why":why});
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

/// The footage the cloud lost, a row a source (its excerpts together), as a link given for it names it. `coming`: it's
/// being fetched now. `asked`: Edit knows where it came from, so Retry is worth pressing.
fn lost_rows(app: &App, id: &str, project: &Project) -> Vec<Value> {
    let mut by_source: BTreeMap<String, Vec<(&Media, String)>> = BTreeMap::new();
    for (media, why) in lost_media(app.store.home(), project) {
        let source = media.cloud.as_ref().map_or("", |cloud| &cloud.source);
        let base = source.split('#').next().unwrap_or_default().to_owned();
        by_source.entry(base).or_default().push((media, why));
    }
    let back = crate::archive::back_running(app, id);
    by_source
        .into_iter()
        .filter_map(|(source, lost)| {
            let (first, why) = lost.first()?;
            let ids: HashSet<&str> = lost.iter().map(|(media, _)| media.id.as_str()).collect();
            let (clips, at) = covers(project, |clip| {
                clip.media_id().is_some_and(|media| ids.contains(media))
            });
            let mut row = json!({
                "id": format!("cloud:{source}"), "name": first.name, "path": source,
                "clips": clips, "at": at, "link": true, "why": why,
            });
            let coming = back
                || lost.iter().any(|(media, _)| {
                    media.cloud.as_ref().is_some_and(|cloud| {
                        app.jobs
                            .get(&crate::refetch::heal_key(id, &cloud.source))
                            .is_some_and(|job| job.state == State::Running)
                    })
                });
            let fields = row.as_object_mut()?;
            if coming {
                fields.insert("coming".to_owned(), json!(true));
            }
            if lost
                .iter()
                .any(|(media, _)| crate::refetch::fetchable(media))
            {
                fields.insert("asked".to_owned(), json!(true));
            }
            Some(row)
        })
        .collect()
}

/// Fetches again what the cloud lost of `id`, in the background: everything when a person asks (or a sweep cleared it),
/// else by itself what can come back the same.
async fn fetch_lost(app: &Arc<App>, id: &str, project: &Arc<Project>, asked: bool) {
    let lost: Vec<Media> = {
        let (app, project) = (Arc::clone(app), Arc::clone(project));
        tokio::task::spawn_blocking(move || {
            lost_media(app.store.home(), &project)
                .into_iter()
                .map(|(media, _)| media.clone())
                .collect()
        })
        .await
        .unwrap_or_default()
    };
    let here = app.cloud_projects.holds_here(id);
    let cleared = here && crate::archive::cleared_of(app, id).is_some();
    if cleared || (asked && !lost.is_empty()) {
        match crate::archive::reserve_back(app, id) {
            Ok(worker) => {
                let id = id.to_owned();
                tokio::spawn(async move {
                    if let Err(why) = worker.run(&BTreeMap::new()).await {
                        diag::warn("cloud", &format!("{id}: bringing its footage back: {why}"));
                    }
                });
            }
            Err(why) => diag::info("cloud", &format!("{id}: {why}")),
        }
    } else if here {
        for media in lost {
            crate::refetch::again(app, id, &media).await;
        }
    } else {
        // Not this Mac's to fetch now; another may have put it back.
        let mut back = Vec::new();
        for media in lost {
            if crate::refetch::is_back(app, &media).await {
                back.push((media, None));
            }
        }
        if !back.is_empty() {
            came_back(app, id, back).await;
        }
    }
}

/// Tries `id`'s missing footage again (`asked`: a person pressed Retry; an export waiting for it asks too), and later if
/// anything is still missing.
pub async fn try_again(app: &Arc<App>, id: &str, asked: bool) -> Option<Value> {
    let asked = asked || crate::cloud_media::recover::waiting(app, id);
    let live = app.store.get(id)?;
    let mut project = (*live.project).clone();
    crate::cloud_media::recover::check(app, &mut project).await;
    fetch_lost(app, id, &live.project, asked).await;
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
    let cleared =
        crate::archive::cleared_of(app, id).is_some() && app.cloud_projects.holds_here(id);
    if still.is_empty() && !cleared && gone.iter().all(|(_, _, why)| broken(why)) {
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
    if names.is_empty() {
        return Some(now);
    }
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
                try_again(&app, &project, false).await.ok_or_else(|| {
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
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]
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

    #[test]
    fn footage_not_here_holds_the_export_and_one_once_gone_on_without_stays_so() {
        let home = tempfile::tempdir().unwrap();
        let project: Project = serde_json::from_value(json!({
            "version": 1, "id": "p", "name": "P", "settings": {"width": 320, "height": 180, "fps": 30},
            "tracks": [{"id": "v1", "kind": "video", "name": "V1"}],
            "media": [{"id": "m1", "name": "CH03.avi", "path": "/nowhere/CH03.avi", "kind": "video",
                       "duration": 10.0, "width": 320, "height": 180, "fps": 30.0, "has_audio": false}],
            "clips": [{"id": "c1", "track": "v1", "start": 0, "duration": 30, "type": "video",
                       "media": "m1", "source_in": 0.0}]
        }))
        .unwrap();
        assert_eq!(
            held(home.path(), &project).as_deref(),
            Some("The export waits: 1 file didn't come in: CH03.avi. The cloud in the top bar says why: give a link to the same video there, or ask the agent to fix it.")
        );
        std::fs::write(
            home.path().join("footage-gone-without.json"),
            r#"{"p": ["m1"]}"#,
        )
        .unwrap();
        assert_eq!(held(home.path(), &project), None);
        let read = playable(home.path(), &project);
        assert_eq!(read.clips.len(), 1);
        assert!(read.clips[0].media_id().is_none());
    }

    #[test]
    fn footage_the_cloud_lost_holds_the_export_until_it_is_back_or_no_clip_uses_it() {
        let home = tempfile::tempdir().unwrap();
        let project = |clips: Value, proxy: &str| -> Project {
            serde_json::from_value(json!({
                "version": 1, "id": "p", "name": "P", "settings": {"width": 320, "height": 180, "fps": 30},
                "tracks": [{"id": "v1", "kind": "video", "name": "V1"}, {"id": "a1", "kind": "audio", "name": "A1"}],
                "media": [{"id": "m1", "name": "Cell.mp4", "path": "http://127.0.0.1/x", "kind": "video",
                           "duration": 10.0, "width": 320, "height": 180, "fps": 30.0, "has_audio": true,
                           "cloud": {"source": "drive:A#0-10", "original": "o", "proxy": proxy, "size": 1}}],
                "clips": clips
            }))
            .unwrap()
        };
        let clip = |id: &str, track: &str, start: i64, kind: &str| json!({"id": id, "track": track, "start": start, "duration": 30, "type": kind, "media": "m1", "source_in": 0.0});
        let edit = project(
            json!([
                clip("c1", "v1", 0, "video"),
                clip("s1", "a1", 0, "audio"),
                clip("c2", "v1", 30, "video"),
                clip("c3", "v1", 90, "video")
            ]),
            "x",
        );
        assert_eq!(held(home.path(), &edit), None);
        let lost = |why: Option<&str>| vec![(edit.media[0].clone(), why.map(str::to_owned))];
        assert!(note(home.path(), "p", &lost(Some("gone"))).unwrap());
        assert!(!note(home.path(), "p", &lost(Some("gone"))).unwrap());
        assert!(held(home.path(), &edit).unwrap().contains("Cell.mp4"));
        // Its sound is the same clip to a person; the times it covers are run together.
        assert_eq!(
            covers(&edit, |clip| clip.media_id() == Some("m1")),
            (3, vec![[0.0, 2.0], [3.0, 4.0]])
        );
        // No clip uses it, or another Mac made it a new copy: nothing's missing.
        assert_eq!(held(home.path(), &project(json!([]), "x")), None);
        let again = project(json!([clip("c1", "v1", 0, "video")]), "y");
        assert_eq!(held(home.path(), &again), None);
        assert!(note(home.path(), "p", &lost(None)).unwrap());
        assert_eq!(held(home.path(), &edit), None);
    }
}
