//! How fast this computer does each part of an export, measured as it does
//! them (export_speeds.ts; Sphe, Nov 17), so the Export dialog's times come
//! from this machine and not a guess: the export in seconds a frame, and the
//! figures the Bun server's other parts teach (graphics, review copies,
//! uploads, publishing, downloads, farm chunks) kept as they're read. Each new
//! measurement moves its figure part of the way (`PULL`: a run that went oddly
//! doesn't throw it); kept in `<home>/speeds.json`, the same file the Bun
//! server keeps. A figure never measured is absent, and the time that needs it
//! isn't shown until it is.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use parking_lot::Mutex;
use serde_json::{Map, Value};

use crate::files::write_atomic;

/// How far each new measurement moves its figure.
const PULL: f64 = 0.4;

fn kept() -> &'static Mutex<HashMap<PathBuf, Map<String, Value>>> {
    static KEPT: OnceLock<Mutex<HashMap<PathBuf, Map<String, Value>>>> = OnceLock::new();
    KEPT.get_or_init(|| Mutex::new(HashMap::new()))
}

fn file(home: &Path) -> PathBuf {
    home.join("speeds.json")
}

/// Every figure measured on this home (`<home>/speeds.json`), read once and kept.
pub fn read(home: &Path) -> Map<String, Value> {
    let mut kept = kept().lock();
    if let Some(known) = kept.get(home) {
        return known.clone();
    }
    let given = std::fs::read_to_string(file(home))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| match value {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default();
    kept.insert(home.to_path_buf(), given.clone());
    given
}

/// One figure, when it's been measured.
pub fn figure(home: &Path, key: &str) -> Option<f64> {
    read(home)
        .get(key)
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0)
}

fn note(home: &Path, key: &str, value: f64) {
    if !value.is_finite() || value <= 0.0 {
        return;
    }
    // Export and download samples land on different workers. Keep the whole
    // read-modify-write sequence together, including the atomic rename.
    static WRITE: Mutex<()> = Mutex::new(());
    let _writing = WRITE.lock();
    let mut now = read(home);
    let next = match now.get(key).and_then(Value::as_f64) {
        Some(before) => before + (value - before) * PULL,
        None => value,
    };
    now.insert(key.to_owned(), Value::from(next));
    kept().lock().insert(home.to_path_buf(), now.clone());
    // Kept for this run when it can't be written.
    let _ = serde_json::to_vec(&Value::Object(now))
        .map_err(std::io::Error::other)
        .and_then(|text| write_atomic(&file(home), &text));
}

pub fn note_graphic(home: &Path, map: bool, frames: u64, seconds: f64) {
    if frames >= 10 && seconds >= 2. {
        note(
            home,
            if map { "map_fps" } else { "graphic_fps" },
            frames as f64 / seconds,
        );
    }
}
pub(crate) fn note_copy(home: &Path, video: f64, seconds: f64) {
    if video >= 5. && seconds >= 0.5 {
        note(home, "copy_spv", seconds / video);
    }
}
pub(crate) fn note_publish(home: &Path, video: f64, seconds: f64) {
    if video >= 5. && seconds >= 0.2 {
        note(home, "publish_spv", seconds / video);
    }
}

/// The first callback may include resumable parts. End the clock when
/// the object store acknowledges the upload, after buffering drains.
#[derive(Default)]
pub(crate) struct Upload {
    first: Option<(std::time::Instant, u64)>,
    total: u64,
    done: u64,
}
impl Upload {
    pub(crate) fn tick(&mut self, done: u64, total: u64) {
        if self.first.is_none() || done < self.done || total != self.total {
            self.first = Some((std::time::Instant::now(), done));
        }
        self.done = done;
        self.total = total;
    }
    pub(crate) fn finished(&self, home: &Path) {
        if let Some((start, skipped)) = self.first {
            let seconds = start.elapsed().as_secs_f64();
            let bytes = self.total.saturating_sub(skipped);
            if bytes > 1_000_000 && seconds >= 1. {
                note(home, "upload_bps", bytes as f64 / seconds);
            }
        }
    }
}

/// Small bursts of blocks do not estimate sustained throughput.
pub(crate) fn note_download(home: &Path, bytes: u64, seconds: f64) {
    if bytes >= 8_000_000 && seconds >= 2. {
        note(home, "download_bps", bytes as f64 / seconds);
    }
}

/// A whole export of `frames` that took `seconds`. Short runs say little and aren't counted.
pub fn note_export(home: &Path, frames: i64, seconds: f64) {
    if frames < 30 || seconds < 1.0 {
        return;
    }
    note(home, "export_spf", seconds / frames as f64);
}

/// Seconds an export takes a frame here, when measured.
pub fn export_spf(home: &Path) -> Option<f64> {
    figure(home, "export_spf")
}

/// For tests: forget what was read (the file stays).
pub fn forget(home: &Path) {
    kept().lock().remove(home);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retry_or_tiny_sample_cannot_inflate_the_share_estimate() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path();
        note_graphic(path, false, 9, 5.);
        note_copy(path, 4., 6.);
        assert!(read(path).is_empty());
        note_graphic(path, true, 20, 2.);
        note_copy(path, 20., 2.);
        note_publish(path, 10., 2.);
        assert_eq!(figure(path, "copy_spv"), Some(0.1));
        assert_eq!(figure(path, "publish_spv"), Some(0.2));
        assert_eq!(figure(path, "map_fps"), Some(10.));
        let mut upload = Upload::default();
        upload.tick(1_500_000, 2_000_000);
        upload.first = Some((
            std::time::Instant::now() - std::time::Duration::from_secs(2),
            1_500_000,
        ));
        upload.finished(path);
        assert!(figure(path, "upload_bps").is_none());
        upload.tick(0, 2_000_000);
        assert_eq!(upload.first.unwrap().1, 0);
        upload.first = Some((
            std::time::Instant::now() - std::time::Duration::from_secs(2),
            0,
        ));
        upload.tick(2_000_000, 2_000_000);
        upload.finished(path);
        assert!((500_000.0..=1_000_000.).contains(&figure(path, "upload_bps").unwrap()));
    }
    #[test]
    fn each_export_moves_the_figure_part_of_the_way_and_keeps_the_others() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("speeds.json"),
            r#"{"upload_bps": 5000000}"#,
        )
        .unwrap();
        assert_eq!(export_spf(home.path()), None);
        note_export(home.path(), 10, 100.0);
        assert_eq!(export_spf(home.path()), None, "too short to count");
        note_export(home.path(), 1000, 10.0);
        assert_eq!(export_spf(home.path()), Some(0.01));
        note_export(home.path(), 1000, 20.0);
        let now = export_spf(home.path()).unwrap();
        assert!((now - 0.014).abs() < 1e-9, "{now}");
        forget(home.path());
        let written: Value = serde_json::from_str(
            &std::fs::read_to_string(home.path().join("speeds.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(written["upload_bps"], 5_000_000);
        assert!((written["export_spf"].as_f64().unwrap() - 0.014).abs() < 1e-9);
    }
}
