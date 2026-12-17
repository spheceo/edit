//! Files and directories in use by a queued export or clean. The cleaner may
//! remove an entire subtree, so a held leaf also protects its ancestors.
//! Paths here are local paths in the same spelling used by the cache ledger.
use parking_lot::Mutex;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::LazyLock,
};

static HELD: LazyLock<Mutex<HashMap<PathBuf, usize>>> = LazyLock::new(Mutex::default);

#[must_use = "keep the guard until readers and writers have finished"]
pub struct Pins(HashSet<PathBuf>);

pub fn pin(paths: impl IntoIterator<Item = impl AsRef<Path>>) -> Pins {
    let own: HashSet<_> = paths
        .into_iter()
        .map(|p| p.as_ref().to_owned())
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
    let mut held = HELD.lock();
    for path in &own {
        *held.entry(path.clone()).or_default() += 1;
    }
    Pins(own)
}

pub fn pinned(path: impl AsRef<Path>) -> bool {
    let path = path.as_ref();
    if path.as_os_str().is_empty() {
        return false;
    }
    HELD.lock()
        .keys()
        .any(|one| path.starts_with(one) || one.starts_with(path))
}

impl Drop for Pins {
    fn drop(&mut self) {
        let mut held = HELD.lock();
        for path in &self.0 {
            if let Some(n) = held.get_mut(path) {
                *n -= 1;
                if *n == 0 {
                    held.remove(path);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_holds_count_distinct_readers_and_protect_parent_sweeps() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("chunks");
        let file = dir.join("first");
        let first = pin([&file, &file]);
        assert!(pinned(&dir));
        assert!(!pinned(dir.join("other")));
        let folder = pin([&dir]);
        let again = pin([&file]);
        assert!(pinned(dir.join("other")));
        assert!(!pinned(root.path().join("chunks-2")));
        drop(first);
        drop(folder);
        assert!(pinned(&file));
        drop(again);
        assert!(!pinned(&dir));
        let _empty = pin([""]);
        assert!(!pinned(&file));
    }
}
