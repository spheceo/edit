//! Save server state through the engine's atomic writer. Set unreadable state
//! aside before a new save can replace it.

use std::path::{Path, PathBuf};

use serde_json::Value;

pub(crate) use edit_engine::util::time_ms;
pub use edit_engine::util::{next_file_id, now_ms, write_atomic, write_cache};

/// Read the document as untyped JSON when a missing or invalid file means no cached data.
pub(crate) fn read_json(path: &Path) -> Option<Value> {
    optional_json(path)
}

pub(crate) fn modified_ms(metadata: &std::fs::Metadata) -> u64 {
    metadata.modified().map_or(0, time_ms)
}

/// Create only the directories leading to a file, including on its first save.
pub(crate) fn ensure_parent(path: &Path) -> std::io::Result<()> {
    path.parent().map_or(Ok(()), std::fs::create_dir_all)
}

/// Save a JSON state file, including its parent when this is the first save.
pub(crate) fn write_json(path: &Path, value: &impl serde::Serialize) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    ensure_parent(path)?;
    write_atomic(path, &bytes)
}

/// Read an optional JSON cache where an invalid file is a miss. Use
/// read_state instead when a failed read must prevent the next write.
pub(crate) fn optional_json<T: serde::de::DeserializeOwned>(path: impl AsRef<Path>) -> Option<T> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// A JSON state file: `None` when it isn't there. One that isn't JSON (or
/// UTF-8) is renamed to `<path>.broken-<ms>` (and `None` returned), so the
/// next write starts it again without losing it. `Err` when it couldn't be
/// read just now (too many open files, a disk not answering) or can't be set
/// aside: nothing may then write over it, and the next read tries again.
pub fn read_state(path: &Path) -> Result<Option<Value>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            return set_aside(path, &format!("isn't text ({error})")).map(|()| None)
        }
        Err(error) => {
            return Err(format!(
                "{} couldn't be read just now ({error}): left as it is, read again later",
                path.display()
            ))
        }
    };
    match serde_json::from_str(&text) {
        Ok(value) => Ok(Some(value)),
        Err(error) => set_aside(path, &format!("isn't valid JSON ({error})")).map(|()| None),
    }
}

fn set_aside(path: &Path, why: &str) -> Result<(), String> {
    let mut aside = path.as_os_str().to_owned();
    aside.push(format!(".broken-{}", now_ms()));
    let aside = PathBuf::from(aside);
    match std::fs::rename(path, &aside) {
        Ok(()) => {
            crate::diag::warn!(
                "files",
                "{} {why}: kept as {}, starting it again",
                path.display(),
                aside.display()
            );
            Ok(())
        }
        Err(error) => Err(format!(
            "{} {why}, and couldn't be set aside ({error}): Edit won't write over it; move it away and restart",
            path.display()
        )),
    }
}

/// `path` with a leading `~/` as the user's home folder.
pub fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => user_home().join(rest),
        None => PathBuf::from(path),
    }
}

/// The user's home folder (`$HOME`, else `.`).
pub fn user_home() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(home) if !home.is_empty() => PathBuf::from(home),
        _ => PathBuf::from("."),
    }
}

/// Whether `path` is a regular file now.
pub fn is_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_file_that_wont_read_is_set_aside_not_lost() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jobs.json");
        assert_eq!(read_state(&path).unwrap(), None);
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(read_state(&path).unwrap(), None);
        assert!(!path.exists());
        let kept: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(kept
            .iter()
            .any(|name| name.starts_with("jobs.json.broken-")));
        write_atomic(&path, b"[1]").unwrap();
        assert_eq!(read_state(&path).unwrap(), Some(serde_json::json!([1])));
    }

    #[test]
    fn a_cache_miss_never_renames_or_repairs_the_callers_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        assert_eq!(optional_json::<Value>(&path), None);
        for bytes in [&b"{\"partial\":"[..], &[255], b"{}"] {
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(optional_json::<Vec<u32>>(&path), None);
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
        std::fs::write(&path, b"[3,2]").unwrap();
        assert_eq!(optional_json::<Vec<u32>>(&path), Some(vec![3, 2]));
    }

    #[test]
    fn a_state_file_that_cant_be_opened_just_now_is_left_alone() {
        // A read that fails for the machine's reasons (here: a folder in its place; on a Mac out of file handles,
        // EMFILE) says nothing of the file: it stays, and the caller writes nothing over it.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jobs.json");
        std::fs::create_dir(&path).unwrap();
        assert!(read_state(&path)
            .unwrap_err()
            .contains("couldn't be read just now"));
        assert!(path.is_dir());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
