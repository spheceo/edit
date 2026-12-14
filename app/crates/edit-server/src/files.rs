//! Files the server keeps under its home, written as the Bun server writes
//! them (apps/server/src/files.ts): through a temporary file renamed into
//! place, so a crash mid-write leaves the old file whole, and a state file
//! that won't read is set aside rather than written over.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// A number no other file this run was given (temporary names, project ids).
pub fn next_file_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// Writes `bytes` to `path` through a temporary file beside it, synced and
/// renamed onto it.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}-{}.tmp", std::process::id(), next_file_id()));
    let tmp = PathBuf::from(tmp);
    let written = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// A JSON state file: `None` when it isn't there. One that can't be read or
/// isn't JSON is renamed to `<path>.broken-<ms>` (and `None` returned), so
/// the next write starts it again without losing it; `Err` only when it
/// can't even be set aside (nothing may then write over it).
pub fn read_state(path: &Path) -> Result<Option<Value>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return set_aside(path, &format!("couldn't be read ({error})")).map(|()| None)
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
            crate::diag::warn(
                "files",
                &format!(
                    "{} {why}: kept as {}, starting it again",
                    path.display(),
                    aside.display()
                ),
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
}
