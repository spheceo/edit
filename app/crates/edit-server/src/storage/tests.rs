//! Two disposable filesystems are modeled with owned temp directories. The system mount probe is
//! tested separately. Never select or write to a developer's actual removable disk.

use super::*;
use crate::exports::{self, ExportRecord, Exports};
use std::os::unix::fs::symlink;
use tempfile::TempDir;

struct MoveCase {
    _temp: TempDir,
    home: PathBuf,
    disk: PathBuf,
    target: Location,
}

impl MoveCase {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let home = root.join("Edit home");
        let disk = root.join("Film disk");
        fs::create_dir_all(home.join("projects")).unwrap();
        fs::create_dir_all(home.join("media/p1")).unwrap();
        fs::create_dir_all(home.join("cache/cloud/originals")).unwrap();
        fs::create_dir_all(home.join("exports")).unwrap();
        fs::create_dir(&disk).unwrap();
        fs::write(home.join("projects/p1.json"), "important").unwrap();
        fs::write(home.join("media/p1/file.mov"), vec![2; 700_000]).unwrap();
        fs::write(home.join("cache/cloud/originals/master.mp4"), "recording").unwrap();
        fs::write(home.join("exports/one.mp4"), "export").unwrap();
        fs::write(home.join("api-token"), "local").unwrap();
        fs::write(root.join("unrelated"), "leave me").unwrap();
        symlink(root.join("unrelated"), home.join("media/linked")).unwrap();
        let target = Location::reserve(&disk).unwrap();
        Self {
            _temp: temp,
            home,
            disk,
            target,
        }
    }
    fn begin(&self) {
        Journal::load(&self.home)
            .unwrap()
            .begin(&self.home, self.target.clone(), u64::MAX)
            .unwrap();
    }
    fn next(&self) -> io::Result<()> {
        Journal::load(&self.home)?.advance(&self.home, &AtomicU64::new(0))
    }
    fn finish(&self) {
        for _ in 0..3 {
            self.next().unwrap();
        }
        assert!(Journal::load(&self.home).unwrap().moving.is_none());
    }
}

#[test]
fn restarts_during_each_phase_keep_old_paths_and_new_writes_on_the_selected_drive() {
    let case = MoveCase::new();
    case.begin();
    let dest = case.target.folder();
    let home = &case.home;
    fs::write(dest.join(".partial"), "interrupted").unwrap();
    assert!(Storage::open(home).unwrap().pause().is_some());
    case.next().unwrap();
    assert!(home.join("projects").symlink_metadata().unwrap().is_dir());
    // Crash between renaming the first original and installing its link.
    let backup = home.join(format!(".before-{}", case.target.id));
    fs::create_dir(&backup).unwrap();
    fs::rename(home.join("projects"), backup.join("projects")).unwrap();
    case.next().unwrap();
    assert!(backup.join("projects/p1.json").is_file());
    case.next().unwrap();
    assert!(!backup.exists());
    assert!(Storage::open(home).unwrap().pause().is_none());
    for name in [
        "projects/p1.json",
        "media/p1/file.mov",
        "cache/cloud/originals/master.mp4",
        "exports/one.mp4",
    ] {
        assert_eq!(home.join(name).canonicalize().unwrap(), dest.join(name));
    }
    assert!(dest.join("media/linked").is_symlink());
    assert_eq!(
        fs::read_to_string(home.join("media/linked")).unwrap(),
        "leave me"
    );
    assert!(home.join("api-token").is_file());
    assert!(!dest.join("api-token").exists());
    let exports = crate::export_folder::read_export_folder(home);
    assert!(exports.chosen);
    fs::write(PathBuf::from(exports.path).join("two.mp4"), "new").unwrap();
    assert!(dest.join("exports/two.mp4").is_file());
    let mut journal = Journal::load(home).unwrap();
    journal
        .begin(home, Location::reserve(home).unwrap(), u64::MAX)
        .unwrap();
    case.finish();
    assert!(home
        .join("media/p1/file.mov")
        .canonicalize()
        .unwrap()
        .starts_with(home));
    assert!(!dest.join("media").exists());
    assert_eq!(
        fs::read_to_string(home.join("exports/two.mp4")).unwrap(),
        "new"
    );
}

#[test]
fn a_disconnected_disk_or_a_different_disk_with_the_same_name_pauses_without_fallback() {
    let case = MoveCase::new();
    case.begin();
    case.finish();
    let spare = case.disk.with_file_name("unplugged");
    fs::rename(&case.disk, &spare).unwrap();
    let assert_paused = || {
        let storage = Storage::open(&case.home).unwrap();
        assert!(storage.pause().is_some());
        assert!(fs::create_dir_all(case.home.join("cache/made")).is_err());
        assert!(fs::write(case.home.join("projects/p2.json"), "new").is_err());
        assert_eq!(
            crate::export_folder::exports_dir(&case.home),
            case.home.join("exports")
        );
        assert!(crate::cache_cleanup::disk_space(&case.home.join("cache")).is_none());
    };
    assert_paused();
    fs::create_dir_all(case.target.folder()).unwrap();
    fs::write(case.target.folder().join(MARK), "other").unwrap();
    assert_paused();
    assert!(!case.target.folder().join("projects").exists());
    fs::remove_file(case.target.folder().join(MARK)).unwrap();
    fs::remove_dir(case.target.folder()).unwrap();
    fs::rename(spare, &case.disk).unwrap();
    assert!(Storage::open(&case.home).unwrap().pause().is_none());
}

#[test]
fn copied_corruption_and_new_files_never_cost_an_original() {
    let case = MoveCase::new();
    let outside = case.home.join("secret");
    fs::write(&outside, "safe").unwrap();
    let dest = case.target.folder();
    case.begin();
    symlink(&case.home, dest.join("projects")).unwrap();
    assert!(case.next().is_err());
    fs::remove_file(dest.join("projects")).unwrap();
    fs::create_dir(dest.join("projects")).unwrap();
    fs::write(dest.join("projects/p1.json"), "important-but-wrong").unwrap();
    assert!(case.next().is_err());
    assert_eq!(
        fs::read_to_string(case.home.join("projects/p1.json")).unwrap(),
        "important"
    );
    Journal::load(&case.home)
        .unwrap()
        .cancel(&case.home)
        .unwrap();
    assert!(Storage::open(&case.home).unwrap().pause().is_none());
    fs::remove_file(dest.join("projects/p1.json")).unwrap();
    case.begin();
    case.next().unwrap();
    assert!(Journal::load(&case.home)
        .unwrap()
        .cancel(&case.home)
        .is_err());
    fs::write(case.home.join("projects/new.json"), "late edit").unwrap();
    case.next().unwrap();
    assert!(case.next().is_err());
    let old = case.home.join(format!(".before-{}", case.target.id));
    assert_eq!(
        fs::read_to_string(old.join("projects/new.json")).unwrap(),
        "late edit"
    );
    assert_eq!(fs::read_to_string(outside).unwrap(), "safe");
}

#[test]
fn a_user_saved_export_stays_put_only_an_unchanged_managed_export_moves() {
    let case = MoveCase::new();
    let home = &case.home;
    let folder = home.with_file_name("Movies");
    fs::create_dir(&folder).unwrap();
    crate::export_folder::save_export_folder(home, folder.to_str().unwrap()).unwrap();
    let exports = Exports::default();
    for name in ["mine.mp4", "ours.mp4", "changed.mp4"] {
        let path = folder.join(name);
        fs::write(&path, name).unwrap();
        let mut record: ExportRecord = serde_json::from_value(json!({
            "path":path, "name":name, "finished_ms":1, "seconds":1,
            "bytes":name.len(), "frames":30, "whole":true, "format":"mp4",
        }))
        .unwrap();
        record.rest = exports::managed::marks(&path, name == "mine.mp4", false);
        exports.remember(home, "p", record);
    }
    fs::write(folder.join("changed.mp4"), "replaced by someone").unwrap();
    case.begin();
    case.finish();
    assert!(folder
        .join("ours.mp4")
        .canonicalize()
        .unwrap()
        .starts_with(case.target.folder()));
    for name in ["mine.mp4", "changed.mp4"] {
        assert!(!folder.join(name).is_symlink());
    }
    let records = exports::read_records(home);
    assert_eq!(records["p"].len(), 3);
    let current = records["p"].iter().find(|r| r.name == "ours.mp4").unwrap();
    assert!(Path::new(&current.path).starts_with(home.join("exports")));
    // A trial server in the same process must not change the first server's file identity.
    let other = MoveCase::new();
    drives::register(&other.home, &other.disk, FOLDERS);
    assert_eq!(drives::drive_of(&current.path), Some(case.disk.clone()));
    assert!(exports::managed::edits_own(home, current));
    drives::register(&other.home, &other.home, FOLDERS);
    assert!(exports::managed::edits_own(home, current));
}

#[test]
fn a_directory_and_a_link_under_a_mount_holder_are_not_drives() {
    use std::os::unix::fs::MetadataExt;
    let case = MoveCase::new();
    let dev = case.home.metadata().unwrap().dev();
    assert_eq!(volume(&case.disk, dev), None);
    assert_eq!(volume(&case.disk, 0), None);
    let alias = case.home.join("mount");
    symlink(&case.disk, &alias).unwrap();
    assert_eq!(volume(&alias, 0), None);
}

#[test]
fn no_room_leaves_the_original_unmodified_and_the_workers_running() {
    let case = MoveCase::new();
    let mut j = Journal::default();
    let error = j
        .begin(
            &case.home,
            case.target.clone(),
            crate::cache_cleanup::cache_floor(),
        )
        .unwrap_err();
    assert!(error.to_string().contains("Not enough room"));
    assert!(Journal::load(&case.home).unwrap().moving.is_none());
    assert!(case.home.join("media/p1/file.mov").is_file());
}

#[cfg(target_os = "linux")]
#[test]
fn a_real_cross_filesystem_copy_keeps_the_media_and_cache_on_the_other_device() {
    use std::os::unix::fs::MetadataExt;
    let case = MoveCase::new();
    let Ok(other) = tempfile::tempdir_in("/dev/shm") else {
        return;
    };
    let dev = other.path().metadata().unwrap().dev();
    if dev == case.home.metadata().unwrap().dev() {
        return;
    }
    let mut journal = Journal::load(&case.home).unwrap();
    let to = Location::reserve(other.path()).unwrap();
    journal.begin(&case.home, to, u64::MAX).unwrap();
    case.finish();
    let store = crate::store::Store::open(&case.home).unwrap();
    assert_eq!(store.cache_dir().metadata().unwrap().dev(), dev);
    let media = case.home.join("media/p1/file.mov");
    assert_eq!(media.metadata().unwrap().dev(), dev);
    assert_eq!(fs::read(media).unwrap(), vec![2; 700_000]);
}
