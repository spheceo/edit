//! Local retention for archived exports. The ledger is the only source of candidates.
//! An old filename and byte count alone cannot establish that Edit still owns it.
use super::{now_ms, write_records, App, ExportRecord};
use crate::export_folder::suggestion;
use crate::fields::{Fields as _, WriteFields as _};
use serde_json::{json, Map, Value};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

const WEEK: u64 = 7 * 24 * 3600 * 1000;
pub(super) const STAMP: &str = "localExportIdentity";
type Records = BTreeMap<String, Vec<ExportRecord>>;

impl super::Exports {
    /// Cache retention uses a snapshot if the export registry is available
    /// now. During a registry update, the cleaner keeps project files.
    pub(crate) fn projects_for_cleanup(&self) -> Option<Vec<String>> {
        Some(self.reg.try_lock()?.jobs.keys().cloned().collect())
    }
}

/// Called only at the end of a successful render. Do not backfill this from
/// exports.json, which could now point to a different file with the same name.
pub(super) fn identity(path: &Path, protected: bool) -> Map<String, Value> {
    let mut out = Map::new();
    if !protected {
        if let Some(stamp) = fingerprint(path) {
            out.insert(STAMP.to_owned(), stamp);
        }
    }
    out
}

#[cfg(unix)]
pub(super) fn fingerprint(path: &Path) -> Option<Value> {
    use std::os::unix::fs::MetadataExt;
    if crate::drives::drive_of(path).is_some() || !crate::drives::answering(path) {
        return None;
    }
    let file = fs::symlink_metadata(path).ok()?;
    (file.is_file() && file.len()>0 && file.nlink()==1).then(||json!({
        "device":file.dev(),"inode":file.ino(),"change":file.ctime(),"changeNs":file.ctime_nsec(),
        "mtime":file.mtime(),"mtimeNs":file.mtime_nsec(),"bytes":file.len()
    }))
}

#[cfg(not(unix))]
pub(super) fn fingerprint(_: &Path) -> Option<Value> {
    None
}

fn read(home: &Path) -> Option<Records> {
    let path = home.join("exports.json");
    if !fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

pub(super) fn roots(home: &Path) -> Vec<PathBuf> {
    let mut paths = vec![home.join("exports"), suggestion(home)];
    if let Some(saved) = crate::export_folder::saved_export_folder(home) {
        paths.push(saved.into());
    }
    paths
}

fn verified(home: &Path, roots: &[PathBuf], record: &ExportRecord, now: u64) -> bool {
    let path = Path::new(&record.path);
    if !record.whole
        || record.finished_ms == 0
        || record.finished_ms > now
        || record.rest.contains_key("removed")
        || path.file_name().and_then(|n| n.to_str()) != Some(&record.name)
        || !path.is_absolute()
        || !roots
            .iter()
            .any(|root| Some(root.as_path()) == path.parent())
    {
        return false;
    }
    let Some(saved) = record.rest.get(STAMP) else {
        return false;
    };
    if fingerprint(path).as_ref() != Some(saved)
        || saved.unsigned("bytes") != record.bytes
        || path.canonicalize().as_deref().ok() != Some(path)
    {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if home.metadata().ok().map(|d| d.dev()) != saved.unsigned("device") {
            return false;
        }
    }
    let _ = home;
    saved
        .unsigned("mtime")
        .is_some_and(|sec| record.finished_ms.abs_diff(sec.saturating_mul(1000)) <= 60_000)
}

#[derive(Clone)]
struct Candidate {
    id: String,
    old: ExportRecord,
    newer: ExportRecord,
    version: usize,
    weekly: bool,
}

fn plan(home: &Path, roots: &[PathBuf], records: &Records, now: u64, short: u64) -> Vec<Candidate> {
    let mut seen = BTreeMap::new();
    for record in records.values().flatten() {
        *seen.entry(&record.path).or_insert(0usize) += 1;
    }
    let mut result = vec![];
    for (id, own) in records {
        let mut ordered = own.iter().collect::<Vec<_>>();
        ordered.sort_by_key(|r| r.finished_ms);
        for (index, &old) in ordered.iter().enumerate() {
            let Some(key) = old.cloud_key.as_deref() else {
                continue;
            };
            let Some(tail) = key.strip_prefix(&format!("edit/exports/{id}/")) else {
                continue;
            };
            let Some((nonce, name)) = tail.split_once('/') else {
                continue;
            };
            if !crate::cloud::valid_key(key)
                || nonce.len() != 32
                || !nonce.bytes().all(|b| b.is_ascii_hexdigit())
                || name != old.name
                || seen.get(&old.path) != Some(&1)
                || !verified(home, roots, old, now)
            {
                continue;
            }
            let Some(&newer) = ordered.iter().skip(index + 1).find(|r| {
                r.finished_ms > old.finished_ms
                    && r.format == old.format
                    && r.language == old.language
                    && seen.get(&r.path) == Some(&1)
                    && verified(home, roots, r, now)
            }) else {
                continue;
            };
            let weekly = now - newer.finished_ms >= WEEK;
            if weekly || short > 0 {
                result.push(Candidate {
                    id: id.clone(),
                    old: old.clone(),
                    newer: newer.clone(),
                    version: index + 1,
                    weekly,
                });
            }
        }
    }
    result.sort_by_key(|c| c.old.finished_ms);
    result
}

// Recheck both records, the file identities and any competing claims after
// HEAD and immediately before unlinking. No lock is held across network I/O.
fn apply(
    home: &Path,
    roots: &[PathBuf],
    c: &Candidate,
    now: u64,
    confirmed: Option<u64>,
    busy: bool,
    dry: bool,
) -> bool {
    if busy
        || crate::file_pins::pinned(&c.old.path)
        || crate::file_pins::pinned(&c.newer.path)
        || confirmed.is_none()
        || confirmed != c.old.bytes
    {
        return false;
    }
    let Some(mut all) = read(home) else {
        return false;
    };
    for r in [&c.old, &c.newer] {
        if all
            .values()
            .flatten()
            .filter(|item| item.path == r.path)
            .count()
            != 1
            || !verified(home, roots, r, now)
        {
            return false;
        }
    }
    let Some(own) = all.get_mut(&c.id) else {
        return false;
    };
    if !own.contains(&c.newer) {
        return false;
    }
    let Some(record) = own.iter_mut().find(|item| **item == c.old) else {
        return false;
    };
    let why = if c.weekly {
        "a newer export is a week old"
    } else {
        "the disk is nearly full"
    };
    let line = format!(
        "{}: v{} ({}): {why}, archived in Edit",
        c.id, c.version, c.old.name
    );
    if dry {
        crate::diag::info!("export", "would delete {line}");
        return true;
    }
    record
        .rest
        .put("removed", json!({"at":now,"reason":"archived in Edit"}));
    // Persist recovery information before deleting the local copy.
    if write_records(home, &all).is_err() {
        return false;
    }
    if !verified(home, roots, &c.newer, now)
        || !verified(home, roots, &c.old, now)
        || fs::remove_file(&c.old.path).is_err()
    {
        if let Some(row) = all
            .get_mut(&c.id)
            .and_then(|own| own.iter_mut().find(|r| r.path == c.old.path))
        {
            row.rest.remove("removed");
            if let Err(error) = write_records(home, &all) {
                crate::diag::warn("export", &error);
            }
        }
        return false;
    }
    crate::diag::info!("export", "deleted {line}");
    true
}

fn busy(app: &App, c: &Candidate, media: &mut crate::store::SavedMedia) -> bool {
    crate::drive::uploading(None)
        || !app.reviews.going().is_empty()
        || app.jobs.snapshot().iter().any(|j| {
            j.live()
                && !j.sending_pinned_review()
                && (j.project == c.id
                    || matches!(
                        j.kind.as_str(),
                        "export" | "share" | "archive" | "drive" | "full"
                    ))
        })
        || media.unused(&app.store, &c.id, &c.old.path) != Some(true)
}

pub(crate) async fn run(app: Arc<App>, dry: bool) {
    sweep(app, dry, false).await;
}

/// Every replaced export archived in Edit, however recent and whatever the disk's room (Settings > Storage): the
/// bytes freed, only counted when `dry`.
pub(crate) async fn release(app: Arc<App>, dry: bool) -> u64 {
    sweep(app, dry, true).await
}

async fn sweep(app: Arc<App>, dry: bool, all: bool) -> u64 {
    if !app.cloud.enabled() {
        return 0;
    }
    let home = app.store.home().to_owned();
    if crate::drives::drive_of(&home).is_some() || !crate::drives::answering(&home) {
        return 0;
    }
    let Ok((list, short)) = crate::spawn_blocking(move || {
        let short = if all {
            u64::MAX
        } else {
            crate::cache_cleanup::export_shortage(&home)
        };
        let list = read(&home)
            .map(|records| plan(&home, &roots(&home), &records, now_ms(), short))
            .unwrap_or_default();
        (list, short)
    })
    .await
    else {
        return 0;
    };
    let media = Arc::new(parking_lot::Mutex::new(crate::store::SavedMedia::default()));
    let mut freed = 0u64;
    for candidate in list {
        if !candidate.weekly && freed >= short {
            continue;
        }
        let Some(key) = candidate.old.cloud_key.as_deref() else {
            continue;
        };
        let Ok(Some(head)) = app.cloud.head(key).await else {
            continue;
        };
        let app = app.clone();
        let media = Arc::clone(&media);
        if let Ok(true) = crate::spawn_blocking(move || {
            let home = app.store.home();
            if !all && !candidate.weekly && crate::cache_cleanup::export_shortage(home) == 0 {
                return false;
            }
            let occupied = busy(&app, &candidate, &mut media.lock());
            let Some(_held) = app.exports.records.try_lock() else {
                return false;
            };
            let Some(reg) = app.exports.reg.try_lock() else {
                return false;
            };
            apply(
                home,
                &roots(home),
                &candidate,
                now_ms(),
                Some(head.size),
                occupied || !reg.jobs.is_empty(),
                dry,
            )
        })
        .await
        {
            freed = freed.saturating_add(head.size);
        }
    }
    freed
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    struct Fixture {
        _dir: tempfile::TempDir,
        home: PathBuf,
        folders: Vec<PathBuf>,
        records: Records,
        now: u64,
    }
    impl Fixture {
        #[expect(
            clippy::expect_used,
            reason = "Abort the test if its export fixture cannot be written"
        )]
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("temporary export home");
            let home = dir.path().canonicalize().expect("canonical test root");
            let root = home.join("exports");
            fs::create_dir(&root).expect("create export folder");
            let now = now_ms();
            let mut exports = vec![];
            for i in 1..=3 {
                let name = format!("v{i}.mp4");
                let path = root.join(&name);
                fs::write(&path, b"edit").expect("write a fixture export");
                let mut row: ExportRecord = serde_json::from_value(json!({
                    "name":name,"path":path,"finished_ms":now+i,"seconds":1,"bytes":4,"frames":12,
                    "format":"mp4","cloudKey":format!("edit/exports/abc/{i:032x}/{name}")
                }))
                .expect("valid export record");
                row.rest = identity(&path, false);
                row.rest.insert("unknown".into(), json!("keep"));
                exports.push(row);
            }
            let records = Records::from([("abc".into(), exports)]);
            write_records(&home, &records).expect("persist fixture ledger");
            Self {
                _dir: dir,
                home,
                folders: vec![root],
                records,
                now: now + 3,
            }
        }
        fn plan(&self, time: u64, short: u64) -> Vec<Candidate> {
            plan(&self.home, &self.folders, &self.records, time, short)
        }
        fn apply(&self, c: &Candidate, confirmed: Option<u64>, busy: bool, dry: bool) -> bool {
            apply(
                &self.home,
                &self.folders,
                c,
                self.now + WEEK,
                confirmed,
                busy,
                dry,
            )
        }
    }

    #[tokio::test]
    async fn project_sidecars_do_not_block_archived_exports_but_unknown_or_referenced_files_do() {
        let f = Fixture::new();
        let app = App::open(&crate::Config::new(&f.home)).unwrap();
        let dir = f.home.join("projects");
        let c = &f.plan(f.now + WEEK, 0)[0];
        let write = |id: &str, path: &str| {
            let body = json!({"version":1,"id":id,"name":"Test","settings":{"width":1280,"height":720,"fps":30},"next_id":9,
                "tracks":[{"id":"v1","kind":"video"}],
                "media":[{"id":"m","name":"clip","path":path,"kind":"video","duration":120,"width":1280,"height":720,"fps":30,"has_audio":false}],
                "clips":[]});
            fs::write(dir.join(format!("{id}.json")), body.to_string()).unwrap();
        };
        let mut media = crate::store::SavedMedia::default();
        let mut referenced = || media.unused(&app.store, &c.id, &c.old.path) != Some(true);
        assert!(referenced());
        write("abc", "other.mp4");
        assert!(!referenced());
        for sidecar in ["abc.chat.json", "abc~review.chat.json", "abc.draft.json"] {
            fs::write(dir.join(sidecar), "unfinished").unwrap();
        }
        assert!(!referenced(), "a chat is not another timeline");
        for file in ["broken.json", "unknown.format.json"] {
            fs::write(dir.join(file), "broken").unwrap();
            assert!(referenced());
            fs::remove_file(dir.join(file)).unwrap();
        }
        assert!(!referenced());
        write("other", &c.old.path.to_ascii_uppercase());
        assert!(referenced());
    }

    #[test]
    fn week_starts_when_newer_export_finishes_and_preserves_history() {
        let f = Fixture::new();
        assert!(f.plan(f.now + WEEK - 2, 0).is_empty());
        assert_eq!(f.plan(f.now + WEEK - 1, 0).len(), 1);
        let eligible = f.plan(f.now + WEEK, 0);
        assert_eq!(eligible.len(), 2);
        let c = &eligible[0];
        assert_eq!(c.version, 1);
        assert!(f.apply(c, Some(4), false, true));
        assert_eq!(read(&f.home).unwrap(), f.records);
        assert!(Path::new(&c.old.path).exists());
        assert!(f.apply(c, Some(4), false, false));
        assert!(!Path::new(&c.old.path).exists());
        assert!(Path::new(&c.newer.path).exists());
        let records = read(&f.home).unwrap();
        assert_eq!(records["abc"].len(), 3);
        let row = &records["abc"][0];
        assert!(row.rest.contains_key("removed"));
        assert_eq!(row.rest["unknown"], "keep");
        assert_eq!(row.cloud_key, c.old.cloud_key);
        assert!(!f.apply(c, Some(4), false, false));
    }

    #[test]
    fn pressure_only_releases_oldest_first_and_requires_a_confirmed_archive() {
        let f = Fixture::new();
        assert!(f.plan(f.now, 0).is_empty());
        let list = f.plan(f.now, 3);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].old.name, "v1.mp4");
        assert!(list.iter().all(|c| !c.weekly));
        let c = &list[0];
        assert!(!f.apply(c, None, false, false));
        assert!(!f.apply(c, Some(3), false, false));
        assert!(!f.apply(c, Some(4), true, false));
        assert!(Path::new(&c.old.path).exists());
    }

    #[test]
    fn busy_or_replaced_files_and_stale_or_corrupt_ledgers_are_untouchable() {
        let f = Fixture::new();
        let c = &f.plan(f.now, 4)[0];
        let mut changed = f.records.clone();
        changed.insert("other".into(), vec![c.old.clone()]);
        write_records(&f.home, &changed).unwrap();
        assert!(!f.apply(c, Some(4), false, false));
        fs::write(f.home.join("exports.json"), b"not a ledger").unwrap();
        assert!(!f.apply(c, Some(4), false, false));
        assert_eq!(
            fs::read(f.home.join("exports.json")).unwrap(),
            b"not a ledger"
        );
        write_records(&f.home, &f.records).unwrap();
        let replacement = f.home.join("other");
        fs::write(&replacement, b"mine").unwrap();
        fs::rename(replacement, &c.old.path).unwrap();
        assert!(!f.apply(c, Some(4), false, false));
        assert_eq!(fs::read(&c.old.path).unwrap(), b"mine");
    }

    #[test]
    fn only_unique_local_owned_files_with_a_real_newer_version_qualify() {
        let mut f = Fixture::new();
        let c = &f.plan(f.now, 4)[0];
        let eligible = |f: &Fixture| f.plan(f.now, 4).iter().any(|r| r.old.path == c.old.path);
        f.records.insert("other".into(), vec![c.old.clone()]);
        assert!(!eligible(&f));
        f.records.remove("other");
        f.records.get_mut("abc").unwrap()[0].rest.remove(STAMP);
        assert!(!eligible(&f));
        f.records.get_mut("abc").unwrap()[0] = c.old.clone();
        assert!(eligible(&f));
        assert!(plan(&f.home, std::slice::from_ref(&f.home), &f.records, f.now, 4).is_empty());
        let alias = f.home.join("alias");
        fs::hard_link(&c.old.path, &alias).unwrap();
        assert!(!eligible(&f));
        fs::remove_file(&alias).unwrap();
        fs::remove_file(&c.old.path).unwrap();
        std::os::unix::fs::symlink(&c.newer.path, &c.old.path).unwrap();
        assert!(!eligible(&f));
        assert!(!f.apply(c, Some(4), false, false));
        assert!(Path::new(&c.newer.path).exists());
    }

    #[test]
    fn a_newer_file_lost_after_planning_keeps_its_predecessor() {
        let f = Fixture::new();
        let c = &f.plan(f.now, 4)[1];
        fs::remove_file(&c.newer.path).unwrap();
        assert!(!f.apply(c, Some(4), false, false));
        assert!(Path::new(&c.old.path).exists());
    }
}
