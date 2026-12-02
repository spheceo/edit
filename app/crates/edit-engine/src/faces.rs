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

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

/// The faces found at each sample index ([x0, y0, x1, y1] shares of the frame).
pub type Faces = BTreeMap<i64, Vec<[f32; 4]>>;
/// One stretch's faces, index by index.
type Seen = Vec<(i64, Vec<[f32; 4]>)>;

/// Frames looked at per second of source.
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
/// Faces at each sample (index = source seconds × RATE): x0, y0, x1, y1 as
/// shares of the picture from its top left.
#[derive(Default, Deserialize, Serialize)]
struct Found {
    samples: BTreeMap<i64, Vec<[f32; 4]>>,
}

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
    let mut found: Found = file
        .as_ref()
        .and_then(|file| std::fs::read(file).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    #[cfg(not(target_os = "macos"))]
    found.samples.extend(vision(source));
    let missing: Vec<i64> = indexes
        .iter()
        .copied()
        .filter(|index| !found.samples.contains_key(index))
        .collect();
    if !missing.is_empty() {
        let fresh = look(source, size, &missing)?;
        let any = !fresh.is_empty();
        found.samples.extend(fresh);
        if let Some(file) = file.filter(|_| any) {
            if let Some(dir) = file.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let bytes = serde_json::to_vec(&found).map_err(|error| error.to_string())?;
            crate::util::write_atomic(&file, &bytes).map_err(|error| error.to_string())?;
        }
    }
    Ok(indexes
        .iter()
        .filter_map(|index| Some((*index, found.samples.get(index)?.clone())))
        .collect())
}

/// Finds the faces at `indexes` (sorted): the light preview decoded small
/// (by AVFoundation on a Mac, FFmpeg elsewhere), in up to three stretches
/// side by side, each frame given to Vision on a Mac, YuNet elsewhere.
fn look(
    source: &Path,
    (width, height): (u32, u32),
    indexes: &[i64],
) -> Result<BTreeMap<i64, Vec<[f32; 4]>>, String> {
    let wide = WIDE.min(width.max(2)) & !1;
    let decode = crate::track::decode_source(source, wide as usize);
    let high = ((f64::from(wide) * f64::from(height.max(1)) / f64::from(width.max(1))).round()
        as u32
        & !1)
        .max(2);
    #[cfg(target_os = "macos")]
    let parts = indexes.len().div_ceil(400).clamp(1, 3);
    #[cfg(not(target_os = "macos"))]
    let parts = indexes.len().div_ceil(12).clamp(1, 3);
    let chunk = indexes.len().div_ceil(parts);
    let read = |part: &[i64]| -> Result<Seen, String> {
        let mut reader = crate::render::VideoReader::analysis_at(&decode, wide, high, RATE);

        let mut out = Vec::with_capacity(part.len());
        for &index in part {
            let time = index as f64 / RATE;
            let bgra = reader.frame_at(time)?;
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
            out.push((index, faces));
        }
        Ok(out)
    };
    let results: Vec<Result<Seen, String>> = std::thread::scope(|scope| {
        let reads: Vec<_> = indexes
            .chunks(chunk.max(1))
            .map(|part| {
                scope.spawn(move || {
                    // Analysis, behind the player and the page (`util::background_thread`).
                    crate::util::background_thread();
                    read(part)
                })
            })
            .collect();
        reads
            .into_iter()
            .map(|read| {
                read.join()
                    .unwrap_or_else(|_| Err("face finder crashed".into()))
            })
            .collect()
    });
    let mut out = BTreeMap::new();
    for result in results {
        out.extend(result?);
    }
    Ok(out)
}

/// A Mac's Vision faces for `source` where the cloud brought its file (off macOS).
#[cfg(not(target_os = "macos"))]
fn vision(source: &Path) -> BTreeMap<i64, Vec<[f32; 4]>> {
    crate::util::media_cache(source)
        .and_then(|dir| std::fs::read(dir.join(VISION_FILE)).ok())
        .and_then(|bytes| serde_json::from_slice::<Found>(&bytes).ok())
        .map(|found| found.samples)
        .unwrap_or_default()
}

/// The faces found in `source` so far, without looking at anything new (the audit).
pub fn cached(source: &Path) -> Option<BTreeMap<i64, Vec<[f32; 4]>>> {
    let file = crate::util::media_cache(source)?.join(FILE);
    #[cfg(target_os = "macos")]
    let found: Found = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    #[cfg(not(target_os = "macos"))]
    let found = {
        let mut found: Found = std::fs::read(file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        found.samples.extend(vision(source));
        if found.samples.is_empty() {
            return None;
        }
        found
    };
    Some(found.samples)
}
