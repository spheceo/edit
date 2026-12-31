//! Reuse a previous archive only when its identity matches the engine manifest.
//! Never write to a missing user path or alter the manifest to arrange reuse.
use super::{App, ExportRecord};
use crate::fields::Fields as _;
use edit_engine::chunks::Manifest;
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

pub(super) struct Copy {
    pub manifest: Manifest,
    pub file: PathBuf,
    _dir: tempfile::TempDir,
}

fn matches(record: &ExportRecord, id: &str, prior: &Manifest) -> Option<String> {
    let key = record.cloud_key.as_deref()?;
    if prior.size == 0
        || record.bytes != Some(prior.size)
        || Path::new(&record.path) != prior.output
        || !key.starts_with(&format!("edit/exports/{id}/"))
        || !crate::cloud::valid_key(key)
        || !key.ends_with(&format!("/{}", record.name))
    {
        return None;
    }
    // Path and length can be shared by two distinct revisions.
    let stamp = record
        .rest
        .get("archiveModifiedNs")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<u64>().ok())
        .or_else(|| {
            let stamp = record.rest.get("localExportIdentity")?;
            stamp
                .unsigned("mtime")?
                .checked_mul(1_000_000_000)?
                .checked_add(stamp.unsigned("mtimeNs")?)
        })?;
    (stamp == prior.modified_ns).then(|| key.to_owned())
}

pub(super) fn restore(
    app: &Arc<App>,
    id: &str,
    dir: &Path,
    stop: &AtomicBool,
    announce: impl FnOnce(),
) -> Option<Arc<Copy>> {
    if !app.cloud.enabled() || stop.load(Ordering::Acquire) {
        return None;
    }
    let manifest: Manifest =
        serde_json::from_slice(&std::fs::read(dir.join("manifest-v1.json")).ok()?).ok()?;
    if !crate::drives::answering(&manifest.output)
        || manifest.output.try_exists().ok()?
        || manifest.chunks.is_empty()
    {
        return None;
    }
    let key = app
        .exports
        .list(app.store.home(), id)
        .iter()
        .find_map(|(r, _)| matches(r, id, &manifest))?;
    if crate::cache_cleanup::free_bytes(dir)
        < manifest
            .size
            .saturating_add(crate::cache_cleanup::reserve_for(dir))
    {
        return None;
    }
    let runtime = tokio::runtime::Handle::try_current()
        .ok()
        .or_else(|| app.effects.runtime())?;
    let temp = tempfile::Builder::new()
        .prefix(".previous-")
        .tempdir_in(dir)
        .ok()?;
    let file = temp.path().join(manifest.output.file_name()?);
    let row = crate::jobs::key_of("export", id, "");
    let weak = Arc::downgrade(app);
    let report: crate::cloud::Report = Arc::new(move |_, _| {
        if let Some(app) = weak.upgrade() {
            app.jobs.beat(&row);
        }
    });
    announce();
    let downloaded = runtime.block_on(async {
        let transfer = app.cloud.download(&key, &file, Some(report));
        tokio::pin!(transfer);
        loop {
            tokio::select! {
                outcome = &mut transfer => break outcome.is_ok(),
                () = tokio::time::sleep(Duration::from_millis(200)) => {
                    if stop.load(Ordering::Acquire) {break false;}
                }
            }
        }
    });
    if !downloaded || super::file_stamp(&file, manifest.size).is_none() {
        return None;
    }
    Some(Arc::new(Copy {
        manifest,
        file,
        _dir: temp,
    }))
}

/// Older builds rendered speculative exports into this cache. Retire
/// recognized files only, without following symlinks or entering subfolders.
pub(crate) fn retire_ahead(cache: &Path) {
    let dir = cache.join("ahead");
    if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return;
    }
    let Ok(entries) = dir.read_dir() else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|k| k.is_file())
            && path.extension().is_some_and(|ext| ext == "mp4")
            && path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(crate::store::valid_id)
            && !crate::file_pins::pinned(&path)
        {
            let _ = std::fs::remove_file(path);
        }
    }
    let _ = std::fs::remove_dir(dir);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn archived_reuse_requires_the_same_version_and_project() {
        let prior:Manifest = serde_json::from_value(serde_json::json!({"version":1,"output":"/x/a.mp4","size":100,"modified_ns":1234567890123456789u64,"fps":30,"chunks":[]})).unwrap();
        let mut listed:ExportRecord = serde_json::from_value(serde_json::json!({"name":"a.mp4","path":"/x/a.mp4","bytes":100,"cloudKey":"edit/exports/p/xyz/a.mp4","seconds":1,"finished_ms":1234,"frames":30,"format":"h264"})).unwrap();
        assert!(matches(&listed, "p", &prior).is_none());
        listed
            .rest
            .insert("archiveModifiedNs".into(), "1234567890123456789".into());
        assert!(matches(&listed, "q", &prior).is_none());
        assert!(matches(&listed, "p", &prior).is_some());
        listed
            .rest
            .insert("archiveModifiedNs".into(), "1234567890123456788".into());
        assert!(matches(&listed, "p", &prior).is_none());
    }
    #[test]
    fn old_ahead_cleanup_skips_held_and_unrecognized_files() {
        let cache = tempfile::tempdir().unwrap();
        let dir = cache.path().join("ahead");
        std::fs::create_dir_all(&dir).unwrap();
        let held = dir.join("p1.mp4");
        let old = dir.join("p2.mp4");
        let keep = dir.join("notes.txt");
        for path in [&held, &old, &keep] {
            std::fs::write(path, "ok").unwrap();
        }
        let _pin = crate::file_pins::pin([&held]);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&keep, dir.join("p3.mp4")).unwrap();
        retire_ahead(cache.path());
        assert!(held.exists() && keep.exists() && !old.exists());
        #[cfg(unix)]
        assert!(dir.join("p3.mp4").is_symlink());
    }
}
