//! Faces in footage: Apple's Vision face detector on small frames of the
//! light preview, two a second of source, kept per file in its cache dir
//! (`faces-v1.json`) so a second run, another project using the same
//! footage, or a re-run reads them back. Off macOS YuNet finds them
//! (`face_model`), kept in its own file (`faces-yunet-v1.json`), with a Mac's
//! Vision faces read first where the cloud brought them (`cloud_media.ts`).
//! Placing subtitles and captions around them is the server's.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::samples::{self, Scan};
use parking_lot::Mutex;

/// The faces found at each sample index ([x0, y0, x1, y1] shares of the frame).
pub type Faces = BTreeMap<i64, Vec<[f32; 4]>>;
/// Samples per second of source.
pub const RATE: f64 = 2.0;
/// The analysis's file in the media's cache dir; a new method is a new file.
#[cfg(target_os = "macos")]
const FILE: &str = "faces-v1.json";
/// YuNet's (off macOS): its own file, never taken for Vision's.
#[cfg(not(target_os = "macos"))]
const FILE: &str = "faces-yunet-v1.json";
/// Vision's file, read first off macOS when a Mac's analysis came down from the cloud.
#[cfg(not(target_os = "macos"))]
const VISION_FILE: &str = "faces-v1.json";
/// How wide the frames looked at are.
const WIDE: u32 = 640;
/// Faces the detector is less sure of are ignored.
const SURE: f32 = 0.5;
/// Faces smaller than this share of the picture's height are ignored (far
/// in the background, or not faces at all).
const SMALLEST: f32 = 0.03;
/// One analysis per file at a time (a second caller waits and reads it).
static BUSY: Mutex<Option<HashMap<PathBuf, Arc<Mutex<()>>>>> = Mutex::new(None);

/// The lock held while `path` is analysed.
pub fn lock_for(path: &Path) -> Arc<Mutex<()>> {
    BUSY.lock()
        .get_or_insert_with(HashMap::new)
        .entry(path.to_path_buf())
        .or_default()
        .clone()
}

/// The faces at `indexes` (source seconds × RATE) of the footage at
/// `source` (`size` its picture size): from its cache, the rest found now.
/// Blocking: call from spawn_blocking.
pub fn detect(
    source: &Path,
    size: (u32, u32),
    indexes: &BTreeSet<i64>,
) -> Result<BTreeMap<i64, Vec<[f32; 4]>>, String> {
    let lock = lock_for(source);
    let _held = lock.lock();
    let file = crate::util::media_cache(source).map(|dir| dir.join(FILE));
    samples::fill(
        file,
        indexes,
        cached(source).unwrap_or_default(),
        |missing| look(source, size, missing),
    )
}

/// Finds the faces at `indexes` (sorted): the light preview decoded small
/// (by AVFoundation on a Mac, FFmpeg elsewhere), in up to three stretches
/// side by side, each frame given to Vision on a Mac, YuNet elsewhere.
fn look(source: &Path, size: (u32, u32), indexes: &[i64]) -> Result<Faces, String> {
    Scan {
        width: WIDE,
        rate: RATE,
        reader_fps: RATE,
        batch: if cfg!(target_os = "macos") { 400 } else { 12 },
        name: "face",
    }
    .run(source, size, indexes, |bgra, wide, high| {
        #[cfg(target_os = "macos")]
        let seen = crate::mac_media::faces(bgra, wide, high)?;
        #[cfg(not(target_os = "macos"))]
        let seen = crate::face_model::faces(bgra, wide, high)?;
        let faces = seen
            .into_iter()
            .filter(|[_, y0, _, y1, sure]| *sure >= SURE && y1 - y0 >= SMALLEST)
            .map(|[x0, y0, x1, y1, _]| {
                [x0, y0, x1, y1].map(|value| (value.clamp(0.0, 1.0) * 1000.0).round() / 1000.0)
            })
            .collect();
        Ok(Some(faces))
    })
}

/// Off macOS, a Mac's already available Vision results take precedence.
pub fn cached(source: &Path) -> Option<Faces> {
    let found = samples::cached(source, FILE);
    #[cfg(target_os = "macos")]
    return found;
    #[cfg(not(target_os = "macos"))]
    {
        let mut found: Faces = found.unwrap_or_default();
        if let Some(vision) = samples::cached::<[f32; 4]>(source, VISION_FILE) {
            found.extend(vision);
        }
        (!found.is_empty()).then_some(found)
    }
}
