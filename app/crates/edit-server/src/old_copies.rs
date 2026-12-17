//! Old conflicted copies folded away (apps/server/src/old_copies.ts): a
//! minute after the start, each project named "… (conflicted copy)" or
//! "… (restored copy)" by an older build is folded into its original: one
//! untouched since it was made is kept aside with the original
//! (`projects/kept/<original>/<copy>.json`) and deleted (here and in the
//! cloud); one worked in since is kept, named "<name> (kept <day>)"; one whose
//! original is gone takes its name again. A copy with work running is left for
//! the next start.
//!
//! A script copy becomes a restorable version of its original. Preserve its
//! folder under kept/ for recovery and record the cloud delete before moving it.

use std::sync::Arc;
use std::time::Duration;

use crate::diag;
use crate::files::now_ms;
use crate::App;

/// How long after the start the fold runs.
const AFTER_START: Duration = Duration::from_secs(60);
/// A copy saved within this long of being made was never worked in.
const UNTOUCHED_MS: u64 = 5_000;

/// The name without its old copy's marks (sync_core.ts `OLD_COPY`: `(\s*\((?:conflicted|restored) copy\))+$`).
pub fn without_copy_marks(name: &str) -> Option<String> {
    let mut rest = name;
    let mut stripped = false;
    while let Some(before) = rest
        .strip_suffix("(conflicted copy)")
        .or_else(|| rest.strip_suffix("(restored copy)"))
    {
        rest = before.trim_end();
        stripped = true;
    }
    stripped.then(|| rest.to_owned())
}

/// A day as "14 Dec" (en-GB), in this machine's time.
fn day(ms: u64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let local = ms as i64 + diag::zone_minutes(ms) * 60_000;
    let days = local.div_euclid(86_400_000);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let month = usize::try_from(m - 1)
        .ok()
        .and_then(|at| MONTHS.get(at))
        .copied()
        .unwrap_or("?");
    format!("{d} {month}")
}

/// When a project id says it was made (`p<ms>-…`).
fn made_at(id: &str) -> Option<u64> {
    id.strip_prefix('p')?.split_once('-')?.0.parse().ok()
}

fn busy_here(app: &App, id: &str) -> bool {
    app.agent.running_projects().iter().any(|one| one == id)
        || app.project_scripts.working(id)
        || (app.cloud_projects.is_cloud(id) && app.cloud_projects.holds_here(id))
        || app.exports.running().iter().any(|one| one == id)
        || app
            .jobs
            .list()
            .iter()
            .any(|job| job.project == id && job.live())
}

fn worked_in(app: &App, id: &str, modified_ms: u64, cloud_rev: Option<u64>) -> bool {
    if app
        .store
        .changes
        .of(id)
        .iter()
        .any(|one| one.by == "person" || one.by == "agent")
    {
        return true;
    }
    let synced = crate::cloud_projects::synced(app, id);
    if synced.is_some_and(|(_, dirty)| dirty) {
        return true;
    }
    if let Some(rev) = cloud_rev {
        return rev > 1;
    }
    if let Some((rev, _)) = synced {
        return rev > 1;
    }
    made_at(id).is_none_or(|made| modified_ms.saturating_sub(made) > UNTOUCHED_MS)
}

/// Folds the old conflicted copies; how many.
pub async fn fold(app: &Arc<App>) -> usize {
    let edits = fold_edits(app).await;
    let app = Arc::clone(app);
    edits
        + tokio::task::spawn_blocking(move || fold_scripts(&app))
            .await
            .unwrap_or_else(|error| {
                diag::warn("copies", &format!("checking old script copies: {error}"));
                0
            })
}

fn fold_scripts(app: &App) -> usize {
    use crate::script::{archive, cloud, store, versions};
    use serde_json::Value;
    let data = store::data_dir(app.store.home());
    let timing = app.script.timing();
    let free = |id: &str| {
        !app.script.working(id)
            && !app.script.locks.open_here(id, &timing)
            && app.script.locks.may_write(id, &timing).is_ok()
            && !app
                .jobs
                .list()
                .iter()
                .any(|job| job.project == id && job.live())
            && !archive::archived(&data, id)
    };
    let mut titles = std::collections::HashMap::new();
    let mut copies = Vec::new();
    // Newest first. Even if two originals have the same title, only
    // the newest receives a version, as in the former script store.
    for row in app.script.lists.list(&data, &|_| None) {
        let id = store::text(&row, "id").to_owned();
        let title = store::text(&row, "title").to_owned();
        if !store::id_ok(&id) {
            continue;
        }
        if let Some(name) = without_copy_marks(&title) {
            if !name.is_empty() {
                copies.push((id, title, name));
            }
        } else {
            titles.entry(title).or_insert(id);
        }
    }
    let mut folded = 0;
    for (id, title, name) in copies {
        let Ok(dir) = store::script_dir(&data, &id) else {
            continue;
        };
        let gate = app.script.save_lock(&dir);
        let Some(_saving) = gate.try_lock() else {
            continue;
        };
        if !free(&id) {
            continue;
        }
        let Ok(copy) = store::read(&dir) else {
            continue;
        };
        if store::text(&copy, "title") != title || store::text(&copy, "id") != id {
            continue;
        }
        let Some(original) = titles.get(&name) else {
            if app
                .script
                .update(
                    &dir,
                    |script| {
                        store::object(script).insert("title".into(), Value::String(name.clone()));
                    },
                    false,
                )
                .is_ok()
            {
                titles.insert(name, id);
                folded += 1;
            }
            continue;
        };
        if original == &id || !free(original) {
            continue;
        }
        let Ok(target) = store::script_dir(&data, original) else {
            continue;
        };
        let gate = app.script.save_lock(&target);
        let Some(_version) = gate.try_lock() else {
            continue;
        };
        let Ok(body) = store::read(&target) else {
            continue;
        };
        if store::text(&body, "title") != name || store::text(&body, "id") != original.as_str() {
            continue;
        }
        let kept = data.join("kept").join(format!("{id}-conflict"));
        if kept.exists() || std::fs::create_dir_all(data.join("kept")).is_err() {
            continue;
        }
        let at = copy
            .get("updatedAt")
            .and_then(Value::as_u64)
            .unwrap_or_else(now_ms);
        let line = format!("A conflicted copy from {}, kept here", day(at));
        // A failed deletion should not create the same version on every restart.
        let saved = versions::list(&target).iter().any(|entry| {
            store::text(entry, "author") == "kept"
                && store::text(entry, "summary") == line
                && versions::read(&target, store::text(entry, "id"))
                    .is_ok_and(|v| v == versions::snapshot_of(&copy))
        });
        if !saved && !versions::keep_overtaken(&target, &copy, &line) {
            diag::warn(
                "copies",
                &format!("{id}: its restorable version could not be written"),
            );
            continue;
        }
        if !free(&id) || store::read(&dir).ok().as_ref() != Some(&copy) {
            continue;
        }
        cloud::deleted(app, &data, &id);
        if !cloud::being_deleted(&data).contains(&id) {
            diag::warn(
                "copies",
                &format!("{id}: its deletion was not recorded, leaving the copy in place"),
            );
            continue;
        }
        match std::fs::rename(&dir, &kept) {
            Ok(()) => {
                app.script.lists.forget(&dir);
                folded += 1;
            }
            Err(error) => diag::warn(
                "copies",
                &format!("{id}: keeping the script folder: {error}"),
            ),
        }
    }
    folded
}

async fn fold_edits(app: &Arc<App>) -> usize {
    let all = {
        let app = Arc::clone(app);
        tokio::task::spawn_blocking(move || app.store.list())
            .await
            .unwrap_or_default()
    };
    let copies: Vec<_> = all
        .iter()
        .filter(|summary| without_copy_marks(&summary.name).is_some())
        .cloned()
        .collect();
    if copies.is_empty() {
        return 0;
    }
    let in_cloud = if app.cloud.enabled() {
        match crate::cloud_projects::listed(app).await {
            Ok(listed) => listed.unwrap_or_default(),
            Err(why) => {
                diag::warn(
                    "copies",
                    &format!("the cloud's projects can't be read ({why}), so the old conflicted copies wait for the next start"),
                );
                return 0;
            }
        }
    } else {
        Vec::new()
    };
    let mut here: Vec<(String, String, u64)> = all
        .iter()
        .filter(|summary| without_copy_marks(&summary.name).is_none())
        .map(|summary| {
            (
                summary.id.clone(),
                summary.name.clone(),
                summary.modified_ms,
            )
        })
        .collect();
    let mut folded = 0;
    for copy in copies {
        let Some(live) = app.store.get(&copy.id) else {
            continue;
        };
        if busy_here(app, &copy.id) {
            diag::info(
                "copies",
                &format!(
                    "{}: an old conflicted copy with work on it, left for the next start",
                    copy.id
                ),
            );
            continue;
        }
        let name = without_copy_marks(&copy.name).unwrap_or_default();
        let mut candidates: Vec<(String, i128)> = here
            .iter()
            .filter(|(id, other, _)| *id != copy.id && *other == name)
            .map(|(id, _, at)| (id.clone(), i128::from(*at)))
            .collect();
        candidates.extend(
            in_cloud
                .iter()
                .filter(|(id, other, _)| *id != copy.id && *other == name)
                .map(|(id, ..)| (id.clone(), i128::MIN)),
        );
        candidates.sort_by_key(|one| std::cmp::Reverse(one.1));
        let original = candidates.first().map(|(id, _)| id.clone());
        let cloud_rev = in_cloud
            .iter()
            .find(|(id, ..)| *id == copy.id)
            .map(|(_, _, rev)| *rev);
        let result: Result<(), String> = async {
            match &original {
                None => {
                    rename(app, &copy.id, &name).await?;
                    here.push((copy.id.clone(), name.clone(), now_ms()));
                    diag::info(
                        "copies",
                        &format!("{}: an old conflicted copy of an edit that's gone, named “{name}” again", copy.id),
                    );
                }
                Some(original) if worked_in(app, &copy.id, copy.modified_ms, cloud_rev) => {
                    let kept = format!("{name} (kept {})", day(made_at(&copy.id).unwrap_or(copy.modified_ms)));
                    rename(app, &copy.id, &kept).await?;
                    diag::info(
                        "copies",
                        &format!("{}: an old conflicted copy of {original} worked in since it was made, kept as “{kept}”", copy.id),
                    );
                }
                Some(original) => {
                    if app.cloud.enabled() && app.cloud_projects.is_cloud(&copy.id) {
                        crate::cloud_projects::remove(app, &copy.id).await?;
                    }
                    let kept = crate::local::keep_aside(app.store.home(), original, &live.project, Some(&copy.id))?;
                    let renders: Vec<String> = live
                        .project
                        .media
                        .iter()
                        .filter_map(|media| media.cloud.as_ref().map(|cloud| cloud.original.clone()))
                        .collect();
                    let (worker, id) = (Arc::clone(app), copy.id.clone());
                    tokio::spawn(async move {
                        crate::effect_cloud::forget_project(&worker, &id, &renders).await;
                    });
                    app.store.delete(&copy.id);
                    diag::info(
                        "copies",
                        &format!(
                            "{}: an old conflicted copy of {original}, untouched since it was made, kept aside with it (projects/kept/{original}/{kept}.json) and deleted",
                            copy.id
                        ),
                    );
                }
            }
            Ok(())
        }
        .await;
        match result {
            Ok(()) => folded += 1,
            Err(why) => diag::warn(
                "copies",
                &format!("{}: folding an old conflicted copy: {why}", copy.id),
            ),
        }
    }
    folded
}

async fn rename(app: &Arc<App>, id: &str, name: &str) -> Result<(), String> {
    let (app, id, name) = (Arc::clone(app), id.to_owned(), name.to_owned());
    tokio::task::spawn_blocking(move || {
        app.store
            .update(&id, "old-copies", |project| {
                project.name = name;
                Ok(())
            })
            .map(|_| ())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Folds the old copies a minute after the start.
pub fn start(app: &Arc<App>) {
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        tokio::time::sleep(AFTER_START).await;
        if let Some(app) = weak.upgrade() {
            fold(&app).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn edit_copies_wait_for_live_jobs_and_are_kept_once() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let make = |title: &str| {
            app.store
                .create_as(
                    title,
                    edit_core::Style::Bodycam,
                    edit_core::Settings::default(),
                    false,
                )
                .unwrap()
                .project
                .id
                .clone()
        };
        let original = make("Case");
        let copy = make("Case (conflicted copy)");
        let orphan = make("Other (restored copy) (conflicted copy)");
        let key = app
            .jobs
            .begin("export", &copy, Default::default(), "", None);
        assert_eq!(fold(&app).await, 1);
        assert_eq!(app.store.get(&orphan).unwrap().project.name, "Other");
        assert!(app.store.get(&copy).is_some());
        app.jobs.end(&key);
        assert_eq!(fold(&app).await, 1);
        assert!(app.store.get(&copy).is_none());
        assert_eq!(
            crate::local::kept_version(home.path(), &original, &copy)
                .unwrap()
                .name,
            "Case (conflicted copy)"
        );
        assert_eq!(fold(&app).await, 0);
    }

    #[tokio::test]
    async fn a_script_copy_is_a_restorable_version_and_a_missing_original_is_renamed() {
        use crate::script::{cloud, store, versions};
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let data = store::data_dir(home.path());
        let original = "aaaaaaaa-0000-4000-8000-000000000001";
        let copy = "aaaaaaaa-0000-4000-8000-000000000002";
        let orphan = "aaaaaaaa-0000-4000-8000-000000000003";
        let dir = |id| store::script_dir(&data, id).unwrap();
        for (id, title) in [
            (original, "Case"),
            (copy, "Case (conflicted copy)"),
            (orphan, "Other (restored copy)"),
        ] {
            let value = serde_json::json!({"id":id,"title":title,"status":"ready","updatedAt":now_ms(),"revision":1,"heading":id,"clips":[]});
            app.script.write(&dir(id), &value).unwrap();
        }
        assert_eq!(fold(&app).await, 2);
        assert_eq!(fold(&app).await, 0);
        assert!(cloud::being_deleted(&data).contains(copy));
        assert!(!dir(copy).exists());
        assert_eq!(
            store::text(&store::read(&dir(orphan)).unwrap(), "title"),
            "Other"
        );
        let versions = versions::list(&dir(original));
        assert_eq!(versions.len(), 1);
        let row = versions.first().unwrap();
        assert_eq!(store::text(row, "author"), "kept");
        let body = versions::read(&dir(original), store::text(row, "id")).unwrap();
        assert_eq!(store::text(&body, "heading"), copy);
        assert!(data
            .join("kept")
            .join(format!("{copy}-conflict/script.json"))
            .exists());
    }

    #[test]
    fn marks() {
        assert_eq!(
            without_copy_marks("Cops (conflicted copy)").as_deref(),
            Some("Cops")
        );
        assert_eq!(
            without_copy_marks("Cops (restored copy) (conflicted copy)").as_deref(),
            Some("Cops")
        );
        assert_eq!(without_copy_marks("Cops"), None);
        assert_eq!(made_at("p1765700000000-ab"), Some(1_765_700_000_000));
        // Midday on 14 Dec 2025 (UTC): the same day in any zone within 11 hours.
        assert_eq!(day(1_765_713_600_000), "14 Dec");
    }
}
