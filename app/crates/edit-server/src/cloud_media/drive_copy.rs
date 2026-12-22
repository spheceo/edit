//! A script's Drive recording has an immutable key shared by its editors.
//! Prefer the relay's Drive→R2 copy, and keep the normal upload journal
//! until HEAD confirms the expected size or a local upload succeeds.
//! The key ends in the file's name, and two computers can know one recording
//! by two names, so an upload goes to the key it was first registered under
//! (`registered`). Dec 21: 19 recordings already in the cloud as `<id>.mp4`
//! were tried again under their Drive names every half hour for a day, with
//! 30 GB kept on the disk for them.
use super::{drive_id_ok, get_record, local_path, ready_original, upload_later, Upload};
use crate::{cloud::valid_key, App};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_secs(2);
const STALL: Duration = Duration::from_secs(600);

pub(crate) fn matching(file: &str, key: &str) -> bool {
    drive_id_ok(file)
        && valid_key(key)
        && key
            .strip_prefix(&format!("edit/originals/drive/{file}/"))
            .is_some_and(|leaf| !leaf.contains('/') && !leaf.ends_with(".master.mp4"))
}

/// An original from a script already on another computer can be brought
/// down without asking Google for a second copy or requiring a Drive token.
pub(crate) async fn ready(app: &App, file: &str) -> Option<PathBuf> {
    if !app.cloud.enabled() || !drive_id_ok(file) {
        return None;
    }
    let row = get_record(app, &format!("drive:{file}")).await.ok()??;
    let key = ready_original(Some(&row))?;
    if !matching(file, &key) {
        return None;
    }
    let here = local_path(&app.store.cache_dir(), &key);
    if !here.is_file() {
        let bytes = app.cloud.head(&key).await.ok()??.size;
        if bytes == 0 || (row.bytes() > 0 && row.bytes() != bytes) {
            return None;
        }
        super::local_first::room(app, bytes).ok()?;
        super::fetch_key(app, &key, &here).await.ok()?;
    }
    let meta = crate::drives::file(&here, |path| path.symlink_metadata())
        .await
        .ok()?;
    (meta.is_file() && meta.len() > 0 && (row.bytes() == 0 || row.bytes() == meta.len()))
        .then_some(here)
}

/// The import already has a playable file. Register a restartable upload
/// without waiting on Drive or R2 on the caller's critical path.
pub(crate) fn behind(app: &Arc<App>, file: &str, path: &Path, name: &str, duration: f64) {
    if !app.cloud.enabled() || !drive_id_ok(file) {
        return;
    }
    let Ok(meta) = crate::drives::file_blocking(path, |path| path.symlink_metadata()) else {
        return;
    };
    if !meta.is_file() || meta.len() == 0 {
        return;
    }
    let source = format!("drive:{file}");
    let key = crate::script::streamed::original_key(&source, name);
    if !matching(file, &key) {
        return;
    }
    upload_later(
        app,
        Upload {
            file: path.to_string_lossy().into_owned(),
            source,
            size: meta.len(),
            duration,
            original_key: key,
            upload_original: true,
            proxy: None,
            local: None,
            remove_after: None,
            name: Some(name.to_owned()),
        },
    );
}

/// A script can replace compilation/00.mp4 before a suspended transfer
/// restarts. Never satisfy an old Drive recording from those new bytes.
pub(super) fn identity(upload: &Upload) -> std::io::Result<Option<Value>> {
    use std::os::unix::fs::MetadataExt;
    if !upload.source.starts_with("drive:") || !upload.upload_original {
        return Ok(None);
    }
    let path = Path::new(&upload.file);
    let meta = match crate::drives::file_blocking(path, |path| path.symlink_metadata()) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok((meta.is_file() && meta.len() == upload.size).then(|| {
        json!([
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec()
        ])
    }))
}

pub(super) fn changed(
    upload: &Upload,
    args: &serde_json::Map<String, Value>,
) -> std::io::Result<bool> {
    let Some(old) = args.get("driveFile").filter(|_| upload.upload_original) else {
        return Ok(false);
    };
    Ok(identity(upload)?.as_ref() != Some(old))
}

#[derive(Default)]
struct Clock {
    awake: Duration,
    moved: Duration,
    unreachable: Option<Duration>,
    sent: Option<u64>,
}
impl Clock {
    fn tick(&mut self, request: Duration, pause: Duration) {
        self.awake += request + if pause > POLL * 5 { POLL } else { pause };
    }
    fn observed(&mut self, bytes: Option<u64>) -> bool {
        self.unreachable = None;
        if bytes.is_some_and(|n| self.sent.is_none_or(|was| n > was)) {
            self.sent = bytes;
            self.moved = self.awake;
            true
        } else {
            false
        }
    }
    fn down(&mut self) {
        self.unreachable.get_or_insert(self.awake);
    }
    fn stalled(&self, size: u64) -> bool {
        self.awake - self.unreachable.unwrap_or(self.moved) > STALL
            || self.awake > Duration::from_secs(1800) + Duration::from_millis(size / 2000)
    }
}

/// The cloud has another version of this recording: this one never goes up, so it isn't tried again.
pub(super) const OTHER: &str = "the cloud has a different version of this Drive recording";

/// The key `upload`'s recording is registered under when that isn't its own; `Err(OTHER)` when what's there is another
/// file.
pub(super) async fn registered(app: &App, upload: &Upload) -> Result<Option<String>, String> {
    let Some(file) = upload.source.strip_prefix("drive:") else {
        return Ok(None);
    };
    if !matching(file, &upload.original_key) {
        return Ok(None);
    }
    let Some(record) = get_record(app, &upload.source).await? else {
        return Ok(None);
    };
    if record.original_ready && record.bytes() != 0 && record.bytes() != upload.size {
        return Err(OTHER.into());
    }
    Ok(
        (record.original_key != upload.original_key && matching(file, &record.original_key))
            .then_some(record.original_key),
    )
}

/// Only the dedicated Drive namespace can start a copy. Never copy a raw
/// recording over a folder master, a generated proxy or a shared SHA key.
pub(super) async fn attempt(app: &Arc<App>, upload: &Upload, job: &str) -> Result<bool, String> {
    let Some(file) = upload.source.strip_prefix("drive:") else {
        return Ok(false);
    };
    let key = &upload.original_key;
    if !matching(file, key) {
        return Ok(false);
    }
    if let Some(record) = get_record(app, &upload.source).await? {
        if record.original_key != *key || (record.bytes() != 0 && record.bytes() != upload.size) {
            return Err("the Drive recording has a different registered original".into());
        }
    }
    let resumed = app
        .jobs
        .get(job)
        .and_then(|j| j.args.get("driveJob")?.as_str().map(str::to_owned));
    let id = if let Some(id) = resumed {
        id
    } else {
        let started = app
            .cloud
            .relay_json("jobs/drive", &json!({"file":file,"key":key}))
            .await;
        if let Err(error) = &started {
            if error.temporary() {
                return Err(error.message().to_owned());
            }
        }
        let Some(id) = started
            .ok()
            .and_then(|s| s.get("id")?.as_str().map(str::to_owned))
            .filter(|s| !s.is_empty())
        else {
            return Ok(false);
        };
        app.jobs.patch(
            job,
            [("driveJob".to_owned(), json!(id))].into_iter().collect(),
        );
        id
    };
    let request = json!({"id":id,"key":key});
    let mut clock = Clock::default();
    loop {
        if app.cloud_media.stopping.load(Ordering::Acquire) || app.jobs.person_cancelled(job) {
            return Err("the Drive upload stopped".into());
        }
        let began = Instant::now();
        let answer = app.cloud.relay_json("jobs/status", &request).await;
        clock.tick(began.elapsed(), Duration::ZERO);
        if let Ok(status) = answer {
            let sent = status.get("bytes").and_then(Value::as_u64);
            match status.get("status").and_then(Value::as_str) {
                Some("complete") => {
                    if sent.is_some_and(|n| n != 0 && n != upload.size) {
                        return Err("the relay copied a different Drive recording".into());
                    }
                    return Ok(true);
                }
                Some("errored" | "cancelled" | "canceled" | "failed") => return Ok(false),
                _ => {}
            }
            if clock.observed(sent) {
                app.jobs.progressed(job);
            }
        } else {
            clock.down();
        }
        if clock.stalled(upload.size) {
            // If the relay may still be writing, keep the job for another
            // check instead of racing a PUT to the same immutable key.
            app.cloud
                .relay_json("jobs/cancel", &request)
                .await
                .map_err(|e| e.message().to_owned())?;
            return Ok(false);
        }
        let slept = Instant::now();
        tokio::time::sleep(POLL).await;
        clock.tick(Duration::ZERO, slept.elapsed());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_suspend_is_not_a_stalled_transfer_but_ten_minutes_awake_is() {
        let mut clock = Clock::default();
        assert!(clock.observed(Some(64000)));
        clock.tick(Duration::ZERO, Duration::from_secs(660));
        clock.down();
        assert!(!clock.stalled(1234567));
        assert!(!clock.observed(Some(100)));
        assert_eq!(clock.sent, Some(64000));
        assert!(clock.observed(Some(100000)));
        clock.down();
        for _ in 0..301 {
            clock.tick(Duration::ZERO, POLL);
            clock.down();
        }
        assert!(clock.stalled(1234567));
    }
    #[test]
    fn a_same_size_replacement_cannot_resume_an_earlier_recording() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("00.mp4");
        std::fs::write(&path, b"data").unwrap();
        let upload = Upload {
            file: path.to_string_lossy().into_owned(),
            source: "drive:abc".into(),
            size: 4,
            duration: 1.,
            original_key: "edit/originals/drive/abc/file.mp4".into(),
            upload_original: true,
            proxy: None,
            local: None,
            remove_after: None,
            name: None,
        };
        let args = super::super::args_of(&upload);
        assert!(!changed(&upload, &args).unwrap());
        let other = home.path().join("replacement");
        std::fs::write(&other, b"else").unwrap();
        std::fs::rename(other, path).unwrap();
        assert!(changed(&upload, &args).unwrap());
    }

    #[test]
    fn accepts_only_the_recordings_own_raw_drive_key() {
        assert!(matching("abc", "edit/originals/drive/abc/A.mp4"));
        for key in [
            "edit/originals/drive/def/A.mp4",
            "edit/originals/drive/abc/A.master.mp4",
            "edit/originals/drive/abc/../A.mp4",
            "edit/originals/sha256/abc/A.mp4",
            "edit/proxies/drive/abc/A.mp4",
        ] {
            assert!(!matching("abc", key));
        }
    }
}
