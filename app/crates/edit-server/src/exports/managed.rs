//! Whose an export's file is: Edit's own to clean up, or one someone saved.
//!
//! A finished export's record says which, as its render ends. One asked for on this computer only (`keepLocal`), by
//! path, or as marked stretches is `saved`: archiving the project and approving a version leave it alone, and so do
//! any later exports listed over the same path. One Edit named itself (a share's, the agent's without a path) carries
//! `managed`, what the file was as it was written; those two delete it only while the file is still exactly that.
//!
//! A record with neither, from before they were kept, counts as saved, unless the retention stamp it was given
//! (retention.rs) still fits its file in one of Edit's export folders.

use crate::fields::Fields as _;
use std::path::Path;

use serde_json::{json, Map, Value};

use super::{read_records, retention, write_records, ExportRecord};

const SAVED: &str = "saved";
/// One the agent made only to check its work (export's `check`).
pub(super) const CHECK: &str = "agentCheck";
const MANAGED: &str = "managed";
/// How far a removable drive's rounding may move a file's time.
const DRIVE_SECONDS: u64 = 2;

/// What a finished render's record says of its file. `archived`: retention.rs may weigh it too.
pub(crate) fn marks(path: &Path, saved: bool, archived: bool) -> Map<String, Value> {
    if saved {
        return marked_saved();
    }
    let mut out = retention::identity(path, !archived);
    if let Some(file) = written(path) {
        out.insert(MANAGED.to_owned(), file);
    }
    out
}

/// The marks of a file someone asked for.
pub(crate) fn marked_saved() -> Map<String, Value> {
    Map::from_iter([(SAVED.to_owned(), Value::Bool(true))])
}

/// `record`, listed over `before` at the same path: it stays saved when `before` was, and never becomes Edit's own when
/// `before` wasn't. With no mark on either there's nothing to add: that already counts as saved.
pub(super) fn after(before: &ExportRecord, mut record: ExportRecord) -> ExportRecord {
    if marked(before) && !saved(before) {
        return record;
    }
    let claimed = [MANAGED, retention::STAMP]
        .map(|mark| record.rest.remove(mark).is_some())
        .contains(&true);
    if claimed || saved(before) {
        record.rest.extend(marked_saved());
    }
    record
}

fn marked(record: &ExportRecord) -> bool {
    [SAVED, MANAGED, retention::STAMP]
        .iter()
        .any(|mark| record.rest.contains_key(*mark))
}

fn saved(record: &ExportRecord) -> bool {
    record.rest.get(SAVED) == Some(&Value::Bool(true))
}

/// The file as it is now. A drive's inodes and times don't outlast unplugging it, so its files go by less.
fn written(path: &Path) -> Option<Value> {
    if let Some(file) = retention::fingerprint(path) {
        return Some(file);
    }
    crate::drives::drive_of(path)?;
    let meta = crate::drives::metadata_blocking(path).ok()?;
    (meta.is_file() && meta.len() > 0)
        .then(|| json!({ "drive": true, "bytes": meta.len(), "at": seconds(&meta) }))
}

fn seconds(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |at| at.as_secs())
}

fn same(was: &Value, now: &Value) -> bool {
    let number = |of: &Value, name: &str| of.unsigned(name);
    if was.get("drive") != Some(&Value::Bool(true)) {
        return was == now;
    }
    number(was, "bytes") == number(now, "bytes")
        && matches!((number(was, "at"), number(now, "at")), (Some(was), Some(now)) if was.abs_diff(now) <= DRIVE_SECONDS)
}

/// Whether `record`'s file is one Edit made for itself and nobody has touched since.
pub(crate) fn edits_own(home: &Path, record: &ExportRecord) -> bool {
    let path = Path::new(&record.path);
    if saved(record) || !path.is_absolute() {
        return false;
    }
    if let Some(was) = record.rest.get(MANAGED) {
        return written(path).is_some_and(|now| same(was, &now));
    }
    // Before `managed` was kept, one asked for by path had the stamp too: only Edit's own folders count.
    record.rest.get(retention::STAMP).is_some_and(|was| {
        retention::fingerprint(path).as_ref() == Some(was)
            && retention::roots(home)
                .iter()
                .any(|root| Some(root.as_path()) == path.parent())
            && path.canonicalize().is_ok_and(|real| real == path)
    })
}

/// Only files verified as Edit's before copying get a new ownership stamp. Preserve all saved
/// files and refuse a malformed ledger instead of dropping an unreadable record during the move.
pub(crate) fn relocated<'a>(
    home: &Path,
    moved: impl Iterator<Item = (&'a ExportRecord, std::path::PathBuf)>,
) -> std::io::Result<()> {
    let bytes = std::fs::read(home.join("exports.json"))?;
    let mut records: std::collections::BTreeMap<String, Vec<ExportRecord>> =
        serde_json::from_slice(&bytes)?;
    for (was, path) in moved {
        if let Some(record) = records.values_mut().flatten().find(|row| **row == *was) {
            let kept = record.rest.contains_key(retention::STAMP);
            record.path = path.to_string_lossy().into_owned();
            let fresh = marks(&path, false, kept);
            if !fresh.contains_key(MANAGED) {
                return Err(std::io::Error::other(
                    "could not verify the relocated export",
                ));
            }
            record.rest.remove(retention::STAMP);
            record.rest.extend(fresh);
        }
    }
    write_records(home, &records).map_err(std::io::Error::other)
}

impl super::Exports {
    /// Deletes the exports the agent said were only to check its work, now that its turn is over (#234: an hour of them
    /// took 23 GB): the bytes freed. One `used` says the edit plays stays.
    pub fn drop_checks(&self, home: &Path, id: &str, used: impl Fn(&str) -> bool) -> u64 {
        self.list(home, id)
            .iter()
            .filter(|(one, missing)| !missing && one.rest.contains_key(CHECK) && !used(&one.path))
            .filter_map(|(one, _)| match self.delete_managed(home, id, &one.path) {
                Ok(freed) => freed,
                Err(error) => {
                    crate::diag::warn("export", &format!("{id}: a check stays: {error}"));
                    None
                }
            })
            .sum()
    }

    /// Deletes one of project `id`'s listed exports if it's Edit's own, not one someone saved: the bytes freed, or
    /// `None` when it stays. A file already gone leaves the list with nothing freed.
    pub fn delete_managed(&self, home: &Path, id: &str, path: &str) -> Result<Option<u64>, String> {
        let listed = {
            let _held = self.records.lock();
            read_records(home)
        };
        let record = listed
            .get(id)
            .and_then(|own| own.iter().find(|one| one.path == path))
            .ok_or_else(|| "not one of this project's exports".to_owned())?;
        let claims = listed
            .values()
            .flatten()
            .filter(|one| one.path == path)
            .count();
        let writing = self.reg.lock().jobs.values().any(|job| job.output == path);
        if claims != 1 || writing || crate::file_pins::pinned(path) {
            return Ok(None);
        }
        if edits_own(home, record) {
            let bytes = record.bytes.unwrap_or(0);
            return self.delete(home, id, path).map(|()| Some(bytes));
        }
        let gone = record.rest.contains_key(MANAGED)
            && crate::drives::answering(path)
            && matches!(crate::drives::metadata_blocking(Path::new(path)), Err(error) if error.kind() == std::io::ErrorKind::NotFound);
        if !gone {
            return Ok(None);
        }
        let _held = self.records.lock();
        let mut records = read_records(home);
        if let Some(own) = records.get_mut(id) {
            own.retain(|one| one != record);
        }
        write_records(home, &records)?;
        Ok(Some(0))
    }
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::path::PathBuf;

    fn record(path: &Path, rest: Map<String, Value>) -> ExportRecord {
        let mut one: ExportRecord = serde_json::from_value(json!({
            "path": path, "name": "a.mp4", "finished_ms": 1, "seconds": 1, "bytes": 4, "frames": 1, "format": "h264",
        }))
        .unwrap();
        one.rest = rest;
        one
    }

    fn file(dir: &Path, name: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, b"edit").unwrap();
        path
    }

    #[test]
    fn the_agents_checks_go_and_what_it_made_for_someone_stays() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let exports = super::super::Exports::default();
        let made = |name: &str, check: bool| {
            let path = file(&home.join("exports"), name);
            let mut rest = marks(&path, false, true);
            if check {
                rest.insert(CHECK.to_owned(), Value::Bool(true));
            }
            exports.remember(&home, "p", record(&path, rest));
            path
        };
        let (check, clip, played) = (
            made("check.mp4", true),
            made("clip.mp4", false),
            made("played.mp4", true),
        );
        let freed = exports.drop_checks(&home, "p", |path| path.ends_with("played.mp4"));
        assert_eq!(freed, 4);
        assert!(!check.exists() && clip.exists() && played.exists());
    }

    fn deleted(exports: &super::super::Exports, home: &Path, path: &Path) -> bool {
        let freed = exports
            .delete_managed(home, "p", path.to_str().unwrap())
            .unwrap();
        assert_eq!(freed.is_some(), !path.exists(), "{}", path.display());
        freed == Some(4)
    }

    #[test]
    fn only_a_file_edit_made_for_itself_is_edits_to_delete() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let exports = super::super::Exports::default();
        let listed = |path: &Path, rest| exports.remember(&home, "p", record(path, rest));
        let dir = home.join("exports");

        let own = file(&dir, "own.mp4");
        listed(&own, marks(&own, false, false));
        let archived = file(&dir, "archived.mp4");
        listed(&archived, marks(&archived, false, true));
        let kept = file(&dir, "kept.mp4");
        listed(&kept, marks(&kept, true, true));
        let old = file(&dir, "old.mp4");
        listed(&old, Map::new());
        // An earlier build's stamp: good in Edit's folder, not beside it, where someone's path put it.
        let stamped = file(&dir, "stamped.mp4");
        listed(&stamped, retention::identity(&stamped, false));
        let desktop = file(&home.join("Desktop"), "stamped.mp4");
        listed(&desktop, retention::identity(&desktop, false));
        let replaced = file(&dir, "replaced.mp4");
        listed(&replaced, marks(&replaced, false, false));
        std::fs::remove_file(&replaced).unwrap();
        file(&dir, "mine.mp4");
        std::fs::rename(dir.join("mine.mp4"), &replaced).unwrap();
        let pinned = file(&dir, "pinned.mp4");
        listed(&pinned, marks(&pinned, false, false));
        let _pin = crate::file_pins::pin([&pinned]);
        let shared = file(&dir, "shared.mp4");
        listed(&shared, marks(&shared, false, false));
        exports.remember(&home, "another", record(&shared, Map::new()));

        for path in [&own, &archived, &stamped] {
            assert!(deleted(&exports, &home, path), "{}", path.display());
        }
        for path in [&kept, &old, &desktop, &replaced, &pinned, &shared] {
            assert!(!deleted(&exports, &home, path), "{}", path.display());
            assert!(exports
                .list(&home, "p")
                .iter()
                .any(|(one, _)| one.path == path.to_string_lossy()));
        }
        // Deleting it by hand still does.
        exports.delete(&home, "p", kept.to_str().unwrap()).unwrap();
        assert!(!kept.exists());
    }

    #[test]
    fn a_saved_export_stays_saved_when_another_is_listed_over_it() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let exports = super::super::Exports::default();
        let dir = home.join("exports");
        for (name, before) in [("saved.mp4", marked_saved()), ("old.mp4", Map::new())] {
            let path = file(&dir, name);
            exports.remember(&home, "p", record(&path, before));
            for at in 2..4 {
                let mut next = record(&path, marks(&path, false, true));
                next.finished_ms = at;
                exports.remember(&home, "p", next);
                let (listed, _) = exports.list(&home, "p").remove(0);
                assert_eq!(listed.rest, marked_saved());
                assert!(!deleted(&exports, &home, &path));
            }
        }
        let own = file(&dir, "own.mp4");
        for _ in 0..2 {
            exports.remember(&home, "p", record(&own, marks(&own, false, true)));
        }
        assert!(deleted(&exports, &home, &own));
    }

    #[test]
    fn the_same_export_listed_again_is_judged_as_it_was() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let exports = super::super::Exports::default();
        let own = file(&home.join("exports"), "own.mp4");
        let only = || exports.list(&home, "p").remove(0).0;
        for rest in [Map::new(), marked_saved(), marks(&own, false, true)] {
            write_records(&home, &Default::default()).unwrap();
            let was = record(&own, rest);
            exports.remember(&home, "p", was.clone());
            let judged = edits_own(&home, &only());
            exports.remember(&home, "p", was.clone());
            assert_eq!(only(), was);
            assert_eq!(edits_own(&home, &only()), judged);
        }
        // Another render over an unmarked one is a replacement: what was there may have been someone's.
        write_records(&home, &Default::default()).unwrap();
        exports.remember(&home, "p", record(&own, Map::new()));
        let mut next = record(&own, marks(&own, false, true));
        next.finished_ms = 2;
        exports.remember(&home, "p", next);
        assert_eq!(only().rest, marked_saved());
    }

    #[test]
    fn a_managed_export_already_gone_leaves_the_list_and_a_saved_one_keeps_its_place() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let exports = super::super::Exports::default();
        let own = file(&home.join("exports"), "own.mp4");
        let kept = file(&home.join("exports"), "kept.mp4");
        exports.remember(&home, "p", record(&own, marks(&own, false, true)));
        exports.remember(&home, "p", record(&kept, marked_saved()));
        for path in [&own, &kept] {
            std::fs::remove_file(path).unwrap();
        }
        let ask = |path: &Path| exports.delete_managed(&home, "p", path.to_str().unwrap());
        assert_eq!(ask(&own).unwrap(), Some(0));
        assert_eq!(ask(&kept).unwrap(), None);
        assert_eq!(exports.list(&home, "p").len(), 1);
    }

    #[test]
    fn a_drives_files_go_by_size_and_time_within_its_rounding() {
        let was = json!({ "drive": true, "bytes": 4, "at": 100 });
        assert!(same(&was, &json!({ "drive": true, "bytes": 4, "at": 102 })));
        assert!(!same(
            &was,
            &json!({ "drive": true, "bytes": 4, "at": 103 })
        ));
        assert!(!same(
            &was,
            &json!({ "drive": true, "bytes": 5, "at": 100 })
        ));
    }
}
