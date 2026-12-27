//! Footage a script is missing (Sphe, Dec 21: "if we can find an alternate footage link we'll add it, if not then we
//! just go on without it and don't want it to block us"). It never holds the script up: it's edited, written, added to
//! and shared meanwhile, and the top bar's cloud says what's gone and takes a link to the same video.
//!
//! Archived scripts (script/archive.ts). A script's footage goes from the cloud to free space: the footage sweep's
//! archive (the relay's script-archive.ts: untouched for days, every recording told to come back), or Repack's page
//! before it. Its row says `archived: {at, by, freedBytes}`; when the cloud says so, this Mac deletes the script's
//! footage too: after the sweep's, only what the cloud named at the script's own keys (what the sweep took), so a
//! recording only this Mac has stays. The script, its transcripts, versions, chat and every other small file stay. A
//! file from the Mac's disk outside the script's folder is never touched.
//!
//! The archive comes off (`lift`) as the script is opened on the Mac working on it (its page open here and its lease
//! ours, or the cloud keeping none), so one Mac fetches and a teammate who only looks downloads nothing. The script
//! then syncs like any other, its row naming none of the dead keys (`gone`), and what's missing is kept beside it in
//! `footage-away.json` (`Away`, synced, so whichever Mac opens it next carries on). `restore` set on Repack's page lifts
//! it on any Mac.
//!
//! Its footage comes back behind it (`run`, storage.rs `come_back`, in `ScriptMode::footage`, never the script's own
//! job): the recordings from where they came from, and the preview made of them again. A recording that can't come back
//! plays black and silent for exactly as long as it was, so every word, cut and later recording stays where it is, and
//! is tried again by itself while the script is open: every AGAIN_MS when it may pass, every LATER_MS when it likely
//! won't, never when it can't change (`settled`). When it comes, or a link to the same video does (`ask`), it takes the
//! black's place. With nothing back and only trouble that passes (no connection), no black preview is made until
//! TRIES tries, or a job needs the preview now (`wait_back`).
//!
//! `<data>/cloud/archive.json`: `{id: {archived, restore}}` as the pull heard it; `archive-local.json`: `{id:
//! {purgedFor, restoredFor, back, told, failure, failedAt, wait, tries, settled, gone}}`, this Mac's side. `back`:
//! lifted by a build that makes the preview again. `gone`: what the archive deleted from the cloud, by its dead key,
//! which no push names again. A `restoredFor` without `back` (nightly-139 or before) doesn't end the footage sweep's
//! archive here, and the relay keeps that archive too.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::locks::{self, State};
use super::{cloud, jobs, scripting, sources, storage, store};
use crate::cloud::SCRIPT_KEYS;
use crate::files::{now_ms, write_atomic};
use crate::{diag, App};

/// Who the relay's footage sweep says archived a script (script-archive-plan.ts `ARCHIVED_BY`).
pub const SWEEP: &str = "the footage sweep";
/// Footage that didn't come for trouble that may pass isn't tried by itself again for this long.
const AGAIN_MS: u64 = 10 * 60_000;
/// Nor footage that likely won't come (taken down, not shared) for this long.
const LATER_MS: u64 = 6 * 60 * 60_000;
/// Tries that brought nothing back before the preview is made black rather than waited for.
const TRIES: u64 = 3;
/// What's missing, kept beside the script and synced with it.
const AWAY_FILE: &str = "footage-away.json";

/// A stretch of the footage that couldn't come back: black in the preview.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Gone {
    pub title: String,
    pub start_ms: f64,
    pub duration_ms: f64,
    pub why: String,
}

/// A script's footage that isn't back yet (`footage-away.json`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Away {
    /// All of it is back. Written rather than the file deleted: a file gone from the script's row stays on other Macs.
    pub back: bool,
    /// It had a preview, which is to be made again.
    pub preview: bool,
    /// What went, by its path in the folder, with its size.
    pub files: BTreeMap<String, u64>,
    pub gone: Vec<Gone>,
    /// Links given for stretches not tried yet, by where each starts (`slot`).
    pub links: BTreeMap<String, String>,
}

/// How a stretch is named in `Away::links` and by the page: where it starts, in whole ms.
pub fn slot(start_ms: f64) -> String {
    format!("{start_ms:.0}")
}

/// What of the script's footage isn't back, or `None` when nothing is missing.
pub fn away(dir: &Path) -> Option<Away> {
    let kept: Away =
        serde_json::from_str(&std::fs::read_to_string(dir.join(AWAY_FILE)).ok()?).ok()?;
    (!kept.back).then_some(kept)
}

/// One change to a script's `footage-away.json` at a time.
static AWAY: Mutex<()> = Mutex::new(());

fn change_away(dir: &Path, edit: impl FnOnce(&mut Away)) -> Result<Away, String> {
    let _one = AWAY.lock();
    let mut kept = away(dir).unwrap_or_default();
    let before = kept.clone();
    edit(&mut kept);
    if kept != before || !dir.join(AWAY_FILE).is_file() {
        let text = serde_json::to_string_pretty(&kept).map_err(|error| error.to_string())?;
        write_atomic(&dir.join(AWAY_FILE), text.as_bytes()).map_err(|error| error.to_string())?;
    }
    Ok(kept)
}

/// The stretches of the footage's clock that play black, in ms.
pub fn black_spans(dir: &Path) -> Vec<[f64; 2]> {
    away(dir)
        .into_iter()
        .flat_map(|away| away.gone)
        .map(|one| [one.start_ms, one.start_ms + one.duration_ms])
        .collect()
}

/// Whether any of `from`..`to` (ms) plays black.
pub fn black(spans: &[[f64; 2]], from: f64, to: f64) -> bool {
    spans.iter().any(|[start, end]| from < *end && to > *start)
}

/// `said` with the footage that's gone, as Edit's note after it, so the writer doesn't build on what nobody can see.
pub fn with_gone(said: String, dir: &Path) -> String {
    let titles: Vec<String> = away(dir)
        .into_iter()
        .flat_map(|away| away.gone)
        .map(|one| format!("“{}”", one.title))
        .collect();
    if titles.is_empty() {
        return said;
    }
    let (them, plays) = if titles.len() == 1 {
        ("it", "plays")
    } else {
        ("them", "play")
    };
    format!(
        "{}{}(Edit's note on the footage: {} can't be fetched any more and {plays} black, though the words are still in the transcript. Don't choose new clips from {them} unless you're asked to.)",
        said.trim(),
        if said.trim().is_empty() { "" } else { "\n\n" },
        titles.join(", "),
    )
}

fn states_path(data: &Path) -> PathBuf {
    data.join("cloud").join("archive.json")
}

fn local_path(data: &Path) -> PathBuf {
    data.join("cloud").join("archive-local.json")
}

/// Each archive file as last read, and its stamp then.
static READ: Mutex<BTreeMap<PathBuf, Stamped>> = Mutex::new(BTreeMap::new());
type Stamped = (String, Arc<Map<String, Value>>);

/// One of the archive files, read again only once it changed: the sync asks for every script, every 3 s (three reads
/// each for 241 scripts, Dec 25).
fn read(path: &Path) -> Arc<Map<String, Value>> {
    let stamp = crate::reviews::stamp_of(path);
    if let Some((was, kept)) = READ.lock().get(path) {
        if *was == stamp {
            return Arc::clone(kept);
        }
    }
    let Some(all) = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Map<String, Value>>(&text).ok())
        .map(Arc::new)
    else {
        // Not kept: a read that failed for a moment (no file handles left) is tried again at the next ask.
        return Arc::default();
    };
    if crate::reviews::stamp_of(path) == stamp {
        READ.lock()
            .insert(path.to_path_buf(), (stamp, Arc::clone(&all)));
    }
    all
}

/// One change to `archive-local.json` at a time.
static LOCAL: Mutex<()> = Mutex::new(());

fn change_local(data: &Path, id: &str, edit: impl FnOnce(&mut Map<String, Value>)) {
    let _one = LOCAL.lock();
    let mut all = Arc::unwrap_or_clone(read(&local_path(data)));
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
/// video, or it can't be fetched), nor within its `wait` of one that may.
fn may_try(local: Option<&Value>, now: u64) -> bool {
    let number = |name: &str| local.and_then(|one| one.get(name)).and_then(Value::as_f64);
    let wait = number("wait").unwrap_or(AGAIN_MS as f64);
    !flag(local, "settled") && number("failedAt").is_none_or(|at| (now as f64) - at >= wait)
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

/// What the page shows of the script's missing footage, or `None` when nothing is: whether it's coming now (`doing`, how
/// far it is), whether there's a preview to play meanwhile, and what couldn't come (`missing`, with why).
pub fn state(app: &App, data: &Path, id: &str, dir: &Path) -> Option<Value> {
    let archived = archived(data, id);
    let away = away(dir);
    if !archived && away.is_none() {
        return None;
    }
    let away = away.unwrap_or_default();
    let coming = app.script.footage.running(id);
    let missing: Vec<Value> = away
        .gone
        .iter()
        .map(|one| {
            let id = slot(one.start_ms);
            json!({
                "coming": coming && away.links.contains_key(&id),
                "id": id,
                "title": one.title,
                "startMs": one.start_ms,
                "durationMs": one.duration_ms,
                "why": one.why,
                "asked": storage::persons(&one.why),
            })
        })
        .collect();
    let doing = coming
        .then(|| app.script.footage.status(data, id))
        .flatten()
        .map(|status| store::text(&status, "stage").to_owned())
        .filter(|stage| !stage.is_empty());
    let preview =
        store::proxy_path(dir).is_file() || (!archived && preview_in_cloud(app, data, id));
    Some(
        json!({"archived": archived, "coming": coming, "doing": doing, "preview": preview, "missing": missing}),
    )
}

/// Whether this Mac is the one working on the script, and so brings its footage back by itself: its page is open here
/// and its lease is ours (or the cloud keeps none).
fn works_here(app: &App, id: &str) -> bool {
    app.script.locks.open_here(id, &app.cloud_projects.timing())
        && matches!(app.script.locks.state(id), Some(State::Held | State::None))
}

/// Deletes here, once an archive, the footage the archive took from the cloud.
fn free_here(app: &App, data: &Path, id: &str, dir: &Path) {
    let states = read(&states_path(data));
    let found = states.get(id);
    let Some(at) = archived_at(found) else {
        return;
    };
    let all = read(&local_path(data));
    let local = all.get(id);
    let purged_for = local
        .and_then(|one| one.get("purgedFor"))
        .and_then(Value::as_f64);
    // Restored here by a build before `back`: what came back isn't deleted again.
    if purged_for == Some(at) || restored_for(local) == Some(at) {
        return;
    }
    // The sweep took only the footage the cloud named at the script's own keys: only that goes here. A recording only
    // this Mac has (a joined case's, a compilation's copy) stays, for the preview to be made from.
    let freed = if archived_by(found) == SWEEP {
        storage::purge_named(dir, &own_footage(app, data, id))
    } else {
        storage::purge(dir)
    };
    diag::info(
        "script",
        &format!(
            "{}: archived by {}; its footage deleted here ({} MB)",
            cloud::named(id, ""),
            match archived_by(found) {
                "" => "Repack",
                by => by,
            },
            freed / 1_000_000
        ),
    );
    change_local(data, id, |one| {
        one.insert("purgedFor".to_owned(), json!(at));
    });
}

/// Acts on archives heard from the cloud: frees an archived script's footage here, and lifts the archive of one asked
/// back or that this Mac is working on.
pub fn react(app: &Arc<App>, data: &Path) {
    for (id, found) in Arc::unwrap_or_clone(read(&states_path(data))) {
        if app.script.working(&id) || !store::id_ok(&id) {
            continue;
        }
        let Ok(dir) = store::script_dir(data, &id) else {
            continue;
        };
        let at = archived_at(Some(&found));
        if !dir.exists() || at.is_none() {
            continue;
        }
        let all = read(&local_path(data));
        let local = all.get(&id);
        if restored(Some(&found), local) {
            // Lifted here, and the cloud hasn't heard (the last word didn't get through): said again.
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
        free_here(app, data, &id, &dir);
        if found.get("restore").is_some_and(Value::is_object) || works_here(app, &id) {
            carry_on(app, data, &id);
        }
    }
}

/// Lifts the script's archive if it has one, and starts what it's missing coming back; said when it can't.
fn carry_on(app: &Arc<App>, data: &Path, id: &str) {
    let started = if archived(data, id) {
        lift(app, data, id)
    } else {
        Ok(())
    }
    .and_then(|()| start_back(app, data, id));
    if let Err(error) = started {
        diag::warn(
            "script",
            &format!(
                "{}: bringing its footage back didn't start: {error}",
                cloud::named(id, "")
            ),
        );
    }
}

/// A script page here says it has `id` open (again and again while it does): on the Mac working on it, an archive comes
/// off at once and footage it's missing is tried when it's due (its lease asked for first when it isn't known yet).
pub async fn on_open(app: Arc<App>, id: String) {
    let data = super::data_of(&app);
    let due = {
        let (app, data, id) = (Arc::clone(&app), data.clone(), id.clone());
        move || {
            if !store::id_ok(&id) || app.script.working(&id) || app.script.footage.running(&id) {
                return false;
            }
            archived(&data, &id)
                || store::script_dir(&data, &id).is_ok_and(|dir| away(&dir).is_some())
                    && may_try(read(&local_path(&data)).get(&id), now_ms())
        }
    };
    if !tokio::task::spawn_blocking(due.clone())
        .await
        .unwrap_or(false)
        || !locks::may_push(&app, &id, &cloud::lock_holder(&app)).await
    {
        return;
    }
    let _ = tokio::task::spawn_blocking(move || {
        if works_here(&app, &id) && due() {
            carry_on(&app, &data, &id);
        }
    })
    .await;
}

/// Takes the archive off: the script syncs again, its row naming no dead key (a share would wait on it, and the sweep
/// would take the script again as if it had footage in the cloud), and what went is listed beside it to come back.
fn lift(app: &Arc<App>, data: &Path, id: &str) -> Result<(), String> {
    let dir = store::script_dir(data, id).map_err(|error| error.message)?;
    free_here(app, data, id, &dir);
    let went = gone_now(app, data, id, &dir);
    // First what's missing, then the archive off: a quit between the two only does this again.
    change_away(&dir, |away| {
        away.preview |= went.contains_key("proxy.mp4");
        away.files
            .extend(went.iter().map(|(name, kept)| (name.clone(), kept.size)));
        // Its preview is made again whole: which stretches are gone is found out again.
        if went.contains_key("proxy.mp4") {
            away.gone.clear();
        }
        away.back = away.files.is_empty();
    })?;
    let at = archived_at(read(&states_path(data)).get(id));
    let dead: Map<String, Value> = went
        .into_iter()
        .map(|(name, kept)| (name, json!(kept.key)))
        .collect();
    change_local(data, id, |local| {
        local.insert("restoredFor".to_owned(), json!(at));
        local.insert("back".to_owned(), json!(true));
        local.insert("purgedFor".to_owned(), Value::Null);
        local.insert("gone".to_owned(), Value::Object(dead));
        for old in ["restoring", "missing"] {
            local.remove(old);
        }
        forget_tries(local);
    });
    let (app, data, id) = (Arc::clone(app), data.to_path_buf(), id.to_owned());
    tokio::spawn(async move {
        clear_restore(&app, &data, &id).await;
        app.script.sync.sync_soon();
    });
    Ok(())
}

fn forget_tries(local: &mut Map<String, Value>) {
    for old in ["failure", "failedAt", "wait", "tries", "settled"] {
        local.remove(old);
    }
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

/// The script's footage the archive deleted from the cloud that isn't here: each name with its dead key, which no push
/// names again (cloud.rs `carry_cloud_files`), so the row stops naming bytes that are gone.
fn gone_now(app: &App, data: &Path, id: &str, dir: &Path) -> BTreeMap<String, cloud::Kept> {
    own_footage(app, data, id)
        .into_iter()
        .filter(|name| !dir.join(name).is_file())
        .filter_map(|name| {
            let kept = app.script.sync.file_key(data, id, &name)?;
            Some((name, kept))
        })
        .collect()
}

/// Names a push leaves out of the script's files when the cloud still has them at the key the archive deleted.
pub fn gone(data: &Path, id: &str) -> HashMap<String, String> {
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

/// Whether the cloud has the script's preview, by a key no archive deleted.
pub fn preview_in_cloud(app: &App, data: &Path, id: &str) -> bool {
    app.script
        .sync
        .file_key(data, id, "proxy.mp4")
        .is_some_and(|kept| {
            !kept.key.is_empty() && gone(data, id).get("proxy.mp4") != Some(&kept.key)
        })
}

/// Lists the script's preview as missing: the cloud named one that isn't there (storage.rs `preview_here`).
pub fn preview_lost(dir: &Path) -> Result<(), String> {
    change_away(dir, |away| {
        away.back = false;
        away.preview = true;
        away.gone.clear();
    })
    .map(|_| ())
}

/// Starts the script's missing footage coming back, unless it is already.
fn start_back(app: &Arc<App>, data: &Path, id: &str) -> Result<(), String> {
    let dir = store::script_dir(data, id).map_err(|error| error.message)?;
    if away(&dir).is_none() || app.script.footage.running(id) {
        return Ok(());
    }
    let title = store::read(&dir)
        .map(|script| store::text(&script, "title").to_owned())
        .map_err(|error| error.message)?;
    let (doing, data_in, id_in) = (Arc::clone(app), data.to_path_buf(), id.to_owned());
    app.script
        .footage
        .start(
            data,
            id,
            &title,
            jobs::Work::restore(),
            move |job| async move { run(&doing, &data_in, &id_in, &dir, &job).await },
        )
        .map(|_| ())
}

/// Brings back what's missing, again while links are given for more of it, and keeps how it went.
async fn run(app: &Arc<App>, data: &Path, id: &str, dir: &Path, job: &jobs::Job) -> jobs::Outcome {
    loop {
        job.check()?;
        let (before, tries) = {
            let (dir, data, id) = (dir.to_path_buf(), data.to_path_buf(), id.to_owned());
            tokio::task::spawn_blocking(move || {
                let tries = read(&local_path(&data))
                    .get(&id)
                    .and_then(|one| one.get("tries"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (away(&dir), tries)
            })
            .await
            .map_err(|error| error.to_string())?
        };
        let Some(before) = before else {
            return Ok(("The footage is back.".to_owned(), 0.0));
        };
        let must = || tries + 1 >= TRIES || app.script.footage_wanted.lock().contains_key(id);
        let result = storage::come_back(app, data, id, job, &before, &must).await;
        job.check()?;
        let kept = {
            let (dir, data, id) = (dir.to_path_buf(), data.to_path_buf(), id.to_owned());
            tokio::task::spawn_blocking(move || keep_result(&data, &id, &dir, &before, result))
                .await
                .map_err(|error| error.to_string())??
        };
        app.script.sync.sync_soon();
        match kept {
            Kept::Again => {}
            Kept::Done(said) => return Ok((said, 0.0)),
        }
    }
}

enum Kept {
    /// A link came meanwhile.
    Again,
    Done(String),
}

fn keep_result(
    data: &Path,
    id: &str,
    dir: &Path,
    before: &Away,
    result: Result<Vec<Gone>, String>,
) -> Result<Kept, String> {
    let failed = |local: &mut Map<String, Value>, why: &str, wait: u64, settled: bool| {
        local.insert("failure".to_owned(), json!(why));
        local.insert("failedAt".to_owned(), json!(now_ms()));
        local.insert("wait".to_owned(), json!(wait));
        local.insert("settled".to_owned(), json!(settled));
    };
    let name = cloud::named(id, "");
    match result {
        Err(why) => {
            diag::warn("script", &format!("{name}: its footage isn't back: {why}"));
            change_local(data, id, |local| {
                failed(local, &why, AGAIN_MS, false);
                let tries = local.get("tries").and_then(Value::as_u64).unwrap_or(0);
                local.insert("tries".to_owned(), json!(tries + 1));
            });
            Ok(Kept::Done(why))
        }
        Ok(gone) => {
            let after = change_away(dir, |away| {
                away.links
                    .retain(|slot, url| before.links.get(slot) != Some(url));
                away.gone.clone_from(&gone);
                away.back = gone.is_empty();
                if away.back {
                    *away = Away {
                        back: true,
                        ..Away::default()
                    };
                }
            })?;
            let said = gone
                .iter()
                .map(|one| format!("{}: {}", one.title, one.why))
                .collect::<Vec<_>>()
                .join("; ");
            change_local(data, id, |local| {
                forget_tries(local);
                if !gone.is_empty() {
                    let passing = gone.iter().any(|one| storage::passing(&one.why));
                    let settled = gone.iter().all(|one| storage::settled(&one.why));
                    failed(
                        local,
                        &said,
                        if passing { AGAIN_MS } else { LATER_MS },
                        settled,
                    );
                }
            });
            if gone.is_empty() {
                return Ok(Kept::Done("The footage is back.".to_owned()));
            }
            diag::warn(
                "script",
                &format!("{name}: plays black where footage is gone: {said}"),
            );
            Ok(if after.links.is_empty() {
                Kept::Done(said)
            } else {
                Kept::Again
            })
        }
    }
}

/// Counts who needs a script's preview now: while any does, it's made black where nothing came rather than waited for.
struct Wanted<'a>(&'a App, String);
impl<'a> Wanted<'a> {
    fn new(app: &'a App, id: &str) -> Self {
        *app.script
            .footage_wanted
            .lock()
            .entry(id.to_owned())
            .or_default() += 1;
        Self(app, id.to_owned())
    }
}
impl Drop for Wanted<'_> {
    fn drop(&mut self) {
        let mut all = self.0.script.footage_wanted.lock();
        if let Some(count) = all.get_mut(&self.1) {
            *count -= 1;
            if *count == 0 {
                all.remove(&self.1);
            }
        }
    }
}

/// The script's missing footage brought back, for what needs its preview (storage.rs `preview_here`): the archive off,
/// and a run waited for. `must`: with black where nothing came, so twice at most, as one already going may have begun
/// before it was wanted.
pub async fn wait_back(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    job: Option<&jobs::Job>,
    must: bool,
) -> Result<(), String> {
    let _wanted = must.then(|| Wanted::new(app, id));
    let dir = store::script_dir(data, id).map_err(|error| error.message)?;
    for _ in 0..if must { 2 } else { 1 } {
        let (app_in, data_in, id_in) = (Arc::clone(app), data.to_path_buf(), id.to_owned());
        tokio::task::spawn_blocking(move || {
            if archived(&data_in, &id_in) {
                lift(&app_in, &data_in, &id_in)?;
            } else if !must && !may_try(read(&local_path(&data_in)).get(&id_in), now_ms()) {
                return Ok(());
            }
            start_back(&app_in, &data_in, &id_in)
        })
        .await
        .map_err(|error| error.to_string())??;
        let finished = app.script.footage.finished(id);
        match job {
            Some(job) => scripting::or_stopped(job, finished).await?,
            None => finished.await,
        }
        if store::proxy_path(&dir).is_file() {
            break;
        }
    }
    Ok(())
}

/// Why the last try brought nothing back.
pub fn failure(data: &Path, id: &str) -> Option<String> {
    read(&local_path(data))
        .get(id)?
        .get("failure")?
        .as_str()
        .map(str::to_owned)
}

/// The person asked: what's missing tried again now, `links` (a stretch's `slot` → a link to the same video) in place
/// of where it came from.
pub fn ask(
    app: &Arc<App>,
    data: &Path,
    id: &str,
    links: BTreeMap<String, String>,
) -> Result<(), String> {
    for url in links.values() {
        if sources::video_id(url).is_none()
            && super::trello::drive_link(url).is_none()
            && crate::drive_import::file_id(url).is_none()
        {
            return Err("Paste a YouTube or Google Drive link to the same video.".to_owned());
        }
    }
    if archived(data, id) {
        lift(app, data, id)?;
    }
    let dir = store::script_dir(data, id).map_err(|error| error.message)?;
    let Some(missing) = away(&dir) else {
        return Err("This script's footage is all here.".to_owned());
    };
    if links
        .keys()
        .any(|given| !missing.gone.iter().any(|one| slot(one.start_ms) == *given))
    {
        return Err("That footage isn't missing any more.".to_owned());
    }
    change_away(&dir, |away| away.links.extend(links))?;
    change_local(data, id, forget_tries);
    start_back(app, data, id)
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

    #[cfg(unix)]
    #[test]
    fn a_read_that_fails_for_a_moment_is_tried_again() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("archive.json");
        let allow = |mode| {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        std::fs::write(&path, r#"{"a":{}}"#).unwrap();
        allow(0o000);
        let _ = read(&path);
        allow(0o600);
        assert!(read(&path).contains_key("a"));
        // Kept until the file changes.
        assert!(Arc::ptr_eq(&read(&path), &read(&path)));
        std::fs::write(&path, r#"{"a":{},"b":{}}"#).unwrap();
        assert!(read(&path).contains_key("b"));
    }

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
    }

    #[test]
    fn missing_footage_is_tried_again_only_when_that_may_help() {
        assert!(may_try(None, 1_000));
        // A mark an older Edit left mid-restore holds nothing; a failure a retry can't change does.
        assert!(may_try(Some(&json!({"restoring": true})), 1_000));
        assert!(!may_try(Some(&json!({"settled": true})), u64::MAX));
        let failed = json!({"failedAt": 1_000.0, "settled": false});
        assert!(!may_try(Some(&failed), 1_000 + AGAIN_MS - 1));
        assert!(may_try(Some(&failed), 1_000 + AGAIN_MS));
        let gone = json!({"failedAt": 1_000.0, "wait": LATER_MS});
        assert!(!may_try(Some(&gone), 1_000 + AGAIN_MS));
        assert!(may_try(Some(&gone), 1_000 + LATER_MS));
    }

    #[test]
    fn what_is_missing_is_kept_beside_the_script_until_it_is_back() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path();
        assert_eq!(away(dir), None);
        let gone = Gone {
            title: "Two".to_owned(),
            start_ms: 2_000.4,
            duration_ms: 3_000.0,
            why: "Video unavailable".to_owned(),
        };
        change_away(dir, |away| away.gone.push(gone.clone())).unwrap();
        assert_eq!(slot(gone.start_ms), "2000");
        let spans = black_spans(dir);
        assert!(black(&spans, 4_000.0, 6_000.0));
        assert!(!black(&spans, 0.0, 2_000.0));
        assert!(!black(&spans, 5_000.4, 6_000.0));
        assert!(with_gone("Tighten it.".to_owned(), dir).contains("“Two” can't be fetched"));
        // A link given while a try runs isn't lost to that try's result.
        let before = away(dir).unwrap();
        change_away(dir, |away| {
            away.links
                .insert("2000".to_owned(), "https://youtu.be/x".to_owned());
        })
        .unwrap();
        assert!(matches!(
            keep_result(dir, "a", dir, &before, Ok(vec![gone])).unwrap(),
            Kept::Again
        ));
        let before = away(dir).unwrap();
        assert!(matches!(
            keep_result(dir, "a", dir, &before, Ok(vec![])).unwrap(),
            Kept::Done(_)
        ));
        assert_eq!(away(dir), None);
        assert!(dir.join(AWAY_FILE).is_file());
        assert_eq!(with_gone("Tighten it.".to_owned(), dir), "Tighten it.");
    }
}
