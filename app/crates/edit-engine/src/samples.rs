//! Face and text scans share the per-file cache format and decode only
//! missing frames. An empty sample is conclusive. A refused frame must
//! stay absent so the next scan can try again.
use crate::{render::VideoReader, util};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
pub type Frames<T> = BTreeMap<i64, Vec<T>>;

#[derive(Deserialize, Serialize)]
struct Cache<T> {
    samples: Frames<T>,
}

pub fn cached<T: DeserializeOwned>(source: &Path, name: &str) -> Option<Frames<T>> {
    let path = util::media_cache(source)?.join(name);
    let read: Cache<T> = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    Some(read.samples)
}

/// The caller holds the file lock from the initial read until we return.
pub fn fill<T: Serialize>(
    path: Option<PathBuf>,
    indexes: &BTreeSet<i64>,
    mut found: Frames<T>,
    read: impl FnOnce(&[i64]) -> Result<Frames<T>, String>,
) -> Result<Frames<T>, String> {
    let missing: Vec<_> = indexes
        .iter()
        .filter(|i| !found.contains_key(*i))
        .copied()
        .collect();
    if !missing.is_empty() {
        let fresh = read(&missing)?;
        let any = !fresh.is_empty();
        found.extend(fresh);
        if let Some(path) = path.filter(|_| any) {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let cache = Cache { samples: found };
            let bytes = serde_json::to_vec(&cache).map_err(|e| e.to_string())?;
            util::write_atomic(&path, &bytes).map_err(|e| e.to_string())?;
            found = cache.samples;
        }
    }
    Ok(indexes
        .iter()
        .filter_map(|i| Some((*i, found.remove(i)?)))
        .collect())
}

pub struct Scan {
    pub width: u32,
    pub rate: f64,
    pub reader_fps: f64,
    pub batch: usize,
    pub name: &'static str,
}

impl Scan {
    /// Up to three independent decoders, each reading in source order.
    pub fn run<T: Send>(
        &self,
        source: &Path,
        (width, height): (u32, u32),
        indexes: &[i64],
        inspect: impl Fn(&[u8], u32, u32) -> Result<Option<Vec<T>>, String> + Sync,
    ) -> Result<Frames<T>, String> {
        let wide = self.width.min(width.max(2)) & !1;
        let high = ((f64::from(wide) * f64::from(height.max(1)) / f64::from(width.max(1))).round()
            as u32
            & !1)
            .max(2);
        let decode = crate::track::decode_source(source, wide as usize);
        let parts = indexes.len().div_ceil(self.batch).clamp(1, 3);
        let read = |part: &[i64]| -> Result<Frames<T>, String> {
            util::background_thread();
            let mut reader =
                VideoReader::analysis_sampled(&decode, wide, high, self.reader_fps, self.rate);
            let mut out = Frames::new();
            for &i in part {
                let bgra = reader.frame_at(i as f64 / self.rate)?;
                if let Some(seen) = inspect(bgra, wide, high)? {
                    out.insert(i, seen);
                }
            }
            Ok(out)
        };
        let results: Vec<_> = std::thread::scope(|scope| {
            let threads: Vec<_> = indexes
                .chunks(indexes.len().div_ceil(parts).max(1))
                .map(|part| scope.spawn(move || read(part)))
                .collect();
            threads
                .into_iter()
                .map(|thread| {
                    thread
                        .join()
                        .unwrap_or_else(|_| Err(format!("{} finder crashed", self.name)))
                })
                .collect()
        });
        let mut out = Frames::new();
        for result in results {
            out.extend(result?)
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_frames_are_retried_empty_samples_are_final() -> Result<(), String> {
        let wanted = BTreeSet::from([3, 7, 8]);
        let prior = BTreeMap::from([(2, vec![0u8]), (3, vec![])]);
        let first = fill(None, &wanted, prior, |missing| {
            assert_eq!(missing, &[7, 8]);
            Ok(BTreeMap::from([(8, vec![1])]))
        })?;
        assert_eq!(first, BTreeMap::from([(3, vec![]), (8, vec![1])]));
        let last = fill(None, &wanted, first, |missing| {
            assert_eq!(missing, &[7]);
            Ok(BTreeMap::from([(7, vec![])]))
        })?;
        assert_eq!(last.len(), 3);
        assert_eq!(
            fill(
                None,
                &wanted,
                last.clone(),
                |_| Err("already cached".into())
            )?,
            last
        );
        Ok(())
    }

    #[test]
    fn sampled_analysis_reader_matches_full_reader_byte_for_byte() {
        let dir = std::env::temp_dir().join(format!(
            "edit-sampled-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sample.mp4");
        let Ok(status) = util::ffmpeg_command()
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=160x90:r=30:d=3",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&path)
            .status()
        else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        if !status.success() {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        for (rate, indexes) in [(1.0, vec![0, 1, 2]), (2.0, vec![0, 1, 2, 3, 4, 5])] {
            let mut full = VideoReader::analysis_at(&path, 80, 44, 30.0);
            let mut sampled = VideoReader::analysis_sampled(&path, 80, 44, 30.0, rate);
            for i in indexes {
                let t = i as f64 / rate;
                let a = full.frame_at(t).unwrap().to_vec();
                let b = sampled.frame_at(t).unwrap().to_vec();
                assert_eq!(a, b, "mismatch at rate={rate} t={t}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
