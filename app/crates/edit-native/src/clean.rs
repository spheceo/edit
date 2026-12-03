//! Overlay, subtitle, and watermark detection & chunked removal (`edit_engine::clean`)
//! exposed to the TypeScript server, CLI, and in-app agent via napi-rs.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use edit_engine::clean::{
    clean_video as engine_clean_video, detect_video as engine_detect_video, CleanRequest,
};
use napi_derive::napi;
use parking_lot::Mutex;

fn cancels() -> &'static Mutex<HashMap<String, Vec<Arc<AtomicBool>>>> {
    static CANCELS: OnceLock<Mutex<HashMap<String, Vec<Arc<AtomicBool>>>>> = OnceLock::new();
    CANCELS.get_or_init(Default::default)
}

struct CancelGuard {
    key: Option<String>,
    flag: Arc<AtomicBool>,
}

impl CancelGuard {
    fn register(key: Option<String>) -> Self {
        let flag = Arc::new(AtomicBool::new(false));
        if let Some(k) = &key {
            cancels()
                .lock()
                .entry(k.clone())
                .or_default()
                .push(Arc::clone(&flag));
        }
        Self { key, flag }
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if let Some(k) = &self.key {
            let mut map = cancels().lock();
            if let Some(list) = map.get_mut(k) {
                list.retain(|entry| !Arc::ptr_eq(entry, &self.flag));
                if list.is_empty() {
                    map.remove(k);
                }
            }
        }
    }
}

/// Detect static logos/watermarks and timed subtitles/on-screen text in `path`.
#[napi(
    ts_args_type = "path: string, jobKey?: string | null, onProgress?: ((progress: number) => void) | null"
)]
pub async fn clean_detect(
    path: String,
    job_key: Option<String>,
    on_progress: Option<crate::Progress>,
) -> napi::Result<serde_json::Value> {
    crate::blocking("detecting overlays", move || {
        let guard = CancelGuard::register(job_key);
        let out = engine_detect_video(&PathBuf::from(path), Some(&guard.flag), |p| {
            if let Some(cb) = &on_progress {
                crate::report(cb, p);
            }
        })?;
        serde_json::to_value(&out).map_err(|e| e.to_string())
    })
    .await
}

/// `[fraction 0–1, chunks cleaned, chunks to clean]` as a clean goes (`CleanProgress`).
type ChunkProgress = napi::threadsafe_function::ThreadsafeFunction<
    Vec<f64>,
    (),
    Vec<f64>,
    napi::Status,
    false,
    true,
>;

/// Clean overlays/subtitles from a video file using cached per-chunk processing.
#[napi(
    ts_args_type = "request: unknown, jobKey?: string | null, onProgress?: ((progress: [number, number, number]) => void) | null"
)]
pub async fn clean_video(
    request: serde_json::Value,
    job_key: Option<String>,
    on_progress: Option<ChunkProgress>,
) -> napi::Result<serde_json::Value> {
    crate::blocking("cleaning video", move || {
        let req: CleanRequest =
            serde_json::from_value(request).map_err(|e| format!("clean request: {e}"))?;
        let guard = CancelGuard::register(job_key);
        let out = engine_clean_video(&req, Some(&guard.flag), |p| {
            if let Some(cb) = &on_progress {
                cb.call(
                    vec![p.fraction, p.chunks_done as f64, p.chunks_total as f64],
                    napi::threadsafe_function::ThreadsafeFunctionCallMode::NonBlocking,
                );
            }
        })?;
        serde_json::to_value(&out).map_err(|e| e.to_string())
    })
    .await
}

/// Cancel an in-flight `cleanDetect` or `cleanVideo` job registered under `job_key`.
#[napi]
pub fn clean_cancel(job_key: String) -> bool {
    if let Some(flags) = cancels().lock().get(&job_key) {
        for flag in flags {
            flag.store(true, Ordering::Release);
        }
        return !flags.is_empty();
    }
    false
}
