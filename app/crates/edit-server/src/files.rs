//! Save server state through the engine's atomic writer. Set unreadable state
//! aside before a new save can replace it.

use crate::ResultMessage;
use std::path::{Path, PathBuf};

use serde_json::Value;

pub(crate) use edit_engine::util::time_ms;
pub use edit_engine::util::{next_file_id, now_ms, write_atomic, write_cache};

/// Lowercase ASCII words joined by one dash. Existing picture and support
/// paths keep a dash that lands exactly at the truncation boundary.
pub(crate) fn slug_prefix(text: &str, limit: usize) -> String {
    let mut out = String::with_capacity(text.len().min(limit));
    let mut gap = false;
    for c in text.to_lowercase().chars() {
        if !c.is_ascii_alphanumeric() {
            gap = true;
            continue;
        }
        if gap && !out.is_empty() {
            out.push('-');
        }
        if out.len() == limit {
            break;
        }
        out.push(c);
        if out.len() == limit {
            break;
        }
        gap = false;
    }
    out
}

/// A complete folder name never ends with a dash.
pub(crate) fn slug(text: &str, limit: usize) -> String {
    let mut out = slug_prefix(text, limit);
    if out.ends_with('-') {
        out.pop();
    }
    out
}

/// Strip a single ASCII extension for the file handed to an effect page.
pub(crate) fn effect_stem(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !ext.is_empty() && ext.bytes().all(|c| c.is_ascii_alphanumeric()) => {
            stem
        }
        _ => name,
    }
}

/// A private folder for one piece of work, gone with it.
pub struct Scratch(tempfile::TempDir);

impl Scratch {
    pub fn new(cache: &Path, prefix: &str) -> std::io::Result<Self> {
        std::fs::create_dir_all(cache)?;
        tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(cache)
            .map(Self)
    }

    pub fn path(&self) -> &Path {
        self.0.path()
    }
}

/// Build a complete folder beside its destination. The previous version remains
/// available during downloads and can be restored if the final rename fails.
pub(crate) struct FolderUpdate {
    scratch: Scratch,
    next: PathBuf,
    destination: PathBuf,
}

impl FolderUpdate {
    pub(crate) async fn begin(path: PathBuf, prefix: &'static str) -> Result<Self, String> {
        crate::blocking(move || Self::new(&path, prefix))
            .await?
            .or_message()
    }

    pub(crate) async fn install_json(self, name: &'static str, value: Value) -> Result<(), String> {
        crate::tool_work(move || {
            write_json(&self.path().join(name), &value).or_message()?;
            self.install_if(|_| true).map(|_| ())
        })
        .await
    }

    pub(crate) fn new(destination: &Path, prefix: &str) -> std::io::Result<Self> {
        let parent = destination
            .parent()
            .ok_or(std::io::ErrorKind::InvalidInput)?;
        let scratch = Scratch::new(parent, prefix)?;
        let next = scratch.path().join("next");
        std::fs::create_dir(&next)?;
        Ok(Self {
            scratch,
            next,
            destination: destination.to_owned(),
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.next
    }

    /// Only the final local exchange is serialized. Check ownership again under
    /// the lock so a transfer can't displace a newer edit while waiting.
    pub(crate) fn install_if(self, prepare: impl FnOnce(&Path) -> bool) -> Result<bool, String> {
        static EXCHANGE: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
        let _guard = EXCHANGE.lock();
        if !prepare(&self.next) {
            return Ok(false);
        }
        let dir = &self.destination;
        let old = self.scratch.path().join("previous");
        let had = dir.try_exists().or_message()?;
        if had {
            std::fs::rename(dir, &old).or_message()?;
        }
        if let Err(error) = std::fs::rename(&self.next, dir) {
            if had && std::fs::rename(&old, dir).is_err() {
                let _ = self.scratch.0.keep();
                return Err(format!(
                    "{error}; the previous version is safe at {}",
                    old.display()
                ));
            }
            return Err(error.to_string());
        }
        Ok(true)
    }
}

#[cfg(test)]
#[tokio::test]
async fn parallel_caption_sets_always_publish_their_own_stills_and_answer() {
    let home = tempfile::tempdir().unwrap();
    let target = home.path().join("captions/p");
    let begin = || FolderUpdate::begin(target.clone(), ".captions-");
    let a = begin().await.unwrap();
    let b = begin().await.unwrap();
    for (stage, name) in [(&a, "first"), (&b, "second")] {
        std::fs::write(stage.path().join("still-0.jpg"), name).unwrap();
    }
    let (a, b) = tokio::join!(
        a.install_json("answer.json", Value::from("first")),
        b.install_json("answer.json", Value::from("second"))
    );
    a.unwrap();
    b.unwrap();
    let answer = read_json(&target.join("answer.json")).unwrap();
    let still = std::fs::read_to_string(target.join("still-0.jpg")).unwrap();
    assert_eq!(answer, still);
    let bad = begin().await.unwrap();
    std::fs::create_dir(bad.path().join("answer.json")).unwrap();
    assert!(bad.install_json("answer.json", Value::Null).await.is_err());
    assert_eq!(read_json(&target.join("answer.json")), Some(answer));
    assert_eq!(
        std::fs::read_to_string(target.join("still-0.jpg")).unwrap(),
        still
    );
}

#[cfg(test)]
#[test]
fn independent_folder_updates_keep_the_last_complete_version_even_after_a_failed_rename() {
    let home = tempfile::tempdir().unwrap();
    let target = home.path().join("fonts/font");
    let update = |bytes: &[u8]| {
        let stage = FolderUpdate::new(&target, ".transfer-").unwrap();
        std::fs::write(stage.path().join("face.ttf"), bytes).unwrap();
        stage
    };
    let first = update(b"first");
    let second = update(b"second");
    let remote = update(b"remote");
    assert_ne!(first.path(), second.path());
    assert!(first.install_if(|_| true).unwrap());
    assert!(!remote.install_if(|_| !target.exists()).unwrap());
    assert_eq!(std::fs::read(target.join("face.ttf")).unwrap(), b"first");
    assert!(second.install_if(|_| true).unwrap());
    let broken = update(b"partial");
    std::fs::remove_dir_all(broken.path()).unwrap();
    assert!(broken.install_if(|_| true).is_err());
    assert_eq!(std::fs::read(target.join("face.ttf")).unwrap(), b"second");
    let cancelled = update(b"abandoned");
    drop(cancelled);
    assert_eq!(
        std::fs::read_dir(target.parent().unwrap()).unwrap().count(),
        1
    );
}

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

/// Preserve the one-space indentation of the readable job, upload and
/// export histories. The owner decides when its directory can be made.
pub(crate) fn write_history(
    path: &Path,
    rows: &(impl serde::Serialize + ?Sized),
) -> std::io::Result<()> {
    let mut text = Vec::new();
    let format = serde_json::ser::PrettyFormatter::with_indent(b" ");
    rows.serialize(&mut serde_json::Serializer::with_formatter(
        &mut text, format,
    ))
    .map_err(std::io::Error::other)?;
    write_atomic(path, &text)
}

/// Write compact JSON into an existing directory. In particular, a background
/// save must not recreate a project that was removed while the work ran.
/// Finish serializing before replacing any previous, readable copy.
pub(crate) fn write_compact_json(
    path: &Path,
    value: &impl serde::Serialize,
) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    write_atomic(path, &bytes)
}

#[test]
fn a_newer_record_does_not_hide_the_readable_rows_before_and_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rows.json");
    for (text, expected) in [
        (r#"[1,{"new":true},3,null,1]"#, vec![1, 3, 1]),
        (r#"{"rows":[2]}"#, vec![]),
        ("[1,2", vec![]),
    ] {
        std::fs::write(&path, text).unwrap();
        let rows = read_rows::<u32>(&path);
        assert_eq!(rows, expected);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }
}

#[test]
fn compact_json_recovers_from_a_failed_save_without_replacing_the_last_copy() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kept/state.json");
    let value = serde_json::json!({"label":"🎥\nword","data":[true,1.25,null]});
    assert_eq!(
        write_compact_json(&path, &value).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    ensure_parent(&path).unwrap();
    write_compact_json(&path, &value).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), value.to_string());
    let unsupported = std::collections::BTreeMap::from([((1, 2), 4)]);
    assert!(write_compact_json(&path, &unsupported).is_err());
    assert_eq!(read_json(&path).as_ref(), Some(&value));
    write_compact_json(&path, &vec![1, 2]).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"[1,2]");
}

/// Save a JSON state file, including its parent when this is the first save.
pub(crate) fn write_json(path: &Path, value: &impl serde::Serialize) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    ensure_parent(path)?;
    write_atomic(path, &bytes)
}

pub(crate) fn read_rows<T: serde::de::DeserializeOwned>(path: impl AsRef<Path>) -> Vec<T> {
    let rows = optional_json::<Vec<Value>>(path).unwrap_or_default();
    crate::fields::readable_rows(rows)
}

/// Read an optional JSON cache where an invalid file is a miss. Use
/// read_state instead when a failed read must prevent the next write.
pub(crate) fn optional_json<T: serde::de::DeserializeOwned>(path: impl AsRef<Path>) -> Option<T> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Hold across the whole read, change and atomic rename, never a download.
/// Two writers to different files can proceed at the same time.
pub(crate) fn state_lock(path: &Path) -> std::sync::Arc<parking_lot::Mutex<()>> {
    use crate::keyed_locks::KeyedLocks;
    static LOCKS: std::sync::LazyLock<KeyedLocks<PathBuf, parking_lot::Mutex<()>>> =
        std::sync::LazyLock::new(KeyedLocks::default);
    LOCKS.get(path)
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

#[test]
fn old_paths_keep_their_separator_and_extension_rules() {
    let name = format!("{} / clip.mp4", "A".repeat(39));
    assert_eq!(
        slug_prefix(effect_stem(&name), 40),
        format!("{}-", "a".repeat(39))
    );
    assert_eq!(slug(effect_stem(&name), 40), "a".repeat(39));
    assert_eq!(slug(" ...Reenie,  Beanie / 2 ’", 60), "reenie-beanie-2");
    assert_eq!(slug("ÄÄÄ", 60), "");
    assert_eq!(effect_stem("one.two.mp4"), "one.two");
    assert_eq!(effect_stem("one.two 3"), "one.two 3");
}
