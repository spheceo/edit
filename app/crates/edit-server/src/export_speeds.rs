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
