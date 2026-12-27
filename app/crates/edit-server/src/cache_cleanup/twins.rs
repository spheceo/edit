//! What Edit holds twice takes room once. The same video lies here as a script's download and as the cloud's copy of it,
//! a graphic's pictures in every project that uses them: 18.6 GB of the 152 GB on the team's Linux machine, 25 Dec.
//! Nothing is deleted for it and no file changes: on a disk that can (APFS on every Mac, btrfs and XFS on Linux) files
//! that are the same share their blocks (edit_engine::twin), and one written later has its own again.
//!
//! After each hourly pass of the cleaner, files of the same size on the same disk are told apart by a few samples, and
//! those that agree are compared to the last byte before they share. What was found is kept in `<cache>/twins.json`, so
//! a file is looked at once, not every hour. It gives way to work: it stops, and goes on an hour later, when someone
//! plays an edit or anything runs, and reads at most `READ_MOST` a pass. The ledger counts shared bytes once.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::Path;
use std::sync::Arc;

use edit_engine::twin::{merge, Merged};

use crate::files::now_ms;
use crate::ledger::{Entry, Ledger, Twins};
use crate::App;

/// Smaller ones wouldn't give back what looking for them costs.
const LEAST: u64 = 1 << 20;
/// Read in one pass: under a minute of an SSD's time.
const READ_MOST: u64 = 24_000_000_000;
/// A file this new may still be written or sent.
const SETTLED: u64 = 6 * 3600 * 1000;
const SAMPLE: usize = 64 << 10;

/// A file as it was when it was looked at: `<dev>:<ino>:<bytes>:<written, ms>`.
fn name_of(entry: &Entry) -> String {
    let (dev, ino) = entry.file;
    format!("{dev}:{ino}:{}:{}", entry.bytes, entry.at)
}

/// Its start, middle and end.
fn sample(entry: &Entry) -> Option<Vec<u8>> {
    let file = std::fs::File::open(&entry.path).ok()?;
    let mut out = vec![0; SAMPLE * 3];
    let last = entry.bytes.checked_sub(SAMPLE as u64)?;
    for (part, at) in out.chunks_mut(SAMPLE).zip([0, last / 2, last]) {
        file.read_exact_at(part, at).ok()?;
    }
    Some(out)
}

/// The rooms of the files whose names `known` has, each with the name of the first like it.
fn rooms(entries: &[Entry], known: &BTreeMap<String, String>) -> Twins {
    let mut first: HashMap<&str, (u64, u64)> = HashMap::new();
    let mut of = HashMap::new();
    for entry in entries.iter().filter(|entry| entry.bytes >= LEAST) {
        if let Some(like) = known.get(&name_of(entry)) {
            of.insert(entry.file, *first.entry(like).or_insert(entry.file));
        }
    }
    Twins::new(of)
}

fn read(cache: &Path) -> BTreeMap<String, String> {
    std::fs::read(cache.join("twins.json"))
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok())
        .unwrap_or_default()
}

/// Told to the ledger before its first count.
pub(super) fn remembered(ledger: &Ledger, cache: &Path) {
    let known = read(cache);
    if !known.is_empty() {
        ledger.set_twins(rooms(&ledger.all(), &known));
    }
}

/// One look (blocking): what it gave back, for the log.
fn pass(ledger: &Ledger, cache: &Path, now: u64, go_on: &dyn Fn() -> bool) -> Option<String> {
    let started = std::time::Instant::now();
    let entries = ledger.all();
    let mut known = read(cache);
    let before = known.clone();
    let mut sizes: HashMap<(u64, u64), Vec<&Entry>> = HashMap::new();
    let mut files = HashSet::new();
    for entry in entries.iter().filter(|entry| entry.bytes >= LEAST) {
        if files.insert(entry.file) {
            let same = sizes.entry((entry.disk, entry.bytes)).or_default();
            same.push(entry);
        }
    }
    let here: HashSet<String> = sizes.values().flatten().map(|one| name_of(one)).collect();
    known.retain(|name, _| here.contains(name));
    let mut sizes: Vec<_> = sizes
        .into_iter()
        .filter(|(_, same)| same.len() > 1)
        .collect();
    sizes.sort_by_key(|((disk, bytes), _)| (std::cmp::Reverse(*bytes), *disk));
    let (mut looked, mut shared, mut count) = (0, 0, 0);
    let mut unable = HashSet::new();
    for ((disk, bytes), mut same) in sizes {
        if unable.contains(&disk) || same.iter().all(|one| known.contains_key(&name_of(one))) {
            continue;
        }
        if looked >= READ_MOST || !go_on() {
            break;
        }
        // One with a second name can't give its room up on a Mac: the others take after it.
        same.sort_by_key(|one| {
            let names = std::fs::symlink_metadata(&one.path).map_or(1, |meta| meta.nlink());
            (std::cmp::Reverse(names > 1), one.at)
        });
        // One of each kind of content there is at this size, with its samples.
        let mut kinds: Vec<(&Entry, String, Option<Vec<u8>>)> = Vec::new();
        for one in &same {
            if let Some(like) = known.get(&name_of(one)) {
                if !kinds.iter().any(|kind| &kind.1 == like) {
                    kinds.push((one, like.clone(), sample(one)));
                }
            }
        }
        for one in same {
            let name = name_of(one);
            let settled = now.saturating_sub(one.at) > SETTLED
                && !super::is_partial(&one.path)
                && !crate::file_pins::pinned(&one.path);
            if known.contains_key(&name) || !settled {
                continue;
            }
            let Some(seen) = sample(one) else {
                continue;
            };
            let mut found = Merged::Different;
            for (keep, kind, samples) in &kinds {
                if samples.as_ref() != Some(&seen) {
                    continue;
                }
                looked += bytes * 2;
                found = merge(Path::new(&keep.path), Path::new(&one.path), go_on);
                if found == Merged::Shared {
                    shared += bytes;
                    count += 1;
                    // On a Mac it's a new file now, under the same name.
                    ledger.note(Path::new(&one.path));
                    let shares = ledger.get(&one.path);
                    known.insert(
                        shares.as_ref().map_or_else(|| name.clone(), name_of),
                        kind.clone(),
                    );
                }
                if found != Merged::Different {
                    break;
                }
            }
            if found == Merged::Different {
                known.insert(name.clone(), name.clone());
                kinds.push((one, name, Some(seen)));
            } else if found == Merged::Unable {
                unable.insert(disk);
                break;
            }
        }
    }
    if known != before {
        let kept = serde_json::to_vec(&known)
            .map_err(|error| error.to_string())
            .and_then(|text| {
                crate::files::write_atomic(&cache.join("twins.json"), &text)
                    .map_err(|error| error.to_string())
            });
        if let Err(error) = kept {
            crate::diag::warn(
                "cache",
                &format!("keeping which files are the same: {error}"),
            );
        }
        ledger.set_twins(rooms(&ledger.all(), &known));
    }
    (count > 0).then(|| {
        format!(
            "{count} files that were here twice take their room once: {:.2} GB back in {} ms",
            shared as f64 / 1e9,
            started.elapsed().as_millis()
        )
    })
}

/// After the cleaner's pass (blocking), when nothing runs here.
pub(crate) fn run(app: &Arc<App>) {
    let quiet = || !app.blocks.playing();
    if !quiet() || !crate::remote_actions::busy_with(app).is_empty() {
        return;
    }
    let ledger = &app.platform.cleaner.ledger;
    if let Some(line) = pass(ledger, &app.store.cache_dir(), now_ms(), &quiet) {
        crate::diag::info("cache", &line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger;

    /// The same bytes twice take their room once, and are counted once; a file that only looks alike is left alone,
    /// what was looked at isn't looked at again, and one of two let go gives nothing back until the other goes too.
    /// `TWIN_DIR=/mnt/btrfs` names a disk that can share: elsewhere nothing changes.
    #[test]
    fn files_here_twice_take_their_room_once() {
        let dir = std::env::var_os("TWIN_DIR").map_or_else(std::env::temp_dir, Into::into);
        let home = tempfile::tempdir_in(dir).unwrap();
        let cache = home.path().join("cache");
        let video = home.path().join("media/p/drive/youtube/abcdefgh/video.mp4");
        let cloud = cache.join("cloud/originals/key/video.mp4");
        let near = cache.join("cloud/originals/other/video.mp4");
        let bytes: Vec<u8> = (0..3_000_017_u32)
            .map(|at| (at.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        let mut other = bytes.clone();
        other[700_000] ^= 1;
        for (path, bytes) in [(&video, &bytes), (&cloud, &bytes), (&near, &other)] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
        let ledger = Ledger::default();
        ledger.use_roots(ledger::roots_of(home.path(), &cache));
        ledger.rebuild();
        // In MB: its own record is a few bytes more.
        let held =
            |ledger: &Ledger| ledger.disks().values().map(|one| one.bytes).sum::<u64>() / 1_000_000;
        let later = now_ms() + SETTLED * 2;
        assert_eq!(pass(&ledger, &cache, now_ms(), &|| true), None, "still new");
        assert_eq!(held(&ledger), 9);
        assert_eq!(pass(&ledger, &cache, later, &|| false), None, "gives way");
        let can = edit_engine::twin::share(&video, &home.path().join("try"));
        let said = pass(&ledger, &cache, later, &|| true);
        for (path, bytes) in [(&video, &bytes), (&cloud, &bytes), (&near, &other)] {
            assert_eq!(&std::fs::read(path).unwrap(), bytes);
        }
        if !can {
            assert_eq!(said, None);
            assert_eq!(held(&ledger), 9);
            return;
        }
        assert!(said.unwrap().starts_with("1 files that were here twice"));
        assert_eq!(held(&ledger), 6);
        assert_eq!(pass(&ledger, &cache, later, &|| true), None);
        // After a restart too.
        let again = Ledger::default();
        again.use_roots(ledger::roots_of(home.path(), &cache));
        again.rebuild();
        remembered(&again, &cache);
        assert_eq!(held(&again), 6);
        assert_eq!(
            held(&{
                again.rebuild();
                again
            }),
            6
        );
        let id = |path: &Path| ledger.get(path.to_str().unwrap()).unwrap().file;
        let mut twins = ledger.twins();
        assert!(!twins.let_go(id(&near)));
        assert!(twins.let_go(id(&video)));
        assert!(!twins.let_go(id(&cloud)));
    }

    /// Measures it on a home that's a copy: `TWIN_HOME=/mnt/btrfs/home`.
    #[test]
    #[ignore = "a measurement, on files of your own"]
    fn twin_speed() {
        let home = std::path::PathBuf::from(std::env::var_os("TWIN_HOME").unwrap());
        let ledger = Ledger::default();
        ledger.use_roots(ledger::roots_of(&home, &home.join("cache")));
        ledger.rebuild();
        println!("before: {}", ledger.summary());
        for _ in 0..2 {
            let started = std::time::Instant::now();
            let said = pass(&ledger, &home.join("cache"), u64::MAX, &|| true);
            println!(
                "{said:?} in {} ms; {}",
                started.elapsed().as_millis(),
                ledger.summary()
            );
        }
    }
}
