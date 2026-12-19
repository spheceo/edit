//! Video overlay, subtitle, and watermark detection and chunked removal driven
//! by `edit-clean` and Edit's bundled FFmpeg, Vision/PaddleOCR, `wgpu` compute,
//! and hardware decoders/encoders.
//!
//! Works identically for standalone CLI files (`edit clean detect|remove`) and
//! Edit project footage (server + in-app agent MCP tools):
//! - Detection streams sampled frames with O(1) RAM (2 fps up to 10 min, 1 fps on
//!   long 1–4 hour episodes so short 1–3 s subtitles are never missed), running
//!   Apple Vision (macOS) or bundled PaddleOCR (Linux) in parallel alongside decode.
//!   On macOS, refused OCR reads are empty and summarized once per job. Only
//!   a majority of refused sample frames makes text detection fail the clean.
//! - Removal splits the video into short cached chunks (default 15 s), hashing
//!   each chunk by ONLY the detections and plan overrides overlapping that chunk.
//!   By default locally, `a1-lumen` neural inpainting runs batched on the GPU via
//!   `wgpu` compute shaders (sharing Edit's `render::gpu()` device on Linux NVIDIA
//!   and Metal on macOS) alongside hardware decode/encode (`NVDEC`/`NVENC`,
//!   `VideoToolbox`). Opting into `--device cpu` (or running on a headless CPU farm
//!   node without a hardware GPU) uses pure-Rust CPU (`gemm`) + `sw-x265` chunks.
//! - A project's footage is cleaned only where its timeline plays it (#61:
//!   `CleanRequest::used`, the source seconds its clips play, in the order they
//!   play). A sparse copy writes black filler outside chunks that play or were
//!   already cleaned for this plan. Filler uses the same encoder and clock, with
//!   one encoded chunk per length, while the project reads the original there. A clip later trimmed out into footage not yet cleaned is
//!   cleaned by the next run, every chunk already made reused.
//! - A chunk is named by what it was made from and how (#72): the source (`CleanRequest::source_id`,
//!   what it is rather than which copy, so a cloud original fetched again keeps its chunks), its
//!   frames, size and encoder, the fingerprint of what's removed in it (`CHUNK_VERSION` included)
//!   and the model; its name starts `chunk-v<CHUNK_VERSION>-`, and chunks of another version go as
//!   a run starts. A run cut off keeps every chunk it finished (each written beside and renamed
//!   into place), and the next run with the same request reuses them. Pruning chunks no longer
//!   asked for waits for a run's end.
//! - Both cleaned and untouched chunks are encoded straight to HEVC. Supply the source's
//!   colour tags even when the cleaner pipes raw frames so the final hvc1 MP4 can use the
//!   same decoder configuration across chunk joins. Copy the original audio.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::{Duration, Instant};

use edit_clean::{
    detect_text_with_options, detect_with_ignored_color, drop_changing_statics, is_camera_stamp,
    is_corner_hud_candidate, load_model_for_plan, ComputeDevice, Detection, Frame, FramePipeline,
    GpuInpainter, Inpainter, Kind, PipelineStats, RemoveOptions, RemovePlan, Remover, TextBox,
    Time,
};
use serde::{Deserialize, Serialize};

use crate::{export::EncoderProfile, master_encode::MasterEncoder as ChunkEncoder};

/// Default chunk length in seconds for cached incremental cleaning on long videos.
pub const DEFAULT_CHUNK_SECONDS: f64 = 15.0;
/// Maximum width used while sampling frames for static overlay detection & OCR.
const DETECT_MAX_WIDTH: u32 = 960;
/// Maximum width used for fast per-frame timed subtitle box detection (`text_model::boxes`).
const SCAN_BOX_MAX_WIDTH: usize = 768;
/// Slightly tighter scan width on long (> 15 min) videos (~30% faster box scans, subtitles stay crisp).
const SCAN_BOX_LONG_WIDTH: usize = 640;
/// Target sample frames for static watermark/logo detection.
const STATIC_SAMPLES: usize = 48;
/// Target scan rate (fps) for short/medium clips (<= 10 min): catches 0.5–1 s subtitles cleanly.
const TEXT_SCAN_FPS_SHORT: f64 = 2.0;
/// Target scan rate (fps) for long episodes (> 10 min, e.g. 2-hour bodycam): catches 1–3 s subtitles.
const TEXT_SCAN_FPS_LONG: f64 = 1.0;
/// Duration threshold (seconds) where scan cadence switches from 2 fps to 1 fps.
const LONG_VIDEO_SECONDS: f64 = 600.0;
/// Soft cap on total scanned frames (~4 hours at 1 fps) to guard against malformed headers.
const MAX_TEXT_SCANS: usize = 14_400;
/// Mean strided luma difference below which a consecutive scanned frame is treated as still.
const STILL_FRAME_MAD: f32 = 1.2;
/// Temporal pre-roll / post-roll frames decoded around each chunk so 7-frame inpainting and
/// 5-frame temporal smooth fills are seamless across chunk joins.
const CHUNK_PAD_FRAMES: usize = 6;
/// The most video decoded before a chunk to see the scene behind a subtitle on at its start.
const MAX_HISTORY_SECONDS: f64 = 3.0;
/// Seconds either side of a played range still cleaned (`CleanRequest::used`): a small trim
/// outward never shows footage that wasn't cleaned.
const USED_MARGIN_SECONDS: f64 = 2.0;
/// A chunk copied as it is (re-encoded, nothing removed) costs about this much of one cleaned,
/// for progress and time left.
const COPY_WEIGHT: f64 = 0.05;

/// Result of running overlay/subtitle detection on a video file.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DetectOutput {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration: f64,
    pub detections: Vec<Detection>,
}

/// Request parameters for chunked video cleaning.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CleanRequest {
    pub input: PathBuf,
    pub output: PathBuf,
    /// Directory where per-chunk cleaned MP4s are cached between tweaks.
    pub work_dir: PathBuf,
    /// Pre-computed detections (if `None`, [`detect_video`] runs automatically).
    pub detections: Option<Vec<Detection>>,
    /// Removal options (`method`, `only`, `keep`, `overrides`, `range_overrides`, `custom_regions`, `smooth`, `model`, `threads`, `device`).
    pub options: RemoveOptions,
    /// Optional chunk length in seconds (defaults to [`DEFAULT_CHUNK_SECONDS`]).
    pub chunk_seconds: Option<f64>,
    /// Optional chunk encoder profile override. The `sw-x264` profile selects software HEVC here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoder: Option<EncoderProfile>,
    /// Source seconds `[from, to]` the output is played at, in the order they play. Only the
    /// chunks overlapping one (with `USED_MARGIN_SECONDS`) are cleaned, the first played first;
    /// the rest are copied as they are. `None` cleans every chunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used: Option<Vec<[f64; 2]>>,
    /// Use black filler for unplayed chunks. Only project cleans can adopt this output.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sparse: bool,
    /// What the source is, whichever copy of it is read (a cloud original's registry key,
    /// `sha256:<hex>` or `drive:<id>`): its chunks are named by it, so a copy fetched again
    /// (another modification time) reuses them. `None` names them by the file's
    /// [`media_key`](crate::media::media_key) (its path, size and modification time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
}

/// How far a [`clean_video`] run is: `fraction` 0–1 weighted by work, and of the chunks that
/// need cleaning (not cached, overlapping what's played), how many are done.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct CleanProgress {
    pub fraction: f64,
    pub chunks_done: usize,
    pub chunks_total: usize,
}

/// Continuous pictures in a file that also has filler. A missing boundary
/// means this stretch meets the edge of the file, with no filler at that end.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
pub struct PicturedStretch {
    pub after_filler: Option<f64>,
    pub before_filler: Option<f64>,
}

/// Summary returned after cleaning a video file.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CleanOutput {
    pub output: PathBuf,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration: f64,
    pub detections: Vec<Detection>,
    pub stats: PipelineStats,
    pub chunks_total: usize,
    pub chunks_reused: usize,
    pub chunks_cleaned: usize,
    pub chunks_copied: usize,
    /// Chunks with something to remove left as they are because nothing plays them (`CleanRequest::used`).
    #[serde(default)]
    pub chunks_unused: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pictured: Option<Vec<PicturedStretch>>,
    /// Active compute backend used for neural inpainting (`"gpu (<adapter>)"` or `"cpu"`).
    #[serde(default)]
    pub backend: String,
    /// Chunk encoder used (`"hw-nvenc"`, `"hw-videotoolbox"`, or `"sw-x265"`).
    #[serde(default)]
    pub encoder: String,
}

/// Choose the timed subtitle scan rate and expected frame count for `duration` seconds.
fn scan_cadence(duration: f64, fps: f64) -> (f64, usize) {
    let base_fps = if duration > LONG_VIDEO_SECONDS {
        TEXT_SCAN_FPS_LONG
    } else {
        TEXT_SCAN_FPS_SHORT
    };
    let target = ((duration * base_fps).ceil() as usize).clamp(8, MAX_TEXT_SCANS);
    let scan_fps = (target as f64 / duration).min(fps).max(0.05);
    let expected = ((duration * scan_fps).ceil() as usize).clamp(1, MAX_TEXT_SCANS);
    (scan_fps, expected)
}

/// Detect static logos/watermarks and timed subtitles/text in `path`.
///
/// Streams sampled NV12 frames through a bounded channel so RAM stays O(1) (~50 MB)
/// even on 2–4 hour episodes while overlapping decode and parallel text-box scans.
/// Serializes concurrent in-process clean runs targeting the same chunk cache directory so two
/// runs never race on chunk files or pruning (#58).
fn work_dir_lock(work_dir: &Path) -> Arc<parking_lot::Mutex<()>> {
    static LOCKS: OnceLock<parking_lot::Mutex<HashMap<PathBuf, Arc<parking_lot::Mutex<()>>>>> =
        OnceLock::new();
    let key = std::fs::canonicalize(work_dir).unwrap_or_else(|_| work_dir.to_path_buf());
    let mut map = LOCKS.get_or_init(Default::default).lock();
    Arc::clone(
        map.entry(key)
            .or_insert_with(|| Arc::new(parking_lot::Mutex::new(()))),
    )
}

/// Process-unique temp path beside `target` so two runs never collide on a shared `.tmp` name.
fn unique_tmp_path(target: &Path, ext: &str) -> PathBuf {
    static NONCE: AtomicU64 = AtomicU64::new(1);
    let id = NONCE.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let stem = target
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("clean");
    target.with_file_name(format!("{stem}.p{pid}-{id}.{ext}"))
}

/// Removes a temporary file on drop unless `disarm()` is called after a successful rename.
struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn path(&self) -> &Path {
        self.path.as_deref().unwrap_or_else(|| Path::new(""))
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(p) = self.path.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Runs `work` under `util::killed_on_cancel` when a cancellation flag is provided so every
/// `Watched` FFmpeg child is terminated immediately upon cancellation (#58).
fn run_with_cancel<T>(cancel: Option<&AtomicBool>, work: impl FnOnce() -> T) -> T {
    match cancel {
        Some(flag) => crate::util::killed_on_cancel(flag, work),
        None => work(),
    }
}

pub fn detect_video(
    path: &Path,
    cancel: Option<&AtomicBool>,
    progress: impl Fn(f64) + Sync,
) -> Result<DetectOutput, String> {
    run_with_cancel(cancel, || {
        detect_video_inner(path, cancel, progress, ocr_nv12_boxes, None)
    })
}

/// Accumulates OCR refusals for a job that detects more than one file.
#[derive(Default)]
pub struct VisionRefusals {
    #[cfg(target_os = "macos")]
    report: crate::mac_media::TextReadReport,
}

impl VisionRefusals {
    pub fn warn(&self, _job: &str) {
        #[cfg(target_os = "macos")]
        self.report.warn("clean", _job);
    }
}

pub fn detect_video_counting_refusals(
    path: &Path,
    cancel: Option<&AtomicBool>,
    progress: impl Fn(f64) + Sync,
    refusals: &mut VisionRefusals,
) -> Result<DetectOutput, String> {
    run_with_cancel(cancel, || {
        detect_video_inner(path, cancel, progress, ocr_nv12_boxes, Some(refusals))
    })
}

fn detect_video_inner(
    path: &Path,
    cancel: Option<&AtomicBool>,
    progress: impl Fn(f64) + Sync,
    scan_frame: impl Fn(&Frame, usize, usize) -> Result<Vec<TextBox>, String> + Sync,
    _job_refusals: Option<&mut VisionRefusals>,
) -> Result<DetectOutput, String> {
    let info = crate::media::probe(path)?;
    let (src_w, src_h) = (info.width.max(2), info.height.max(2));
    let fps = if info.fps > 0.1 { info.fps } else { 30.0 };
    let duration = info.duration.max(0.0);
    if duration <= 0.0 {
        return Err(format!("{} has zero duration", path.display()));
    }

    let det_w = (DETECT_MAX_WIDTH.min(src_w) & !1).max(2);
    let det_h =
        ((f64::from(det_w) * f64::from(src_h) / f64::from(src_w)).round() as u32 & !1).max(2);

    let (scan_fps, expected_scans) = scan_cadence(duration, fps);
    let max_scan_w = if duration > 900.0 {
        SCAN_BOX_LONG_WIDTH
    } else {
        SCAN_BOX_MAX_WIDTH
    };
    let (scan_w, scan_h) = scan_box_dims(det_w as usize, det_h as usize, max_scan_w);
    progress(0.05);

    #[cfg(not(target_os = "macos"))]
    crate::text_model::warm_finder(scan_w as u32, scan_h as u32)?;

    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    let scan_workers = (cores * 3 / 4).clamp(2, 12).min(expected_scans.max(1));
    let static_stride = (expected_scans / STATIC_SAMPLES).max(1);

    let (tx, rx) = mpsc::sync_channel::<(usize, Frame)>(scan_workers * 2);
    let rx = parking_lot::Mutex::new(rx);
    let done_scan = AtomicUsize::new(0);
    let decoded_count = AtomicUsize::new(0);
    type ScanItem = (usize, f64, Option<Vec<TextBox>>);
    let scan_results: parking_lot::Mutex<Vec<ScanItem>> =
        parking_lot::Mutex::new(Vec::with_capacity(expected_scans));
    let static_frames: parking_lot::Mutex<Vec<Frame>> =
        parking_lot::Mutex::new(Vec::with_capacity(STATIC_SAMPLES));
    let scan_err: parking_lot::Mutex<Option<String>> = parking_lot::Mutex::new(None);
    let corner_reads = CornerReads::default();
    let ocr = DetectionOcr::default();

    let active_decoders = crate::util::decoders();
    // Stream sampled NV12 frames from FFmpeg while worker threads scan text boxes in parallel.
    std::thread::scope(|scope| {
        for _ in 0..scan_workers {
            let rx = &rx;
            let done_scan = &done_scan;
            let scan_results = &scan_results;
            let scan_err = &scan_err;
            let progress = &progress;
            let corner_reads = &corner_reads;
            let ocr = &ocr;
            let scan_frame = &scan_frame;
            let active_decoders = active_decoders.clone();
            scope.spawn(move || {
                crate::util::with_decoders(active_decoders, || {
                    if let Err(err) = crate::util::catch("clean detect worker", || loop {
                        if is_cancelled(cancel) || scan_err.lock().is_some() {
                            break;
                        }
                        let item = rx.lock().recv();
                        let Ok((i, frame)) = item else {
                            break;
                        };
                        match ocr.read(scan_frame(&frame, scan_w, scan_h), true) {
                            Ok(mut boxes) => {
                                corner_reads.name(
                                    &frame,
                                    &mut boxes,
                                    det_w as usize,
                                    det_h as usize,
                                );
                                scan_results
                                    .lock()
                                    .push((i, frame.pts.seconds(), Some(boxes)));
                                let d = done_scan.fetch_add(1, Ordering::Relaxed) + 1;
                                progress(0.05 + 0.75 * (d as f64 / expected_scans as f64).min(1.0));
                            }
                            Err(err) => {
                                let mut guard = scan_err.lock();
                                if guard.is_none() {
                                    *guard = Some(err);
                                }
                                break;
                            }
                        }
                    }) {
                        let mut guard = scan_err.lock();
                        if guard.is_none() {
                            *guard = Some(err);
                        }
                    }
                });
            });
        }

        // Producer: decode sampled frames on this thread so peak RAM stays O(scan_workers).
        let stream_res = stream_nv12_sampled(
            path,
            det_w as usize,
            det_h as usize,
            scan_fps,
            cancel,
            |idx, frame, prev_probe| {
                if scan_err.lock().is_some() {
                    return false;
                }
                decoded_count.fetch_add(1, Ordering::Relaxed);
                // Keep evenly spaced frames for static watermark analysis.
                if idx.is_multiple_of(static_stride) {
                    let mut sf = static_frames.lock();
                    if sf.len() < STATIC_SAMPLES {
                        sf.push(frame.clone());
                    }
                }
                // On near-frozen consecutive frames, skip duplicate OCR and inherit prior boxes.
                let probe = luma_probe(&frame);
                let is_still = prev_probe
                    .as_ref()
                    .is_some_and(|p| probe_mad(p, &probe) < STILL_FRAME_MAD);
                *prev_probe = Some(probe);
                if is_still && idx > 0 {
                    scan_results.lock().push((idx, frame.pts.seconds(), None));
                    let d = done_scan.fetch_add(1, Ordering::Relaxed) + 1;
                    progress(0.05 + 0.75 * (d as f64 / expected_scans as f64).min(1.0));
                    return true;
                }
                tx.send((idx, frame)).is_ok()
            },
        );
        drop(tx);
        if let Err(err) = stream_res {
            let mut guard = scan_err.lock();
            if guard.is_none() {
                *guard = Some(err);
            }
        }
    });

    if let Some(err) = scan_err.into_inner() {
        return Err(err);
    }
    if is_cancelled(cancel) {
        return Err("cancelled".into());
    }

    let static_frames = static_frames.into_inner();
    if static_frames.is_empty() || decoded_count.load(Ordering::Relaxed) == 0 {
        return Err(format!(
            "could not decode any frames from {}",
            path.display()
        ));
    }

    let (mut found, ignored) = detect_with_ignored_color(&static_frames, |median| {
        ocr.read(ocr_nv12_color(median), false)
            .map_err(|e| -> edit_clean::Error { e.into() })
    })
    .map_err(|e| e.to_string())?;
    progress(0.92);

    let mut ordered_scans = scan_results.into_inner();
    ordered_scans.sort_by_key(|(i, _, _)| *i);
    let mut scans: Vec<(f64, Vec<TextBox>)> = Vec::with_capacity(ordered_scans.len());
    let mut last_boxes: Vec<TextBox> = Vec::new();
    for (_, t, maybe_boxes) in ordered_scans {
        let boxes = match maybe_boxes {
            Some(b) => {
                last_boxes = b.clone();
                b
            }
            None => last_boxes.clone(),
        };
        scans.push((t, boxes));
    }

    let step = 1.0 / scan_fps;
    let det_frame = (det_w as usize, det_h as usize);
    let dropped = drop_changing_statics(&mut found, &scans, det_frame);
    if !dropped.is_empty() {
        crate::log::info(
            "clean",
            format!(
                "{} came and went: subtitles, not a logo",
                dropped.join(", ")
            ),
        );
        let mut n = 0;
        for d in found.iter_mut().filter(|d| d.kind == Kind::Logo) {
            n += 1;
            d.id = format!("logo{n}");
        }
    }
    let mut timed = detect_text_with_options(&scans, step, duration, det_frame, &found, &ignored);
    // Ticking camera timestamps (e.g. a bottom-left interrogation clock) blur in the median frame
    // and have empty text during fast box scans on Linux. Verify any corner-anchored persistent
    // subtitle candidate against a sharp sampled frame and drop authentic camera timestamps.
    if let Some(sharp) = static_frames.get(static_frames.len() / 2) {
        let before_len = timed.len();
        timed.retain(|d| !is_corner_camera_timestamp(d, sharp, duration, det_frame, &ocr));
        if timed.len() != before_len {
            let mut subs_n = 0usize;
            let mut text_n = 0usize;
            for d in &mut timed {
                match d.kind {
                    Kind::Subs => {
                        subs_n += 1;
                        d.id = format!("subs{subs_n}");
                    }
                    Kind::Text => {
                        text_n += 1;
                        d.id = format!("text{text_n}");
                    }
                    Kind::Logo | Kind::MovingLogo => {}
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(job) = _job_refusals {
        let report = ocr.refusals.report();
        let checked = report.check(path);
        job.report.add(report);
        checked?;
    } else {
        ocr.refusals.finish("clean", path)?;
    }
    found.extend(timed);
    progress(1.0);

    Ok(DetectOutput {
        width: src_w,
        height: src_h,
        fps,
        duration,
        detections: found,
    })
}

/// Initialize the GPU neural inpainter according to `device_pref`:
/// - `Cpu`: never touches `wgpu`, returns `Ok((None, "cpu"))`.
/// - `Auto`: uses Edit's shared hardware GPU (`render::gpu()`), falling back to CPU when only a
///   software adapter (`DeviceType::Cpu`, e.g. headless farm VMs) or no GPU is available.
/// - `Gpu`: requires a hardware GPU and fails clearly if none is present.
fn init_gpu_inpainter(
    inpainter: Option<&Inpainter>,
    device_pref: ComputeDevice,
) -> Result<(Option<Arc<GpuInpainter>>, String), String> {
    if device_pref == ComputeDevice::Cpu {
        return Ok((None, "cpu".into()));
    }
    let Some(model) = inpainter else {
        return Ok((None, "cpu".into()));
    };
    match crate::render::gpu() {
        Ok((device, queue)) => {
            let info = device.adapter_info();
            if info.device_type == edit_render::wgpu::DeviceType::Cpu {
                if device_pref == ComputeDevice::Gpu {
                    return Err(format!(
                        "GPU requested (--device gpu), but only software adapter '{}' is available",
                        info.name
                    ));
                }
                crate::log::info(
                    "clean",
                    format!(
                        "software GPU adapter '{}' detected; running a1-lumen on CPU",
                        info.name
                    ),
                );
                return Ok((None, "cpu".into()));
            }
            match GpuInpainter::new(model, device, queue) {
                Ok(gpu) => {
                    let label = format!("gpu ({})", gpu.adapter_name());
                    crate::log::info("clean", format!("a1-lumen running on {label}"));
                    Ok((Some(Arc::new(gpu)), label))
                }
                Err(err) => {
                    if device_pref == ComputeDevice::Gpu {
                        Err(format!("failed to initialize GPU inpainter: {err}"))
                    } else {
                        crate::log::warn(
                            "clean",
                            format!("GPU inpainter init failed ({err}); falling back to CPU"),
                        );
                        Ok((None, "cpu".into()))
                    }
                }
            }
        }
        Err(err) => {
            if device_pref == ComputeDevice::Gpu {
                Err(format!("GPU requested (--device gpu): {err}"))
            } else {
                crate::log::info(
                    "clean",
                    format!("no hardware GPU ({err}); running a1-lumen on CPU"),
                );
                Ok((None, "cpu".into()))
            }
        }
    }
}

/// Evenly spread `target` sample times over the active spans, as if the spans were one continuous
/// piece of tape. A 5 s moving-mark track in a two-hour video then gets as many learning frames
/// as a whole-video track instead of one or two of the 48 whole-video samples (#80).
fn active_span_sample_times(spans: &[edit_clean::Span], target: usize) -> Vec<f64> {
    let total: f64 = spans.iter().map(|s| s.end - s.start).sum();
    if total <= 0.0 || target == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(target);
    for k in 0..target {
        let mut at = (k as f64 + 0.5) * total / target as f64;
        for span in spans {
            let len = span.end - span.start;
            if at < len {
                out.push((span.start + at).min(span.end - 0.001).max(span.start));
                break;
            }
            at -= len;
        }
    }
    out
}

/// A hand box's `[x0, y0, x1, y1]` in source pixels, whether it was given normalized or in pixels.
fn custom_region_source_bbox(r: &edit_clean::CustomRegion, size: (u32, u32)) -> [f64; 4] {
    let normalized = r.bbox.iter().all(|&v| (0.0..=1.0).contains(&v));
    let (sx, sy) = if normalized {
        (f64::from(size.0), f64::from(size.1))
    } else {
        (1.0, 1.0)
    };
    [
        (r.bbox[0] * sx).clamp(0.0, f64::from(size.0)),
        (r.bbox[1] * sy).clamp(0.0, f64::from(size.1)),
        (r.bbox[2] * sx).clamp(0.0, f64::from(size.0)),
        (r.bbox[3] * sy).clamp(0.0, f64::from(size.1)),
    ]
}

/// Expand `=track` seed boxes into timed hand boxes with the engine's region tracker. One seed at
/// one moment follows the mark backwards and forwards through fades, edges and bounces; long
/// videos are chained in tracker's own 180 s passes, the last box of one pass seeding the next.
/// The output is ordinary timed boxes, so removal, caching and the tracked translucent-mark
/// learner all see exactly what a hand-drawn box list would have given them (#65).
fn expand_track_seed_regions(
    input: &Path,
    options: &mut edit_clean::RemoveOptions,
    size: (u32, u32),
    fps: f64,
    duration: f64,
) -> Result<(), String> {
    if !options.custom_regions.iter().any(|r| r.track) {
        return Ok(());
    }
    const PASS: f64 = 179.0;
    let mut plain = Vec::new();
    let mut generated = Vec::new();
    for seed in options.custom_regions.drain(..) {
        if !seed.track {
            plain.push(seed);
            continue;
        }
        let seed_at = seed.start.unwrap_or(0.0).clamp(0.0, duration.max(0.0));
        // With an explicit end, the span is also the range to clean. With one time only, that
        // time is just where the box was drawn and the mark is followed through the whole video.
        let range_start = if seed.end.is_some() { seed_at } else { 0.0 };
        let range_end = seed.end.unwrap_or(duration).min(duration);
        if range_end <= range_start {
            return Err("track seed range ends before it starts".into());
        }
        if !(range_start..range_end).contains(&seed_at) {
            return Err("track seed time is outside its range".into());
        }
        let first_pass = (range_start / PASS).floor() as usize;
        let last_pass = ((range_end - 0.001).max(range_start) / PASS).floor() as usize;
        let seed_pass = (seed_at / PASS).floor() as usize;
        let region = custom_region_source_bbox(&seed, size);
        let mut samples: Vec<crate::track::Sample> = Vec::new();
        let mut anchors: HashMap<usize, crate::track::Anchor> = HashMap::new();
        anchors.insert(
            seed_pass,
            crate::track::Anchor {
                at: seed_at,
                region,
            },
        );
        let run_pass = |pass: usize,
                        anchor: crate::track::Anchor|
         -> Result<Vec<crate::track::Sample>, String> {
            let from = (pass as f64 * PASS).max(range_start);
            let to = ((pass + 1) as f64 * PASS).min(range_end);
            if to <= from {
                return Ok(Vec::new());
            }
            crate::track::track_anchors(input, size, fps, from, to, &[anchor])
                .map(|tracked| tracked.samples)
        };

        // Outwards from the seed pass. Each next pass is seeded from the box closest to its
        // boundary in the pass just tracked; backwards passes use the first box likewise.
        for pass in seed_pass..=last_pass {
            let Some(&anchor) = anchors.get(&pass) else {
                continue;
            };
            let got = run_pass(pass, anchor)?;
            if let Some(next) = got.last() {
                anchors.insert(
                    pass + 1,
                    crate::track::Anchor {
                        at: next.time,
                        region: [
                            next.x - next.width * 0.5,
                            next.y - next.height * 0.5,
                            next.x + next.width * 0.5,
                            next.y + next.height * 0.5,
                        ],
                    },
                );
            }
            if pass == seed_pass && pass > 0 {
                if let Some(previous) = got.first() {
                    anchors.insert(
                        pass - 1,
                        crate::track::Anchor {
                            at: previous.time,
                            region: [
                                previous.x - previous.width * 0.5,
                                previous.y - previous.height * 0.5,
                                previous.x + previous.width * 0.5,
                                previous.y + previous.height * 0.5,
                            ],
                        },
                    );
                }
            }
            samples.extend(got);
        }
        for pass in (first_pass..seed_pass).rev() {
            let Some(&anchor) = anchors.get(&pass) else {
                continue;
            };
            let got = run_pass(pass, anchor)?;
            if let Some(previous) = got.first() {
                if pass > 0 {
                    anchors.insert(
                        pass - 1,
                        crate::track::Anchor {
                            at: previous.time,
                            region: [
                                previous.x - previous.width * 0.5,
                                previous.y - previous.height * 0.5,
                                previous.x + previous.width * 0.5,
                                previous.y + previous.height * 0.5,
                            ],
                        },
                    );
                }
            }
            samples.extend(got);
        }
        samples.sort_by(|a, b| a.time.total_cmp(&b.time));
        samples.dedup_by(|a, b| (a.time - b.time).abs() < 0.001);
        if samples.is_empty() {
            return Err("track seed matched no frames".into());
        }

        // Timed boxes twice a second are close enough for a drifting logo without making
        // thousands of chunks' worth of tiny spans on long videos.
        let mut emitted: Vec<(f64, [f64; 4])> = Vec::new();
        let mut last_t = f64::NEG_INFINITY;
        for sample in samples {
            if sample.time < range_start || sample.time >= range_end {
                continue;
            }
            if sample.time - last_t < 0.45 && !emitted.is_empty() {
                continue;
            }
            last_t = sample.time;
            emitted.push((
                sample.time,
                [
                    (sample.x - sample.width * 0.5).clamp(0.0, f64::from(size.0)),
                    (sample.y - sample.height * 0.5).clamp(0.0, f64::from(size.1)),
                    (sample.x + sample.width * 0.5).clamp(0.0, f64::from(size.0)),
                    (sample.y + sample.height * 0.5).clamp(0.0, f64::from(size.1)),
                ],
            ));
        }
        for (k, (start, bbox)) in emitted.iter().enumerate() {
            let end = emitted
                .get(k + 1)
                .map_or((start + 0.55).min(range_end), |(next, _)| {
                    next.max(start + 0.05)
                });
            generated.push(edit_clean::CustomRegion {
                bbox: *bbox,
                start: Some(*start),
                end: Some(end.min(range_end)),
                method: seed.method,
                id: seed.id.clone(),
                subs: false,
                track: false,
            });
        }
    }
    plain.extend(generated);
    options.custom_regions = plain;
    Ok(())
}

/// Times inside the boxes of moving see-through marks learned by `edit-clean`: hand boxes, and
/// automatically split moving-logo detections. Only the spans whose method can use reverse-alpha
/// unblending count.
fn moving_mark_sample_times(selected: &[Detection], plan: &RemovePlan, duration: f64) -> Vec<f64> {
    let mut times = Vec::new();
    for (i, d) in selected.iter().enumerate() {
        if !(d.manual || d.kind == edit_clean::Kind::MovingLogo) {
            continue;
        }
        let spans: Vec<edit_clean::Span> = d
            .spans
            .iter()
            .filter(|s| {
                matches!(
                    plan.method_at(i, d, (s.start + s.end) * 0.5),
                    edit_clean::Method::Auto | edit_clean::Method::Math
                )
            })
            .cloned()
            .collect();
        if spans.is_empty() {
            continue;
        }
        times.extend(active_span_sample_times(&spans, STATIC_SAMPLES / 2));
    }
    times.retain(|t| *t >= 0.0 && *t < duration);
    times.sort_by(|a, b| a.total_cmp(b));
    times.dedup_by(|a, b| (*a - *b).abs() < 0.001);
    // Targeted accurate seeks cost more than the keyframe-only whole-video samples. Keep the
    // total bounded even when several separate moving marks were boxed; one mark still gets 24.
    times.truncate(STATIC_SAMPLES * 2);
    times
}

/// Clean overlays/subtitles from `req.input` into `req.output` using per-chunk caching.
pub fn clean_video(
    req: &CleanRequest,
    cancel: Option<&AtomicBool>,
    progress: impl Fn(CleanProgress) + Sync,
) -> Result<CleanOutput, String> {
    run_with_cancel(cancel, || {
        clean_video_inner(req, cancel, progress, ocr_nv12_boxes)
    })
}

fn clean_video_inner(
    req: &CleanRequest,
    cancel: Option<&AtomicBool>,
    progress: impl Fn(CleanProgress) + Sync,
    scan_frame: impl Fn(&Frame, usize, usize) -> Result<Vec<TextBox>, String> + Sync,
) -> Result<CleanOutput, String> {
    let encoder = pick_encoder(req.encoder, req.options.device)?;
    match clean_video_with_encoder(req, cancel, &progress, &scan_frame, encoder) {
        Err(error)
            if encoder != ChunkEncoder::Libx265
                && !is_cancelled(cancel)
                && (encoder_failed(&error)
                    || error == CLEAN_ENCODER_BUSY
                    || error.starts_with(CLEAN_NVENC_FALLBACK)) =>
        {
            // A concatenated hvc1 file has one decoder configuration. Restart with
            // software-only chunks if hardware fails so all chunks use the same encoder.
            crate::log::warn("clean", format!("{error}: retrying the clean with libx265"));
            clean_video_with_encoder(req, cancel, &progress, &scan_frame, ChunkEncoder::Libx265)
        }
        result => result,
    }
}

const CLEAN_ENCODER_BUSY: &str = "the machine's hardware-encoder budget is full";
const CLEAN_NVENC_FALLBACK: &str = "CUDA couldn't encode the clean";

fn clean_video_with_encoder(
    req: &CleanRequest,
    cancel: Option<&AtomicBool>,
    progress: impl Fn(CleanProgress) + Sync,
    scan_frame: impl Fn(&Frame, usize, usize) -> Result<Vec<TextBox>, String> + Sync,
    enc_profile: ChunkEncoder,
) -> Result<CleanOutput, String> {
    if is_cancelled(cancel) {
        return Err("cancelled".into());
    }
    let info = crate::media::probe(&req.input)?;
    let (src_w, src_h) = ((info.width & !1).max(2), (info.height & !1).max(2));
    let exact_src_size = src_w == info.width && src_h == info.height;
    let fps = if info.fps > 0.1 { info.fps } else { 30.0 };
    let picture = crate::probe::info(&req.input).ok().and_then(|info| {
        info.streams
            .into_iter()
            .find(|stream| stream.kind == crate::probe::Kind::Video && !stream.attached_pic)
    });
    let duration = picture
        .as_ref()
        .and_then(|video| video.duration)
        .filter(|duration| *duration > 0.)
        .unwrap_or(info.duration);
    let frame_tags = picture.as_ref().map_or_else(String::new, raw_frame_tags);
    if duration <= 0.0 {
        return Err(format!("{} has zero duration", req.input.display()));
    }

    let detections = match &req.detections {
        Some(d) => d.clone(),
        None => {
            detect_video_inner(
                &req.input,
                cancel,
                |p| {
                    progress(CleanProgress {
                        fraction: p * 0.25,
                        ..CleanProgress::default()
                    })
                },
                scan_frame,
                None,
            )?
            .detections
        }
    };
    let base_progress = if req.detections.is_some() { 0.0 } else { 0.25 };

    let mut options = req.options.clone();
    expand_track_seed_regions(&req.input, &mut options, (src_w, src_h), fps, duration)?;
    let (selected, plan) = options
        .resolve(&detections, (src_w as usize, src_h as usize))
        .map_err(|e| e.to_string())?;
    let loaded =
        load_model_for_plan(&plan, req.options.model.as_deref()).map_err(|e| e.to_string())?;
    let (model_key, inpainter): (String, Option<Arc<Inpainter>>) = match loaded {
        Some((p, m)) => (p.to_string_lossy().into_owned(), Some(m)),
        None => (String::new(), None),
    };

    std::fs::create_dir_all(&req.work_dir)
        .map_err(|e| format!("create work dir {}: {e}", req.work_dir.display()))?;
    // Never let two in-process runs share the same chunk cache directory concurrently (#58).
    let dir_mutex = work_dir_lock(&req.work_dir);
    let _dir_guard = dir_mutex.lock();
    if is_cancelled(cancel) {
        return Err("cancelled".into());
    }

    // Deterministic chunk length: shorter on short clips so workers stay busy,
    // longer on full episodes so chunk counts stay modest.
    let default_chunk = if duration <= 60.0 {
        5.0
    } else if duration <= 180.0 {
        10.0
    } else {
        DEFAULT_CHUNK_SECONDS
    };
    let chunk_len = req.chunk_seconds.unwrap_or(default_chunk).clamp(4.0, 120.0);

    // Partition by exact integer frame indices so chunk concatenation never drifts from audio.
    let total_frames = (duration * fps).round().max(1.0) as usize;
    let chunk_frames = (chunk_len * fps).round().max(1.0) as usize;
    let mut chunks: Vec<(usize, usize, usize)> = Vec::new();
    let mut f_cursor = 0usize;
    let mut idx = 0usize;
    while f_cursor < total_frames {
        let f_end = (f_cursor + chunk_frames).min(total_frames);
        chunks.push((idx, f_cursor, f_end));
        f_cursor = f_end;
        idx += 1;
    }
    if chunks.is_empty() {
        chunks.push((0, 0, total_frames));
    }
    let chunks_total = chunks.len();
    let source_key = req
        .source_id
        .clone()
        .unwrap_or_else(|| crate::media::media_key(&req.input));
    // Chunks older removal code made can never be reused: they go now, not at a run's end.
    prune_other_versions(&req.work_dir);
    let mut use_hw_decode = req.options.device != ComputeDevice::Cpu && hw_decodes(&req.input);
    // All chunks must use 8-bit HEVC. A direct CUDA path would keep a ten-bit input
    // in ten bits while the removal pipeline emits NV12, even with -profile:v main.
    let can_pass_cuda = use_hw_decode
        && exact_src_size
        && enc_profile == ChunkEncoder::Nvenc
        && picture.is_some_and(|video| video.pix_fmt.as_deref() == Some("yuv420p"));

    // Precompute cache paths up front so we skip GPU init and sample decoding whenever
    // all chunks are already cached (or when uncached tweaks don't use math/inpaint).
    struct PlannedChunk {
        ci: usize,
        f_start: usize,
        f_end: usize,
        has_work: bool,
        chunk_path: PathBuf,
        cached: bool,
        /// Where in `req.used` it's first played (`usize::MAX` when it isn't, or there's no `used`).
        first_played: usize,
        filler: bool,
    }
    let mut chunks_unused = 0usize;
    let mut planned_chunks: Vec<PlannedChunk> = chunks
        .into_iter()
        .map(|(ci, f_start, f_end)| {
            let c_start = f_start as f64 / fps;
            let c_end = f_end as f64 / fps;
            let chunk_fp = plan.chunk_fingerprint(&selected, req.options.smooth, c_start, c_end);
            let played = req.used.as_ref().map(|used| {
                used.iter().position(|&[from, to]| {
                    from - USED_MARGIN_SECONDS < c_end && to + USED_MARGIN_SECONDS > c_start
                })
            });
            let has_work = plan.chunk_has_work(&selected, c_start, c_end);
            let path_for = |work: bool| {
                let key = hash_hex(&(
                    "clean-v3",
                    &source_key,
                    ci,
                    f_start,
                    f_end,
                    src_w,
                    src_h,
                    enc_profile.profile_name(),
                    work,
                    if work { &chunk_fp } else { "" },
                    if work { &model_key } else { "" },
                ));
                req.work_dir
                    .join(format!("{}{ci:04}-{key}.mp4", chunk_prefix()))
            };
            let cleaned_path = path_for(has_work);
            // Not played, but cleaned before (a clip since trimmed in): kept, so trimming back out costs nothing.
            let unused = has_work && played == Some(None) && !cleaned_path.is_file();
            if unused {
                chunks_unused += 1;
            }
            let has_work = has_work && !unused;
            let filler =
                req.sparse && played == Some(None) && !(has_work && cleaned_path.is_file());
            let chunk_path = if filler {
                let key = hash_hex(&(
                    "filler-v1",
                    f_end - f_start,
                    src_w,
                    src_h,
                    fps.to_bits(),
                    enc_profile.profile_name(),
                    &frame_tags,
                ));
                req.work_dir
                    .join(format!("{}fill-{key}.mp4", chunk_prefix()))
            } else if unused {
                path_for(false)
            } else {
                cleaned_path
            };
            let cached = chunk_path.is_file();
            PlannedChunk {
                ci,
                f_start,
                f_end,
                has_work,
                chunk_path,
                cached,
                first_played: played.flatten().unwrap_or(usize::MAX),
                filler,
            }
        })
        .collect();
    let pictured = planned_chunks.iter().any(|chunk| chunk.filler).then(|| {
        let mut spans = Vec::new();
        let mut chunks = planned_chunks.iter().peekable();
        while let Some(first) = chunks.next() {
            if first.filler {
                continue;
            }
            let mut end = first.f_end;
            while chunks.peek().is_some_and(|chunk| !chunk.filler) {
                if let Some(next) = chunks.next() {
                    end = next.f_end;
                }
            }
            spans.push(PicturedStretch {
                after_filler: (first.f_start > 0).then(|| first.f_start as f64 / fps),
                before_filler: (end < total_frames).then(|| end as f64 / fps),
            });
        }
        spans
    });
    // The chunks to clean first, the first played first (#61), then the copies; each by its weight.
    planned_chunks.sort_by_key(|c| (!(c.has_work && !c.cached), c.first_played, c.ci));
    let weight_of = |c: &PlannedChunk| {
        if c.cached || c.filler {
            0.0
        } else if c.has_work {
            1.0
        } else {
            COPY_WEIGHT
        }
    };
    let total_weight: f64 = planned_chunks.iter().map(weight_of).sum();
    let to_clean = planned_chunks
        .iter()
        .filter(|c| c.has_work && !c.cached)
        .count();

    let any_uncached_work = planned_chunks.iter().any(|c| c.has_work && !c.cached);
    let (gpu_inpainter, backend_label) = if any_uncached_work {
        init_gpu_inpainter(inpainter.as_deref(), req.options.device)?
    } else {
        (None, "cached".into())
    };

    // Sample frames ONLY when an uncached chunk actually needs static math un-blending
    // or explicit `Method::Math` subtitles (using fast keyframe seeks on > 60 s videos so
    // a 2-hour video never decodes all 216,000 frames just to pull 48 samples).
    let need_samples = planned_chunks.iter().any(|c| {
        if !c.has_work || c.cached {
            return false;
        }
        let c_start = c.f_start as f64 / fps;
        let c_end = c.f_end as f64 / fps;
        let probes = [
            c_start + 0.01,
            (c_start + c_end) * 0.5,
            (c_end - 0.01).max(c_start),
        ];
        selected.iter().enumerate().any(|(i, d)| {
            probes.iter().any(|&t| {
                let m = plan.method_at(i, d, t);
                let static_math = d.spans.is_empty()
                    && !d.pixels.is_empty()
                    && matches!(m, edit_clean::Method::Auto | edit_clean::Method::Math);
                let sub_math = !d.spans.is_empty() && m == edit_clean::Method::Math;
                // A moving mark under hand boxes is learned from the samples (#80).
                let hand_mark = d.manual
                    && !d.spans.is_empty()
                    && matches!(m, edit_clean::Method::Auto | edit_clean::Method::Math);
                static_math || sub_math || hand_mark
            })
        })
    });
    let sample_frames = if need_samples {
        let mut frames = if duration > 60.0 {
            decode_nv12_seek_samples(
                &req.input,
                src_w as usize,
                src_h as usize,
                duration,
                STATIC_SAMPLES,
                cancel,
            )?
        } else {
            let s_fps = (STATIC_SAMPLES as f64 / duration).min(fps).max(0.05);
            decode_nv12_sampled(&req.input, src_w as usize, src_h as usize, s_fps, cancel)?
        };
        // Plus frames inside the tracked boxes' active times, accurately seeked: a short track
        // in a long video can otherwise see none of the evenly spaced whole-video samples (#80).
        let active_times = moving_mark_sample_times(&selected, &plan, duration);
        if !active_times.is_empty() {
            frames.extend(decode_nv12_at_times(
                &req.input,
                src_w as usize,
                src_h as usize,
                &active_times,
                true,
                cancel,
            )?);
            frames.sort_by_key(|f| (f.pts.value as f64 / f64::from(f.pts.scale) * 1000.0) as i64);
        }
        frames
    } else {
        Vec::new()
    };
    let sample_frames = Arc::new(sample_frames);

    // Pre-fit static math removers ONCE for the entire video instead of refitting per chunk.
    let sel_refs_top: Vec<&Detection> = selected.iter().collect();
    let math_statics = FramePipeline::fit_static_removers(
        (src_w as usize, src_h as usize),
        &sample_frames,
        &sel_refs_top,
    );
    // …and the moving see-through marks under hand boxes, once (`remove/tracked.rs`).
    let tracked = FramePipeline::fit_tracked_marks(
        (src_w as usize, src_h as usize),
        &sample_frames,
        &sel_refs_top,
        &plan,
    );
    {
        let mut said: Vec<*const edit_clean::TrackedMark> = vec![];
        for (d, mark) in selected.iter().zip(&tracked) {
            if let Some(mark) = mark {
                if !said.contains(&Arc::as_ptr(mark)) {
                    said.push(Arc::as_ptr(mark));
                    crate::log::info(
                        "clean",
                        format!("hand boxes from {}: {}", d.id, mark.describe()),
                    );
                }
            }
        }
    }
    let tracked = &tracked;

    // Concurrency: with the model on every frame (`inpaint` asked for), 4 workers overlap hw
    // decode + CPU prep + batched GPU inpaint + hw encode without blowing VRAM; otherwise (`auto`
    // runs the model on a frame now and then) fan out across cores, within the hardware
    // encoder's sessions.
    let mut workers = if req.options.threads > 0 {
        req.options.threads
    } else if gpu_inpainter.is_some() && plan.requires_inpaint() {
        // The model on every frame (asked for by name): stay inside BAR1/VRAM headroom.
        crate::gpu::cap().min(3)
    } else {
        let max_auto = match enc_profile {
            // Each worker holds 1 CUDA context; stay safely within BAR1/NVENC headroom
            // (<= 3 on 256 MiB BAR1 cards without Resizable BAR, <= 4 with Resizable BAR).
            ChunkEncoder::Nvenc => {
                let cap = crate::gpu::cap().min(4);
                if gpu_inpainter.is_some() && cap <= crate::gpu::SMALL_BAR1_CAP {
                    2
                } else {
                    cap
                }
            }
            ChunkEncoder::VideoToolbox | ChunkEncoder::Libx265 => 10,
        };
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        (cores * 3 / 4).clamp(2, max_auto)
    }
    .min(chunks_total.max(1));

    // One machine-wide encoder session slot per worker (#75), the same budget effects and exports
    // hold slots in. Before, the whole clean counted as one whatever its fan-out, so eight NVENC
    // chunk encoders could open beside renders and exports until the driver refused one 24 minutes
    // in. With no slots, restart with the software encoder's own chunk cache.
    let mut _encoder_slots: Vec<crate::gpu::Slot> = Vec::new();
    if enc_profile == ChunkEncoder::Nvenc && planned_chunks.iter().any(|chunk| !chunk.cached) {
        for _ in 0..workers {
            match crate::gpu::take("a clean encoder") {
                Some(slot) => _encoder_slots.push(slot),
                None => break,
            }
        }
        if _encoder_slots.is_empty() {
            return Err(CLEAN_ENCODER_BUSY.into());
        } else if _encoder_slots.len() < workers {
            crate::log::info(
                "clean",
                format!(
                    "{} hardware-encoder slots free: {} chunks at once, not {}",
                    _encoder_slots.len(),
                    _encoder_slots.len(),
                    workers
                ),
            );
            workers = _encoder_slots.len();
        }
    }
    // Hardware decode without NVENC (or after the encoder fell back): one CUDA decoder context,
    // counted as before. None free decodes in FFmpeg's software path rather than over the budget.
    let _card = if !matches!(enc_profile, ChunkEncoder::Nvenc)
        && use_hw_decode
        && !cfg!(target_os = "macos")
    {
        match crate::gpu::take("a clean decoder") {
            Some(slot) => Some(slot),
            None if crate::gpu::nvenc() => {
                use_hw_decode = false;
                None
            }
            None => None,
        }
    } else {
        None
    };

    let mut fillers = std::collections::HashSet::new();
    for chunk in planned_chunks
        .iter()
        .filter(|chunk| chunk.filler && !chunk.cached)
    {
        if fillers.insert(&chunk.chunk_path) {
            encode_filler(
                &chunk.chunk_path,
                chunk.f_end - chunk.f_start,
                src_w,
                src_h,
                fps,
                enc_profile,
                &frame_tags,
                cancel,
            )
            .map_err(|error| {
                if enc_profile == ChunkEncoder::Nvenc
                    && (encoder_failed(&error) || is_cuda_oom(&error))
                {
                    format!("{CLEAN_NVENC_FALLBACK}: {error}")
                } else {
                    error
                }
            })?;
        }
    }

    // Chunks start now (the model, GPU and samples ready): time left is measured from here.
    progress(CleanProgress {
        fraction: base_progress,
        chunks_done: 0,
        chunks_total: to_clean,
    });
    let done_weight = parking_lot::Mutex::new(0.0f64);
    let reused_count = AtomicUsize::new(0);
    let cleaned_count = AtomicUsize::new(0);
    let copied_count = AtomicUsize::new(0);

    let results: parking_lot::Mutex<Vec<(usize, PathBuf, PipelineStats)>> =
        parking_lot::Mutex::new(Vec::with_capacity(chunks_total));
    // Cleaned chunks pipe raw NV12 frames into CPU RAM anyway: on Linux NVENC, decode
    // cleaned chunks on the CPU so each worker holds at most 1 CUDA context (encoder only),
    // never 2 simultaneous CUDA contexts (NVDEC + NVENC) per slot.
    let clean_hw_decode =
        use_hw_decode && (cfg!(target_os = "macos") || !matches!(enc_profile, ChunkEncoder::Nvenc));
    let chunk_error = |err: String| {
        if enc_profile == ChunkEncoder::Nvenc && is_cuda_oom(&err) {
            format!("{CLEAN_NVENC_FALLBACK}: {err}")
        } else {
            err
        }
    };

    run_chunks(
        planned_chunks.len(),
        workers,
        cancel,
        &ENCODER_BACKOFF,
        |pos| {
            let pc = planned_chunks
                .get(pos)
                .ok_or_else(|| format!("no chunk {pos}"))?;
            let (ci, f_start, f_end) = (pc.ci, pc.f_start, pc.f_end);
            let chunk_path = pc.chunk_path.clone();
            let st = if pc.filler {
                PipelineStats::default()
            } else if pc.cached {
                reused_count.fetch_add(1, Ordering::Relaxed);
                PipelineStats::default()
            } else if !pc.has_work {
                encode_untouched_chunk(
                    &req.input,
                    &chunk_path,
                    f_start,
                    f_end - f_start,
                    src_w,
                    src_h,
                    exact_src_size,
                    fps,
                    enc_profile,
                    use_hw_decode,
                    can_pass_cuda,
                    cancel,
                )
                .map_err(chunk_error)?;
                copied_count.fetch_add(1, Ordering::Relaxed);
                PipelineStats::default()
            } else {
                let st = clean_chunk(
                    &req.input,
                    &chunk_path,
                    f_start,
                    f_end,
                    total_frames,
                    (src_w as usize, src_h as usize),
                    exact_src_size,
                    fps,
                    &sample_frames,
                    &math_statics,
                    tracked,
                    &selected,
                    &plan,
                    req.options.smooth,
                    inpainter.clone(),
                    gpu_inpainter.clone(),
                    enc_profile,
                    &frame_tags,
                    clean_hw_decode,
                    cancel,
                )
                .map_err(chunk_error)?;
                cleaned_count.fetch_add(1, Ordering::Relaxed);
                st
            };
            results.lock().push((ci, chunk_path, st));
            let mut done = done_weight.lock();
            *done += weight_of(pc);
            let frac = if total_weight > 0.0 {
                *done / total_weight
            } else {
                1.0
            };
            progress(CleanProgress {
                fraction: base_progress + (0.95 - base_progress) * frac,
                chunks_done: cleaned_count.load(Ordering::Relaxed),
                chunks_total: to_clean,
            });
            Ok(())
        },
    )
    .map_err(|err| {
        if err == "cancelled" {
            err
        } else {
            let kept = cleaned_count.load(Ordering::Relaxed) + copied_count.load(Ordering::Relaxed);
            format!("{err} ({kept} chunks made this run are kept: cleaning it again reuses them)")
        }
    })?;
    if is_cancelled(cancel) {
        return Err("cancelled".into());
    }

    let mut ordered = results.into_inner();
    ordered.sort_by_key(|(ci, _, _)| *ci);
    let mut total_stats = PipelineStats::default();
    let mut chunk_files = Vec::with_capacity(ordered.len());
    for (_, path, st) in ordered {
        total_stats.add(&st);
        chunk_files.push(path);
    }

    concat_chunks_with_audio(
        &chunk_files,
        &req.input,
        &req.output,
        &req.work_dir,
        total_frames as f64 / fps,
        cancel,
    )?;
    prune_stale_chunks(&req.work_dir, &chunk_files);
    progress(CleanProgress {
        fraction: 1.0,
        chunks_done: to_clean,
        chunks_total: to_clean,
    });

    Ok(CleanOutput {
        output: req.output.clone(),
        width: src_w,
        height: src_h,
        fps,
        duration,
        detections,
        stats: total_stats,
        chunks_total,
        chunks_reused: reused_count.load(Ordering::Relaxed),
        chunks_cleaned: cleaned_count.load(Ordering::Relaxed),
        chunks_copied: copied_count.load(Ordering::Relaxed),
        chunks_unused,
        pictured,
        backend: backend_label,
        encoder: enc_profile.profile_name().to_owned(),
    })
}

/// The waits before a chunk whose encoder failed is tried again (#75, #90): one try more than
/// waits, about 2.8 minutes in all before the clean fails.
const ENCODER_BACKOFF: [Duration; 5] = [
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(60),
];
/// A failed encoder lowers how many chunks encode at once to what was still encoding then; this
/// long without another failure and each chunk finished raises it by one again, up to the workers.
const ENCODER_CALM: Duration = Duration::from_secs(30);

/// Whether an FFmpeg error indicates CUDA/NVENC GPU memory exhaustion (BAR1 or VRAM).
/// Never retry NVENC on this error: use libx265 to avoid wedging the driver.
fn is_cuda_oom(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("cuda_error_out_of_memory")
        || lower.contains("out of memory")
        || lower.contains("cannot allocate memory")
        || lower.contains("cuctxcreate")
        || lower.contains("openencodesessionex failed")
}

/// Whether a chunk failed in its encoder (or the single FFmpeg of an untouched chunk), which
/// another try may get past: the hardware encoder is shared with effect renders and exports.
/// A full disk is the disk's, never retried.
fn encoder_failed(err: &str) -> bool {
    let encoder = err.starts_with("ffmpeg encode failed")
        || err.starts_with("untouched chunk encode")
        || err.starts_with("failed to spawn ffmpeg encoder");
    encoder && !err.contains("No space left on device") && !err.contains("Disk quota exceeded")
}

/// What [`run_chunks`]' workers share: the chunks not started, those to try again (with how many
/// tries they've had and when they're due), and how many encode at once.
struct ChunkSlots {
    next: usize,
    again: Vec<(usize, usize, Instant)>,
    open: usize,
    cap: usize,
    refused_at: Option<Instant>,
    failed: Option<String>,
}

/// Runs `work` on chunks `0..count` across `workers` threads (#75, #90). A chunk that fails in its
/// encoder (Dec 4, an RTX 4060 shared with effect renders: NVENC's "OpenEncodeSessionEx failed:
/// incompatible client key", its sessions all taken, or CUDA out of memory; a broken pipe was the
/// same encoder gone) is tried again after the next of `backoff`'s waits, and how many chunks
/// encode at once drops to what was still encoding, rising again once the encoder has been calm
/// (`ENCODER_CALM`). Before, the first such failure ended the clean, 24 minutes in. Out of tries,
/// or any other failure, it ends with that error; every chunk finished stays in the work dir.
fn run_chunks(
    count: usize,
    workers: usize,
    cancel: Option<&AtomicBool>,
    backoff: &[Duration],
    work: impl Fn(usize) -> Result<(), String> + Sync,
) -> Result<(), String> {
    let workers = workers.clamp(1, count.max(1));
    let slots = parking_lot::Mutex::new(ChunkSlots {
        next: 0,
        again: Vec::new(),
        open: 0,
        cap: workers,
        refused_at: None,
        failed: None,
    });
    let changed = parking_lot::Condvar::new();
    let fail = |err: String| {
        slots.lock().failed.get_or_insert(err);
        changed.notify_all();
    };
    // The next chunk and its tries so far; None when there's nothing left for this worker. Its wait
    // ends when a chunk finishes or fails (`changed`), a try again falls due, or every 250 ms to see
    // a cancel.
    let take = || -> Option<(usize, usize)> {
        let mut s = slots.lock();
        loop {
            if is_cancelled(cancel) || s.failed.is_some() {
                return None;
            }
            let now = Instant::now();
            if s.open < s.cap {
                if s.next < count {
                    s.next += 1;
                    s.open += 1;
                    return Some((s.next - 1, 0));
                }
                if let Some(i) = s.again.iter().position(|a| a.2 <= now) {
                    let (pos, tries, _) = s.again.swap_remove(i);
                    s.open += 1;
                    return Some((pos, tries));
                }
            }
            if s.next >= count && s.again.is_empty() {
                return None;
            }
            let due = s.again.iter().map(|a| a.2).min();
            let wait = due.map_or(Duration::from_millis(250), |due| {
                due.saturating_duration_since(now)
                    .clamp(Duration::from_millis(1), Duration::from_millis(250))
            });
            changed.wait_for(&mut s, wait);
        }
    };
    let active_decoders = crate::util::decoders();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let (take, fail, work, slots, changed) = (&take, &fail, &work, &slots, &changed);
            let active_decoders = active_decoders.clone();
            scope.spawn(move || {
                crate::util::with_decoders(active_decoders, || {
                    let _kill_on_panic = crate::util::KillOnPanic::new();
                    let ran = crate::util::catch("cleaning video", || {
                        while let Some((pos, tries)) = take() {
                            let res = work(pos);
                            let mut s = slots.lock();
                            s.open -= 1;
                            match res {
                                Ok(()) => {
                                    let calm = s.refused_at.is_none_or(|at| at.elapsed() >= ENCODER_CALM);
                                    if calm && s.cap < workers {
                                        s.cap += 1;
                                    }
                                }
                                Err(_) if is_cancelled(cancel) => {}
                                Err(err) if encoder_failed(&err) && tries < backoff.len() => {
                                    let wait = backoff.get(tries).copied().unwrap_or_default();
                                    s.cap = s.open.max(1);
                                    s.refused_at = Some(Instant::now());
                                    s.again.push((pos, tries + 1, Instant::now() + wait));
                                    crate::log::warn(
                                        "clean",
                                        format!(
                                            "chunk {pos}'s encoder failed ({err}): tried again in {} s, {} chunks encoding at once meanwhile",
                                            wait.as_secs(),
                                            s.cap
                                        ),
                                    );
                                }
                                Err(err) => {
                                    let tried = if tries > 0 { format!(" (tried {} times)", tries + 1) } else { String::new() };
                                    s.failed.get_or_insert(format!("{err}{tried}"));
                                }
                            }
                            drop(s);
                            changed.notify_all();
                        }
                    });
                    if let Err(err) = ran {
                        fail(err);
                    }
                });
            });
        }
    });
    if is_cancelled(cancel) {
        return Err("cancelled".into());
    }
    slots.into_inner().failed.map_or(Ok(()), Err)
}

/// Hardware decode args for `clean_chunk` when enabled (empty on software-only or CPU mode).
fn hw_decode_args(use_hw: bool) -> &'static [&'static str] {
    if !use_hw {
        return &[];
    }
    if cfg!(target_os = "macos") {
        &["-hwaccel", "videotoolbox"]
    } else if crate::export::encoders().nvenc {
        &["-hwaccel", "cuda"]
    } else {
        &[]
    }
}

/// Whether this machine's hardware decoder reads `input`, asked of its first second before any
/// frame of it is decoded there. Where the chip can't decode the codec (AV1 on an M1 or M2),
/// `-hwaccel` has FFmpeg pick its hardware-only decoder, which gives no frame at all and reads on
/// to the end of the file (Dec 2, the M1: `clean detect` on an AV1 file said it could not decode
/// any frames).
fn hw_decodes(input: &Path) -> bool {
    let args = hw_decode_args(true);
    if args.is_empty() {
        return false;
    }
    crate::util::ffmpeg_command()
        .args(["-hide_banner", "-loglevel", "error"])
        .args(args)
        .args(["-t", "1", "-i"])
        .arg(input)
        .args(["-map", "0:v:0", "-frames:v", "1", "-vf", "scale=16:16"])
        .args(["-f", "rawvideo", "-pix_fmt", "gray", "pipe:1"])
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|out| out.status.success() && out.stdout.len() >= 16 * 16)
}

/// Read a child's stderr as it writes it, keeping the end for the error message. Left unread until
/// the child exits, a full pipe stops it mid-write while we wait for its frames, for good (Dec 2,
/// the M1: removal on a 60 s AV1 file hung with three decoders at 0% CPU).
fn stderr_tail(pipe: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut tail: Vec<u8> = Vec::new();
        let mut buf = [0u8; 4096];
        if let Some(mut pipe) = pipe {
            while let Ok(n @ 1..) = pipe.read(&mut buf) {
                tail.extend(buf.iter().take(n));
                tail.drain(..tail.len().saturating_sub(1024));
            }
        }
        String::from_utf8_lossy(&tail).trim().to_owned()
    })
}

/// Clean a single `[f_start, f_end)` frame chunk via NV12 FFmpeg decode → `FramePipeline` → FFmpeg encode,
/// with a small temporal pre-roll / post-roll so chunk seams are invisible and frame counts stay exact.
#[allow(clippy::too_many_arguments)]
fn clean_chunk(
    input: &Path,
    chunk_path: &Path,
    f_start: usize,
    f_end: usize,
    total_frames: usize,
    (w, h): (usize, usize),
    exact_src_size: bool,
    fps: f64,
    sample_frames: &[Frame],
    math_statics: &[Option<Arc<Remover>>],
    tracked: &[Option<Arc<edit_clean::TrackedMark>>],
    selected: &[Detection],
    plan: &RemovePlan,
    smooth_opts: edit_clean::SmoothOptions,
    inpainter: Option<Arc<Inpainter>>,
    gpu_inpainter: Option<Arc<GpuInpainter>>,
    enc_profile: ChunkEncoder,
    frame_tags: &str,
    use_hw_decode: bool,
    cancel: Option<&AtomicBool>,
) -> Result<PipelineStats, String> {
    // Try hardware decode first when enabled; if the codec isn't supported by hardware decode
    // and fails before producing any frames, fall back cleanly to software decode.
    if use_hw_decode {
        match clean_chunk_once(
            input,
            chunk_path,
            f_start,
            f_end,
            total_frames,
            (w, h),
            exact_src_size,
            fps,
            sample_frames,
            math_statics,
            tracked,
            selected,
            plan,
            smooth_opts,
            inpainter.clone(),
            gpu_inpainter.clone(),
            enc_profile,
            frame_tags,
            true,
            cancel,
        ) {
            Ok(stats) => return Ok(stats),
            // A cancel kills the FFmpegs first, so the read fails with a broken pipe rather than
            // "cancelled": without this check the software retry started a new decode after it.
            Err(_) if is_cancelled(cancel) => return Err("cancelled".into()),
            Err(err) if err == "cancelled" || is_cuda_oom(&err) => return Err(err),
            Err(err) => {
                crate::log::warn(
                    "clean",
                    format!("hw decode chunk {f_start}..{f_end} failed ({err}); retrying software decode"),
                );
            }
        }
    }
    clean_chunk_once(
        input,
        chunk_path,
        f_start,
        f_end,
        total_frames,
        (w, h),
        exact_src_size,
        fps,
        sample_frames,
        math_statics,
        tracked,
        selected,
        plan,
        smooth_opts,
        inpainter,
        gpu_inpainter,
        enc_profile,
        frame_tags,
        false,
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
fn clean_chunk_once(
    input: &Path,
    chunk_path: &Path,
    f_start: usize,
    f_end: usize,
    total_frames: usize,
    (w, h): (usize, usize),
    exact_src_size: bool,
    fps: f64,
    sample_frames: &[Frame],
    math_statics: &[Option<Arc<Remover>>],
    tracked: &[Option<Arc<edit_clean::TrackedMark>>],
    selected: &[Detection],
    plan: &RemovePlan,
    smooth_opts: edit_clean::SmoothOptions,
    inpainter: Option<Arc<Inpainter>>,
    gpu_inpainter: Option<Arc<GpuInpainter>>,
    enc_profile: ChunkEncoder,
    frame_tags: &str,
    use_hw_decode: bool,
    cancel: Option<&AtomicBool>,
) -> Result<PipelineStats, String> {
    let sel_refs: Vec<&Detection> = selected.iter().collect();
    let mut pipeline = FramePipeline::new_with_statics(
        (w, h),
        sample_frames,
        &sel_refs,
        plan.clone(),
        smooth_opts,
        inpainter,
        math_statics.to_vec(),
    )
    .map_err(|e| e.to_string())?
    .with_gpu_inpainter(gpu_inpainter)
    .with_tracked_marks(tracked.to_vec());

    let target_frames = f_end.saturating_sub(f_start).max(1);
    // Back far enough to have seen the scene behind a subtitle already on at the chunk's start
    // (`Method::Auto` fills it with the real pixels when the shot is still).
    let history = pipeline.history_wanted(f_start as f64 / fps, MAX_HISTORY_SECONDS);
    let pre_frames = f_start.min(CHUNK_PAD_FRAMES.max((history * fps).ceil() as usize));
    // The ones before the pad are only looked at, not cleaned.
    let pad_frames = pre_frames.min(CHUNK_PAD_FRAMES);
    let look_frames = pre_frames - pad_frames;
    let post_frames = total_frames.saturating_sub(f_end).min(CHUNK_PAD_FRAMES);
    let dec_start_frame = f_start - pre_frames;
    let dec_frames = target_frames + pre_frames + post_frames;
    let dec_start_s = dec_start_frame as f64 / fps;

    let vf = if exact_src_size {
        format!("fps={fps:.6}")
    } else {
        format!("fps={fps:.6},scale={w}:{h}")
    };

    let mut dec = crate::util::ffmpeg_command();
    dec.args(["-hide_banner", "-loglevel", "error"])
        .args(hw_decode_args(use_hw_decode))
        .args(["-ss", &format!("{dec_start_s:.6}"), "-i"])
        .arg(input)
        .args([
            "-map",
            "0:v:0",
            "-vf",
            &vf,
            "-frames:v",
            &dec_frames.to_string(),
            "-f",
            "rawvideo",
            "-pix_fmt",
            "nv12",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut dec_child = crate::util::Watched::new(
        dec.spawn()
            .map_err(|e| format!("failed to spawn ffmpeg decoder: {e}"))?,
    );
    let Some(mut dec_out) = dec_child.child.stdout.take() else {
        dec_child.stop();
        return Err("ffmpeg decoder had no stdout".into());
    };
    let dec_errors = stderr_tail(dec_child.child.stderr.take());

    let mut tmp_guard = TempFileGuard::new(unique_tmp_path(chunk_path, "tmp.mp4"));
    let mut enc = build_chunk_encoder_cmd(
        tmp_guard.path(),
        w as u32,
        h as u32,
        fps,
        enc_profile,
        frame_tags,
    );
    let mut enc_child = crate::util::Watched::new(
        enc.spawn()
            .map_err(|e| format!("failed to spawn ffmpeg encoder: {e}"))?,
    );
    let Some(mut enc_in) = enc_child.child.stdin.take() else {
        dec_child.stop();
        enc_child.stop();
        return Err("ffmpeg encoder had no stdin".into());
    };
    let enc_errors = stderr_tail(enc_child.child.stderr.take());

    // Reading the decoder, cleaning and writing the encoder overlap: each on its own thread,
    // a few frames apart, so a chunk goes at the pace of the slowest rather than all three
    // added up (a 1080p frame is 3 MB through each pipe).
    let (y_len, uv_len) = (w * h, w * h / 2);
    let timescale = 1000i32;
    let (frames_tx, frames_rx) = mpsc::sync_channel::<(Vec<u8>, Vec<u8>)>(4);
    let (clean_tx, clean_rx) = mpsc::sync_channel::<Frame>(4);
    // Written frames' buffers go back to the reader: a 3 MB frame allocated fresh for each read
    // costs page faults that, with eight chunks at once, add up to more than the cleaning.
    let (free_tx, free_rx) = mpsc::channel::<(Vec<u8>, Vec<u8>)>();
    let free_back = free_tx.clone();
    let mut written = 0usize;
    let mut cancelled = false;
    let wrote = std::thread::scope(|scope| {
        scope.spawn(move || loop {
            let (mut y, mut uv) = free_rx
                .try_recv()
                .unwrap_or_else(|_| (vec![0u8; y_len], vec![0u8; uv_len]));
            if dec_out.read_exact(&mut y).is_err() || dec_out.read_exact(&mut uv).is_err() {
                break;
            }
            if frames_tx.send((y, uv)).is_err() {
                break;
            }
        });
        let writer = scope.spawn(move || -> Result<(), String> {
            for clean in clean_rx {
                write_nv12(&mut enc_in, &clean)?;
                let _ = free_tx.send((clean.y, clean.uv));
            }
            drop(enc_in);
            Ok(())
        });

        let mut dec_idx = 0usize;
        let mut emitted_idx = 0usize;
        let mut ready_batch: Vec<Frame> = Vec::with_capacity(24);
        let mut send = |ready: &mut Vec<Frame>, emitted_idx: &mut usize| -> bool {
            for clean in ready.drain(..) {
                if *emitted_idx >= pad_frames && written < target_frames {
                    if clean_tx.send(clean).is_err() {
                        return false;
                    }
                    written += 1;
                } else {
                    let _ = free_back.send((clean.y, clean.uv));
                }
                *emitted_idx += 1;
            }
            true
        };
        for (y, uv) in &frames_rx {
            if is_cancelled(cancel) {
                cancelled = true;
                break;
            }
            let t_s = (dec_start_frame + dec_idx) as f64 / fps;
            let frame = Frame {
                pts: Time {
                    value: (t_s * f64::from(timescale)).round() as i64,
                    scale: timescale,
                },
                w,
                h,
                y,
                uv,
            };
            dec_idx += 1;
            if dec_idx <= look_frames {
                pipeline.observe(&frame);
                let _ = free_back.send((frame.y, frame.uv));
                continue;
            }
            pipeline.push_batched(frame, &mut ready_batch);
            if !send(&mut ready_batch, &mut emitted_idx) {
                break;
            }
        }
        if !cancelled && !is_cancelled(cancel) {
            pipeline.flush_batched(&mut ready_batch);
            send(&mut ready_batch, &mut emitted_idx);
        }
        drop(send);
        drop(clean_tx);
        // Stop the decoder before waiting on the reader, which may sit in a full pipe.
        if cancelled || is_cancelled(cancel) {
            dec_child.stop();
            enc_child.stop();
        }
        drop(frames_rx);
        writer
            .join()
            .unwrap_or_else(|_| Err("encoder writer panicked".into()))
    });
    if cancelled || is_cancelled(cancel) {
        dec_child.stop();
        enc_child.stop();
        return Err("cancelled".into());
    }
    if let Err(write_err) = wrote {
        // The encoder went away under the frames (it never opened: NVENC's sessions all taken, or
        // the GPU out of memory, #75/#90): its own words, not only "Broken pipe".
        dec_child.stop();
        let _ = enc_child.wait();
        let said = enc_errors.join().unwrap_or_default();
        return Err(format!(
            "ffmpeg encode failed for chunk frames {f_start}..{f_end}: {} ({write_err})",
            crate::util::ffmpeg_said(&said).unwrap_or_else(|| "no details".into())
        ));
    }

    let dec_status = dec_child.wait().map_err(|e| format!("decoder wait: {e}"))?;
    let enc_status = enc_child.wait().map_err(|e| format!("encoder wait: {e}"))?;
    if is_cancelled(cancel) {
        return Err("cancelled".into());
    }
    if !dec_status.success() || written == 0 {
        return Err(format!(
            "ffmpeg decode failed for chunk frames {f_start}..{f_end} (written {written}): {}",
            dec_errors.join().unwrap_or_default()
        ));
    }
    if !enc_status.success() {
        return Err(format!(
            "ffmpeg encode failed for chunk frames {f_start}..{f_end}: {}",
            enc_errors.join().unwrap_or_default()
        ));
    }
    std::fs::rename(tmp_guard.path(), chunk_path)
        .map_err(|e| format!("rename chunk {}: {e}", chunk_path.display()))?;
    tmp_guard.disarm();
    Ok(pipeline.stats())
}

/// Encode an untouched chunk (zero active detections) with matching codec/fps/timebase so concat is seamless.
#[allow(clippy::too_many_arguments)]
fn encode_untouched_chunk(
    input: &Path,
    chunk_path: &Path,
    f_start: usize,
    target_frames: usize,
    w: u32,
    h: u32,
    exact_src_size: bool,
    fps: f64,
    enc_profile: ChunkEncoder,
    use_hw_decode: bool,
    can_pass_cuda: bool,
    cancel: Option<&AtomicBool>,
) -> Result<(), String> {
    let run = |hw_dec: bool| -> Result<(), String> {
        if is_cancelled(cancel) {
            return Err("cancelled".into());
        }
        let mut tmp_guard = TempFileGuard::new(unique_tmp_path(chunk_path, "tmp.mp4"));
        let c_start = f_start as f64 / fps;
        let vf = if exact_src_size {
            format!("fps={fps:.6}")
        } else {
            format!("fps={fps:.6},scale={w}:{h}")
        };
        let cuda_direct = hw_dec && can_pass_cuda;
        let mut cmd = crate::util::ffmpeg_command();
        cmd.args(["-y", "-hide_banner", "-loglevel", "error"]);
        if cuda_direct {
            cmd.args(["-hwaccel", "cuda", "-hwaccel_output_format", "cuda"]);
        } else {
            cmd.args(hw_decode_args(hw_dec));
        }
        cmd.args(["-ss", &format!("{c_start:.6}"), "-i"])
            .arg(input)
            .args([
                "-map",
                "0:v:0",
                "-an",
                "-vf",
                &vf,
                "-frames:v",
                &target_frames.max(1).to_string(),
            ]);
        cmd.args(enc_profile.codec_args())
            .args(["-g", &crate::master_encode::key_interval(fps)]);
        if !cuda_direct {
            cmd.args(["-pix_fmt", "yuv420p"]);
        }
        cmd.args(["-video_track_timescale", "90000", "-f", "mp4"])
            .arg(tmp_guard.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        let mut child = crate::util::Watched::new(
            cmd.spawn()
                .map_err(|e| format!("untouched chunk encode spawn failed: {e}"))?,
        );
        let errors = stderr_tail(child.child.stderr.take());
        let status = child
            .wait()
            .map_err(|e| format!("untouched chunk encode failed: {e}"))?;
        if is_cancelled(cancel) {
            return Err("cancelled".into());
        }
        if !status.success() {
            return Err(format!(
                "untouched chunk encode failed: {}",
                errors.join().unwrap_or_default()
            ));
        }
        std::fs::rename(tmp_guard.path(), chunk_path)
            .map_err(|e| format!("rename chunk {}: {e}", chunk_path.display()))?;
        tmp_guard.disarm();
        Ok(())
    };
    if use_hw_decode {
        match run(true) {
            Ok(()) => return Ok(()),
            Err(_) if is_cancelled(cancel) => return Err("cancelled".into()),
            Err(err) if err == "cancelled" || is_cuda_oom(&err) => return Err(err),
            Err(_) => {}
        }
    }
    run(false)
}

/// Encode `frames` of black as a chunk is (`build_chunk_encoder_cmd`: the same encoder, size, rate and timescale as a
/// cleaned chunk), so it joins the others by stream copy. A still black picture is a few KB a second.
#[allow(clippy::too_many_arguments)]
fn encode_filler(
    chunk_path: &Path,
    frames: usize,
    w: u32,
    h: u32,
    fps: f64,
    enc: ChunkEncoder,
    frame_tags: &str,
    cancel: Option<&AtomicBool>,
) -> Result<(), String> {
    if is_cancelled(cancel) {
        return Err("cancelled".into());
    }
    if let Some(dir) = chunk_path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    let mut tmp_guard = TempFileGuard::new(unique_tmp_path(chunk_path, "tmp.mp4"));
    let mut cmd = build_chunk_encoder_cmd(tmp_guard.path(), w, h, fps, enc, frame_tags);
    let mut child = crate::util::Watched::new(
        cmd.spawn()
            .map_err(|e| format!("failed to spawn ffmpeg encoder for filler: {e}"))?,
    );
    let errors = stderr_tail(child.child.stderr.take());
    let Some(mut stdin) = child.child.stdin.take() else {
        child.stop();
        return Err("filler encoder had no stdin".into());
    };
    // Black in limited-range NV12: luma 16, chroma 128.
    let (y_len, uv_len) = (w as usize * h as usize, w as usize * h as usize / 2);
    let mut black = vec![16u8; y_len];
    black.resize(y_len + uv_len, 128);
    let mut wrote = Ok(());
    for _ in 0..frames.max(1) {
        if is_cancelled(cancel) {
            child.stop();
            return Err("cancelled".into());
        }
        if let Err(err) = stdin.write_all(&black) {
            wrote = Err(err);
            break;
        }
    }
    drop(stdin);
    let status = child
        .wait()
        .map_err(|e| format!("ffmpeg encode failed: filler: {e}"))?;
    let said = errors.join().unwrap_or_default();
    if let Err(err) = wrote {
        return Err(format!("ffmpeg encode failed: filler: {said} ({err})"));
    }
    if !status.success() {
        return Err(format!("ffmpeg encode failed: filler: {said}"));
    }
    std::fs::rename(tmp_guard.path(), chunk_path)
        .map_err(|e| format!("rename filler {}: {e}", chunk_path.display()))?;
    tmp_guard.disarm();
    Ok(())
}

/// What this build's chunk names start with: `chunk-v<CHUNK_VERSION>-`.
fn chunk_prefix() -> String {
    format!("chunk-v{}-", edit_clean::remove::plan::CHUNK_VERSION)
}

/// Removes the finished chunks in `work_dir` that another removal code version made (and the
/// unversioned ones from before chunk names said it): this build never reads them. Chunks of
/// this version stay, whatever options made them, for the next run that asks for them again.
fn prune_other_versions(work_dir: &Path) {
    let ours = chunk_prefix();
    let Ok(entries) = std::fs::read_dir(work_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if s.starts_with("chunk-")
            && s.ends_with(".mp4")
            && !s.ends_with(".tmp.mp4")
            && !s.starts_with(&ours)
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Remove superseded `chunk-*.mp4` files from `work_dir` while preserving the active run's chunks
/// for instant re-clean tweaks. Temp files written by another live process are left untouched.
fn prune_stale_chunks(work_dir: &Path, keep: &[PathBuf]) {
    let kept: std::collections::HashSet<&std::ffi::OsStr> =
        keep.iter().filter_map(|p| p.file_name()).collect();
    let own_tag = format!(".p{}-", std::process::id());
    let Ok(entries) = std::fs::read_dir(work_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if !s.starts_with("chunk-") || kept.contains(name.as_os_str()) {
            continue;
        }
        if s.ends_with(".tmp.mp4") {
            let stale = s.contains(&own_tag)
                || entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age.as_secs() > 600);
            if stale {
                let _ = std::fs::remove_file(entry.path());
            }
        } else if s.ends_with(".mp4") || s.ends_with(".mp4.tmp") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Stream-copy all video frames. Limit the original audio on input so a short audio
/// track cannot end the picture early, and a long one cannot extend the copy's clock.
fn concat_chunks_with_audio(
    chunks: &[PathBuf],
    original: &Path,
    output: &Path,
    work_dir: &Path,
    video_seconds: f64,
    cancel: Option<&AtomicBool>,
) -> Result<(), String> {
    if is_cancelled(cancel) {
        return Err("cancelled".into());
    }
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create output dir {}: {e}", parent.display()))?;
        }
    }
    let list_guard = TempFileGuard::new(unique_tmp_path(&work_dir.join("concat-list"), "txt"));
    let mut list = String::new();
    for p in chunks {
        let escaped = p.to_string_lossy().replace('\'', "'\\''");
        list.push_str(&format!("file '{escaped}'\n"));
    }
    std::fs::write(list_guard.path(), &list).map_err(|e| format!("write concat list: {e}"))?;

    let mut tmp_out = TempFileGuard::new(unique_tmp_path(output, "clean.tmp.mp4"));
    let mut cmd = crate::util::ffmpeg_command();
    cmd.args([
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "concat",
        "-safe",
        "0",
        "-i",
    ])
    .arg(list_guard.path())
    .args(["-t", &format!("{video_seconds:.6}")])
    .arg("-i")
    .arg(original)
    .args([
        "-map",
        "0:v:0",
        "-map",
        "1:a?",
        "-c:v",
        "copy",
        "-tag:v",
        "hvc1",
        "-c:a",
        "copy",
        "-movflags",
        "+faststart",
    ])
    .arg(tmp_out.path())
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::piped());

    let mut child = crate::util::Watched::new(
        cmd.spawn()
            .map_err(|e| format!("concat chunks spawn failed: {e}"))?,
    );
    let errors = stderr_tail(child.child.stderr.take());
    let status = child
        .wait()
        .map_err(|e| format!("concat chunks failed: {e}"))?;
    if is_cancelled(cancel) {
        return Err("cancelled".into());
    }
    if !status.success() {
        return Err(format!(
            "concat chunks failed: {}",
            errors.join().unwrap_or_default()
        ));
    }
    std::fs::rename(tmp_out.path(), output)
        .map_err(|e| format!("rename output {}: {e}", output.display()))?;
    tmp_out.disarm();
    Ok(())
}

fn write_nv12(w: &mut impl Write, f: &Frame) -> Result<(), String> {
    w.write_all(&f.y)
        .and_then(|()| w.write_all(&f.uv))
        .map_err(|e| format!("write nv12 frame to encoder: {e}"))
}

impl ChunkEncoder {
    fn profile_name(self) -> &'static str {
        match self {
            ChunkEncoder::VideoToolbox => "hw-videotoolbox",
            ChunkEncoder::Nvenc => "hw-nvenc",
            ChunkEncoder::Libx265 => "sw-x265",
        }
    }
}

fn pick_encoder(
    requested: Option<EncoderProfile>,
    device: ComputeDevice,
) -> Result<ChunkEncoder, String> {
    let found = crate::export::encoders();
    if let Some(profile) = requested {
        return match profile {
            EncoderProfile::HwVideotoolbox if found.videotoolbox => Ok(ChunkEncoder::VideoToolbox),
            EncoderProfile::HwNvenc if found.nvenc => Ok(ChunkEncoder::Nvenc),
            EncoderProfile::SwX264 if found.hevc => Ok(ChunkEncoder::Libx265),
            other => Err(format!("this machine can't encode {}", other.name())),
        };
    }
    if device == ComputeDevice::Cpu {
        return Ok(ChunkEncoder::Libx265);
    }
    if found.videotoolbox {
        Ok(ChunkEncoder::VideoToolbox)
    } else if found.nvenc {
        Ok(ChunkEncoder::Nvenc)
    } else {
        Ok(ChunkEncoder::Libx265)
    }
}

/// Raw NV12 loses the frame tags that the untouched encoder inherits.
/// VideoToolbox reads them from the frames, including with FFmpeg's output
/// colour options set.
fn raw_frame_tags(video: &crate::probe::Stream) -> String {
    let colors = [
        ("colorspace", video.color_space.as_deref()),
        ("color_trc", video.color_transfer.as_deref()),
        ("color_primaries", video.color_primaries.as_deref()),
    ]
    .into_iter()
    .filter_map(|(name, value)| {
        let value = value.filter(|value| {
            !matches!(*value, "" | "unknown" | "reserved" | "gbr")
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })?;
        Some(format!("{name}={value}"))
    })
    .collect::<Vec<_>>();
    let mut filters = Vec::new();
    if !colors.is_empty() {
        filters.push(format!("setparams={}", colors.join(":")));
    }
    if let Some(sar) = video.sar.filter(|sar| sar.num > 0 && sar.den > 0) {
        filters.push(format!("setsar={}/{}:max={}", sar.num, sar.den, i32::MAX));
    }
    filters.join(",")
}

fn build_chunk_encoder_cmd(
    out_path: &Path,
    w: u32,
    h: u32,
    fps: f64,
    enc: ChunkEncoder,
    frame_tags: &str,
) -> std::process::Command {
    let mut cmd = crate::util::ffmpeg_command();
    cmd.args([
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "nv12",
        "-s",
        &format!("{w}x{h}"),
        "-r",
        &format!("{fps:.6}"),
        "-i",
        "pipe:0",
        "-an",
    ]);
    if !frame_tags.is_empty() {
        cmd.args(["-vf", frame_tags]);
    }
    cmd.args(enc.codec_args())
        .args([
            "-g",
            &crate::master_encode::key_interval(fps),
            "-pix_fmt",
            "yuv420p",
            "-video_track_timescale",
            "90000",
            "-f",
            "mp4",
        ])
        .arg(out_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    cmd
}

/// Stream sampled NV12 frames across `path` without buffering the whole video in memory.
/// On macOS (unified memory) uses VideoToolbox hardware decode; on Linux keeps CPU decode
/// to avoid PCIe download overhead on frames dropped by `fps=`.
fn stream_nv12_sampled(
    path: &Path,
    w: usize,
    h: usize,
    sample_fps: f64,
    cancel: Option<&AtomicBool>,
    mut on_frame: impl FnMut(usize, Frame, &mut Option<Vec<u8>>) -> bool,
) -> Result<(), String> {
    let mut cmd = crate::util::ffmpeg_command();
    cmd.args(["-hide_banner", "-loglevel", "error"]);
    if cfg!(target_os = "macos") {
        cmd.args(hw_decode_args(hw_decodes(path)));
    }
    cmd.arg("-i")
        .arg(path)
        .args([
            "-map",
            "0:v:0",
            "-vf",
            &format!("fps={sample_fps:.6}:start_time=0,scale={w}:{h}"),
            "-f",
            "rawvideo",
            "-pix_fmt",
            "nv12",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = crate::util::Watched::new(
        cmd.spawn()
            .map_err(|e| format!("spawn sample decoder: {e}"))?,
    );
    let Some(mut stdout) = child.child.stdout.take() else {
        child.stop();
        return Err("sample decoder had no stdout".into());
    };
    let y_len = w * h;
    let uv_len = w * h / 2;
    let mut y_buf = vec![0u8; y_len];
    let mut uv_buf = vec![0u8; uv_len];
    let mut idx = 0usize;
    let mut prev_probe: Option<Vec<u8>> = None;
    while stdout.read_exact(&mut y_buf).is_ok() && stdout.read_exact(&mut uv_buf).is_ok() {
        if is_cancelled(cancel) {
            child.stop();
            return Err("cancelled".into());
        }
        let t_s = idx as f64 / sample_fps;
        let frame = Frame {
            pts: Time {
                value: (t_s * 1000.0).round() as i64,
                scale: 1000,
            },
            w,
            h,
            y: y_buf.clone(),
            uv: uv_buf.clone(),
        };
        if !on_frame(idx, frame, &mut prev_probe) {
            child.stop();
            break;
        }
        idx += 1;
    }
    if is_cancelled(cancel) {
        child.stop();
        return Err("cancelled".into());
    }
    let _ = child.wait();
    Ok(())
}

/// Decode `count` evenly spaced full-res NV12 frames via fast keyframe seeks (`-ss` before `-i`)
/// in parallel, so a 2-hour video pulls 48 samples in ~1 s instead of decoding all 216,000 frames.
fn decode_nv12_seek_samples(
    path: &Path,
    w: usize,
    h: usize,
    duration: f64,
    count: usize,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<Frame>, String> {
    let n = count.max(2);
    let step = duration / n as f64;
    let times: Vec<f64> = (0..n)
        .map(|i| ((i as f64 + 0.5) * step).clamp(0.0, (duration - 0.1).max(0.0)))
        .collect();
    decode_nv12_at_times(path, w, h, &times, false, cancel)
}

/// Decode one NV12 frame at each requested time. `accurate` costs the frames between a keyframe
/// and the requested time, and is worth it for the short active span of a tracked moving mark:
/// the nearest preceding keyframe can be outside the span entirely (#80).
fn decode_nv12_at_times(
    path: &Path,
    w: usize,
    h: usize,
    sample_times: &[f64],
    accurate: bool,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<Frame>, String> {
    let times: Vec<(usize, f64)> = sample_times
        .iter()
        .copied()
        .enumerate()
        .map(|(i, t)| (i, t.max(0.0)))
        .collect();
    let n = times.len().max(1);
    let y_len = w * h;
    let uv_len = w * h / 2;
    let next = AtomicUsize::new(0);
    let out: parking_lot::Mutex<Vec<(usize, Frame)>> =
        parking_lot::Mutex::new(Vec::with_capacity(n));
    let workers = std::thread::available_parallelism()
        .map_or(2, |c| c.get())
        .clamp(2, 8)
        .min(n);

    let active_decoders = crate::util::decoders();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let times = &times;
            let next = &next;
            let out = &out;
            let active_decoders = active_decoders.clone();
            scope.spawn(move || {
                crate::util::with_decoders(active_decoders, || loop {
                    if is_cancelled(cancel) {
                        break;
                    }
                    let pos = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&(idx, t_s)) = times.get(pos) else {
                        break;
                    };
                    // The keyframe at or before `t_s`, as it is: a sample needn't be exact, and an
                    // exact seek decodes up to a few hundred frames past it for each (48 of them
                    // were 4–5 s of a 4-minute 1080p clean, Dec 3).
                    let mut cmd = crate::util::ffmpeg_command();
                    cmd.args(["-hide_banner", "-loglevel", "error"]);
                    if !accurate {
                        cmd.args(["-skip_frame", "nokey", "-noaccurate_seek"]);
                    }
                    let Ok(spawned) = cmd
                        .args(["-ss", &format!("{t_s:.3}"), "-i"])
                        .arg(path)
                        .args([
                            "-map",
                            "0:v:0",
                            "-frames:v",
                            "1",
                            "-vf",
                            &format!("scale={w}:{h}"),
                            "-f",
                            "rawvideo",
                            "-pix_fmt",
                            "nv12",
                            "pipe:1",
                        ])
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn()
                    else {
                        continue;
                    };
                    let mut child = crate::util::Watched::new(spawned);
                    if let Some(mut stdout) = child.child.stdout.take() {
                        let mut y = vec![0u8; y_len];
                        let mut uv = vec![0u8; uv_len];
                        if stdout.read_exact(&mut y).is_ok() && stdout.read_exact(&mut uv).is_ok() {
                            out.lock().push((
                                idx,
                                Frame {
                                    pts: Time {
                                        value: (t_s * 1000.0).round() as i64,
                                        scale: 1000,
                                    },
                                    w,
                                    h,
                                    y,
                                    uv,
                                },
                            ));
                        }
                    }
                    let _ = child.wait();
                });
            });
        }
    });

    if is_cancelled(cancel) {
        return Err("cancelled".into());
    }
    let mut frames = out.into_inner();
    frames.sort_by_key(|(idx, _)| *idx);
    Ok(frames.into_iter().map(|(_, f)| f).collect())
}

/// Decode a small batch of sampled NV12 frames into memory (used only for <= 48 static math samples).
fn decode_nv12_sampled(
    path: &Path,
    w: usize,
    h: usize,
    sample_fps: f64,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<Frame>, String> {
    let mut frames = Vec::new();
    stream_nv12_sampled(path, w, h, sample_fps, cancel, |_, f, _| {
        frames.push(f);
        true
    })?;
    Ok(frames)
}

/// Tiny 32×18 strided luma probe used to skip duplicate OCR on still/frozen consecutive frames.
fn luma_probe(frame: &Frame) -> Vec<u8> {
    const PW: usize = 32;
    const PH: usize = 18;
    let mut out = Vec::with_capacity(PW * PH);
    for py in 0..PH {
        let y = (py * frame.h / PH).min(frame.h.saturating_sub(1));
        let row = y * frame.w;
        for px in 0..PW {
            let x = (px * frame.w / PW).min(frame.w.saturating_sub(1));
            out.push(frame.y.get(row + x).copied().unwrap_or(0));
        }
    }
    out
}

fn probe_mad(a: &[u8], b: &[u8]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return f32::INFINITY;
    }
    let sum: u32 = a
        .iter()
        .zip(b)
        .map(|(&x, &y)| u32::from(x.abs_diff(y)))
        .sum();
    sum as f32 / a.len() as f32
}

fn scan_box_dims(det_w: usize, det_h: usize, max_w: usize) -> (usize, usize) {
    if det_w <= max_w {
        return (det_w, det_h);
    }
    let sw = max_w & !1;
    let sh = ((det_h as f64 * sw as f64 / det_w as f64).round() as usize & !1).max(2);
    (sw, sh)
}

/// Convert an NV12 region `[x0..x1, y0..y1]` into BGRA so OCR sees colored marks (like a
/// solid red channel logo on a mid-gray wall) in full color instead of low-contrast grayscale.
fn nv12_crop_to_bgra(frame: &Frame, x0: usize, y0: usize, x1: usize, y1: usize) -> Vec<u8> {
    let (w, h) = (frame.w, frame.h);
    let has_uv = frame.uv.len() >= w * (h / 2);
    let mut bgra = Vec::with_capacity(x1.saturating_sub(x0) * y1.saturating_sub(y0) * 4);
    for y in y0..y1 {
        let y_row = y * w;
        let uv_row = (y / 2) * w;
        for x in x0..x1 {
            let yv = f32::from(frame.y.get(y_row + x).copied().unwrap_or(0));
            let (cb, cr) = if has_uv {
                let c = uv_row + (x / 2) * 2;
                (
                    f32::from(frame.uv.get(c).copied().unwrap_or(128)) - 128.0,
                    f32::from(frame.uv.get(c + 1).copied().unwrap_or(128)) - 128.0,
                )
            } else {
                (0.0, 0.0)
            };
            let r = (yv + 1.402 * cr).round().clamp(0.0, 255.0) as u8;
            let g = (yv - 0.344136 * cb - 0.714136 * cr)
                .round()
                .clamp(0.0, 255.0) as u8;
            let b = (yv + 1.772 * cb).round().clamp(0.0, 255.0) as u8;
            bgra.extend_from_slice(&[b, g, r, 255]);
        }
    }
    bgra
}

fn ocr_nv12_color(frame: &Frame) -> Result<Vec<TextBox>, String> {
    let bgra = nv12_crop_to_bgra(frame, 0, 0, frame.w, frame.h);
    ocr_bgra(&bgra, frame.w as u32, frame.h as u32)
}

#[derive(Default)]
struct DetectionOcr {
    #[cfg(target_os = "macos")]
    refusals: crate::mac_media::TextRefusals,
}

impl DetectionOcr {
    fn read(
        &self,
        result: Result<Vec<TextBox>, String>,
        _frame: bool,
    ) -> Result<Vec<TextBox>, String> {
        #[cfg(target_os = "macos")]
        return Ok(self.refusals.read(result, _frame).unwrap_or_default());
        #[cfg(not(target_os = "macos"))]
        return result;
    }
}

/// Crop `d.bbox` from a sharp sampled frame and verify whether a persistent corner-anchored
/// timed detection is actually a ticking camera/interrogation timestamp.
fn is_corner_camera_timestamp(
    d: &Detection,
    sharp: &Frame,
    duration: f64,
    det_frame: (usize, usize),
    ocr: &DetectionOcr,
) -> bool {
    if d.spans.is_empty() || !is_corner_hud_candidate(d.bbox, det_frame) {
        return false;
    }
    let covered: f64 = d.spans.iter().map(|s| (s.end - s.start).max(0.0)).sum();
    if duration > 0.0 && covered < duration * 0.45 {
        return false;
    }
    let (w, h) = (sharp.w, sharp.h);
    let pad = 8usize;
    let x0 = d.bbox.0.saturating_sub(pad);
    let y0 = d.bbox.1.saturating_sub(pad);
    let x1 = (d.bbox.2 + pad).min(w);
    let y1 = (d.bbox.3 + pad).min(h);
    let (cw, ch) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
    if cw < 8 || ch < 8 {
        return false;
    }
    let bgra = nv12_crop_to_bgra(sharp, x0, y0, x1, y1);
    let Ok(boxes) = ocr.read(ocr_bgra(&bgra, cw as u32, ch as u32), false) else {
        return false;
    };
    if boxes.is_empty() {
        return false;
    }
    let joined = boxes
        .iter()
        .map(|b| b.text.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    is_camera_stamp(&joined, d.bbox, det_frame)
        || boxes
            .iter()
            .any(|b| is_camera_stamp(&b.text, d.bbox, det_frame))
}

/// What the corner boxes of the timed scans say. The scans find boxes without reading them on
/// Linux (fast), so a camera's label in a corner ("CAM 3", on for one case of a compilation and
/// gone with it) came and went like a caption and was removed (#92, Dec 5, case 2 of czs45).
/// Corner boxes are read once per place and `CORNER_READ_SECONDS`, then the stamp check sees
/// their words as it does on a Mac (Vision reads every box).
#[derive(Default)]
struct CornerReads {
    /// (box rounded to 16 px, when read, what it said).
    seen: parking_lot::Mutex<Vec<(Rect4, f64, String)>>,
}

type Rect4 = (usize, usize, usize, usize);

/// Seconds a corner box's reading stands for the same place.
const CORNER_READ_SECONDS: f64 = 20.0;

impl CornerReads {
    fn name(&self, frame: &Frame, boxes: &mut [TextBox], w: usize, h: usize) {
        if cfg!(target_os = "macos") {
            return;
        }
        let t = frame.pts.seconds();
        for b in boxes.iter_mut() {
            let r = (b.x0, b.y0, b.x1, b.y1);
            if !b.text.is_empty() || !is_corner_hud_candidate(r, (w, h)) {
                continue;
            }
            let key = (r.0 / 16, r.1 / 16, r.2 / 16, r.3 / 16);
            let known = self
                .seen
                .lock()
                .iter()
                .find(|(k, at, _)| *k == key && (t - at).abs() < CORNER_READ_SECONDS)
                .map(|(_, _, text)| text.clone());
            let text = match known {
                Some(text) => text,
                None => {
                    let pad = 4;
                    let (x0, y0) = (r.0.saturating_sub(pad), r.1.saturating_sub(pad));
                    let (x1, y1) = ((r.2 + pad).min(frame.w), (r.3 + pad).min(frame.h));
                    if x1 <= x0 + 8 || y1 <= y0 + 8 {
                        continue;
                    }
                    let bgra = nv12_crop_to_bgra(frame, x0, y0, x1, y1);
                    let text = ocr_bgra(&bgra, (x1 - x0) as u32, (y1 - y0) as u32)
                        .map(|found| {
                            found
                                .iter()
                                .map(|f| f.text.trim())
                                .filter(|s| !s.is_empty())
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .unwrap_or_default();
                    let mut seen = self.seen.lock();
                    seen.retain(|(_, at, _)| (t - at).abs() < CORNER_READ_SECONDS * 4.0);
                    seen.push((key, t, text.clone()));
                    text
                }
            };
            b.text = text;
        }
    }
}

/// `frame` at `scan_w`×`scan_h` in colour, for the text finder. It was given the luma alone,
/// where a purple or magenta caption over a mid-toned scene is the scene's grey: such captions
/// were found in some frames and not others, short of their letters, and what was left was
/// pulled into the fill as a coloured smear (#92, Dec 5: czs45 1:43, 1:50, zegcy 1:00–1:20).
fn nv12_scaled_bgra(frame: &Frame, scan_w: usize, scan_h: usize) -> Vec<u8> {
    let (w, h) = (frame.w, frame.h);
    let has_uv = frame.uv.len() >= w * (h / 2);
    let mut bgra = Vec::with_capacity(scan_w * scan_h * 4);
    for sy in 0..scan_h {
        let fy = (sy * h / scan_h.max(1)).min(h.saturating_sub(1));
        for sx in 0..scan_w {
            let fx = (sx * w / scan_w.max(1)).min(w.saturating_sub(1));
            let yv = f32::from(frame.y.get(fy * w + fx).copied().unwrap_or(0));
            let (cb, cr) = if has_uv {
                let c = (fy / 2) * w + (fx & !1);
                (
                    f32::from(frame.uv.get(c).copied().unwrap_or(128)) - 128.0,
                    f32::from(frame.uv.get(c + 1).copied().unwrap_or(128)) - 128.0,
                )
            } else {
                (0.0, 0.0)
            };
            let r = (yv + 1.402 * cr).round().clamp(0.0, 255.0) as u8;
            let g = (yv - 0.344_136 * cb - 0.714_136 * cr)
                .round()
                .clamp(0.0, 255.0) as u8;
            let b = (yv + 1.772 * cb).round().clamp(0.0, 255.0) as u8;
            bgra.extend_from_slice(&[b, g, r, 255]);
        }
    }
    bgra
}

/// Text-box detection for timed subtitle scans (skips character recognition on Linux,
/// uses accurate Vision on macOS), mapped back to `frame`'s pixel coordinates.
fn ocr_nv12_boxes(frame: &Frame, scan_w: usize, scan_h: usize) -> Result<Vec<TextBox>, String> {
    let bgra = nv12_scaled_bgra(frame, scan_w, scan_h);
    let (fw, fh) = (frame.w as f32, frame.h as f32);
    let mut out = Vec::new();
    #[cfg(target_os = "macos")]
    {
        let raw = crate::mac_media::text(&bgra, scan_w as u32, scan_h as u32, true)?;
        for ([nx0, ny0, nx1, ny1], confidence, text) in raw {
            if confidence < 0.25 || text.trim().is_empty() {
                continue;
            }
            let x0 = (nx0.clamp(0.0, 1.0) * fw).floor() as usize;
            let y0 = (ny0.clamp(0.0, 1.0) * fh).floor() as usize;
            let x1 = (nx1.clamp(0.0, 1.0) * fw).ceil().min(fw) as usize;
            let y1 = (ny1.clamp(0.0, 1.0) * fh).ceil().min(fh) as usize;
            if x1 > x0 && y1 > y0 {
                out.push(TextBox {
                    text,
                    confidence,
                    x0,
                    y0,
                    x1,
                    y1,
                });
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let raw = crate::text_model::boxes(&bgra, scan_w as u32, scan_h as u32)?;
        for [nx0, ny0, nx1, ny1] in raw {
            let x0 = (nx0.clamp(0.0, 1.0) * fw).floor() as usize;
            let y0 = (ny0.clamp(0.0, 1.0) * fh).floor() as usize;
            let x1 = (nx1.clamp(0.0, 1.0) * fw).ceil().min(fw) as usize;
            let y1 = (ny1.clamp(0.0, 1.0) * fh).ceil().min(fh) as usize;
            if x1 > x0 && y1 > y0 {
                out.push(TextBox {
                    text: String::new(),
                    confidence: 1.0,
                    x0,
                    y0,
                    x1,
                    y1,
                });
            }
        }
    }
    Ok(out)
}

fn ocr_bgra(bgra: &[u8], w: u32, h: u32) -> Result<Vec<TextBox>, String> {
    #[cfg(target_os = "macos")]
    let raw = crate::mac_media::text(bgra, w, h, false)?;
    #[cfg(not(target_os = "macos"))]
    let raw = crate::text_model::text(bgra, w, h)?;

    let (fw, fh) = (f32::from(w as u16).max(w as f32), h as f32);
    let mut out = Vec::with_capacity(raw.len());
    for ([nx0, ny0, nx1, ny1], confidence, text) in raw {
        if confidence < 0.25 || text.trim().is_empty() {
            continue;
        }
        let x0 = (nx0.clamp(0.0, 1.0) * fw).floor() as usize;
        let y0 = (ny0.clamp(0.0, 1.0) * fh).floor() as usize;
        let x1 = (nx1.clamp(0.0, 1.0) * fw).ceil().min(fw) as usize;
        let y1 = (ny1.clamp(0.0, 1.0) * fh).ceil().min(fh) as usize;
        if x1 > x0 && y1 > y0 {
            out.push(TextBox {
                text,
                confidence,
                x0,
                y0,
                x1,
                y1,
            });
        }
    }
    Ok(out)
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
}

fn hash_hex<T: Hash>(val: &T) -> String {
    let mut h = DefaultHasher::new();
    val.hash(&mut h);
    format!("{:016x}", h.finish())
}

#[cfg(test)]
mod tests {
    /// A purple caption whose brightness is the scene's (#92): the text finder sees it only in
    /// colour.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_timed_scan_finds_a_caption_as_bright_as_the_scene_behind_it() {
        let (w, h) = (640usize, 360usize);
        let bytes = edit_render::text::bundled_font_bytes("GeistMono-SemiBold.ttf").unwrap();
        let font = fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default()).unwrap();
        // A grey scene with some texture, luma ~110; the caption purple at luma ~110.
        let mut f = Frame {
            w,
            h,
            y: (0..w * h).map(|i| 104 + ((i * 7919) % 13) as u8).collect(),
            uv: vec![128; w * h / 2],
            pts: Time { value: 0, scale: 1 },
        };
        let (x0, base) = (110usize, 300usize);
        let mut pen = x0 as f32;
        for ch in "IS THIS HOUSE OKAY".chars() {
            let (m, cov) = font.rasterize(ch, 30.0);
            let left = (pen + m.xmin as f32).round() as usize;
            let top = base - m.height - m.ymin.max(0) as usize;
            for gy in 0..m.height {
                for gx in 0..m.width {
                    let a = f32::from(cov[gy * m.width + gx]) / 255.0;
                    let (x, y) = (left + gx, top + gy);
                    if a <= 0.0 || x >= w || y >= h {
                        continue;
                    }
                    let c = (y / 2) * w + (x & !1);
                    f.uv[c] = (128.0 * (1.0 - a) + 196.0 * a) as u8;
                    f.uv[c + 1] = (128.0 * (1.0 - a) + 200.0 * a) as u8;
                }
            }
            pen += m.advance_width;
        }
        let covers = |boxes: &[TextBox]| {
            boxes
                .iter()
                .any(|b| b.x0 <= x0 + 20 && b.x1 >= pen as usize - 20 && b.y1 > 280 && b.y0 < 300)
        };
        let gray: Vec<u8> = f.y.iter().flat_map(|&v| [v, v, v, 255]).collect();
        let luma_only = crate::text_model::boxes(&gray, w as u32, h as u32).unwrap();
        assert!(
            luma_only.is_empty(),
            "the luma alone shows the caption: {luma_only:?}"
        );
        let found = super::ocr_nv12_boxes(&f, w, h).unwrap();
        assert!(covers(&found), "{found:?}");
    }

    use super::*;

    #[test]
    fn long_video_scan_cadence_keeps_one_fps_on_two_hour_episodes() {
        // Short 30 s clip -> 2 fps (60 scans).
        let (fps30, n30) = scan_cadence(30.0, 30.0);
        assert!((fps30 - 2.0).abs() < 0.05 && n30 == 60);
        // 4 min clip -> 2 fps (~480 scans).
        let (fps240, n240) = scan_cadence(240.0, 30.0);
        assert!((fps240 - 2.0).abs() < 0.05 && n240 == 480);
        // 2-hour (7200 s) episode -> 1 fps (7200 scans, never starved to 1 frame / 10 s).
        let (fps2h, n2h) = scan_cadence(7200.0, 30.0);
        assert!((fps2h - 1.0).abs() < 0.05 && n2h == 7200);
    }

    #[test]
    fn cpu_device_picks_sw_x265_by_default() {
        let enc = pick_encoder(None, ComputeDevice::Cpu).unwrap();
        assert_eq!(enc.profile_name(), "sw-x265");
    }

    #[test]
    fn a_sparse_hevc_copy_identifies_the_end_of_picture_without_guessing_from_duration() {
        let dir = std::env::temp_dir().join(format!("edit-clean-sparse-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("original.mp4");
        small_clip(&input);
        let mut ask = request(&input, &dir.join("chunks"), "clean.mp4", 0.4, None);
        ask.used = Some(vec![[11.0, 12.0]]);
        ask.sparse = true;
        let out = clean_video(&ask, None, |_| {}).unwrap();
        assert_eq!(
            out.pictured,
            Some(vec![PicturedStretch {
                after_filler: Some(8.0),
                before_filler: None,
            }])
        );
        assert_eq!(crate::chunks::frames_indexed(&out.output).unwrap(), 120);
        for (at, black) in [(0.0, true), (7.9, true), (8.0, false), (11.9, false)] {
            let frame = crate::util::ffmpeg_command()
                .args(["-v", "error", "-ss", &at.to_string(), "-i"])
                .arg(&out.output)
                .args([
                    "-frames:v",
                    "1",
                    "-vf",
                    "scale=16:8,format=gray",
                    "-f",
                    "rawvideo",
                    "-threads",
                    "1",
                    "-",
                ])
                .output()
                .unwrap();
            assert!(frame.status.success());
            assert_eq!(frame.stdout.len(), 128);
            assert_eq!(frame.stdout.iter().all(|&v| v < 20), black, "at {at}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A 12 s 128x72 clip at 10 fps: three 4 s chunks.
    fn small_clip(path: &Path) {
        let made = crate::util::ffmpeg_command()
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("testsrc=size=128x72:rate=10:duration=12")
            .args(["-c:v", "libx264", "-pix_fmt", "yuv420p"])
            .arg(path)
            .status()
            .unwrap();
        assert!(made.success());
    }

    fn request(
        input: &Path,
        work: &Path,
        out: &str,
        x1: f64,
        source_id: Option<&str>,
    ) -> CleanRequest {
        CleanRequest {
            input: input.to_path_buf(),
            output: work.parent().unwrap().join(out),
            work_dir: work.to_path_buf(),
            detections: Some(Vec::new()),
            options: RemoveOptions {
                method: edit_clean::Method::Smooth,
                custom_regions: vec![edit_clean::CustomRegion {
                    bbox: [0.1, 0.7, x1, 0.9],
                    start: None,
                    end: None,
                    method: Some(edit_clean::Method::Smooth),
                    id: None,
                    subs: false,
                    track: false,
                }],
                threads: 1,
                device: ComputeDevice::Cpu,
                ..RemoveOptions::default()
            },
            chunk_seconds: Some(4.0),
            encoder: Some(EncoderProfile::SwX264),
            used: None,
            sparse: false,
            source_id: source_id.map(str::to_owned),
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn one_refused_vision_read_does_not_stop_a_clean() {
        let dir = std::env::temp_dir().join(format!("edit-clean-vision-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("vision-refusal.mp4");
        small_clip(&input);
        let mut req = request(&input, &dir.join("work"), "clean.mp4", 0.35, None);
        req.detections = None;

        let scans = AtomicUsize::new(0);
        let refusal = "Vision couldn't look for text: injected refusal";
        let clean = clean_video_inner(
            &req,
            None,
            |_| {},
            |frame, w, h| {
                if scans.fetch_add(1, Ordering::Relaxed) == 0 {
                    return Err(refusal.to_owned());
                }
                ocr_nv12_boxes(frame, w, h)
            },
        );
        clean.unwrap();
        let total = scans.load(Ordering::Relaxed);
        assert!(total > 2);
        assert!(req.output.is_file());

        let mut job = VisionRefusals::default();
        let mut detect = |refused| {
            scans.store(0, Ordering::Relaxed);
            detect_video_inner(
                &input,
                None,
                |_| {},
                |_, _, _| {
                    if scans.fetch_add(1, Ordering::Relaxed) < refused {
                        return Err(refusal.into());
                    }
                    Ok(Vec::new())
                },
                Some(&mut job),
            )
        };
        detect(total / 2).unwrap();
        let failed = detect(total / 2 + 1).unwrap_err();
        assert!(failed.contains(refusal), "{failed}");
        assert!(
            failed.contains(&format!("{} of {total} sampled frames", total / 2 + 1)),
            "{failed}"
        );
        let summary = job.report.message("clean test job").unwrap();
        assert!(
            summary.contains(&format!(
                "{} of {} sampled frames",
                2 * (total / 2) + 1,
                total * 2
            )),
            "{summary}"
        );
        job.warn("clean test job");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The finished chunks in `work`.
    fn chunks_in(work: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(work)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("chunk-") && n.ends_with(".mp4"))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_clean_master_plays_every_frame_of_both_kinds_of_chunk() {
        let dir = unique_tmp_path(&std::env::temp_dir().join("edit-clean-master"), "test");
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("source.mp4");
        assert!(crate::util::ffmpeg_command()
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=128x72:r=60:d=9"
            ])
            .args([
                "-f",
                "lavfi",
                "-i",
                "sine=d=8.8",
                "-vf",
                "setsar=4/3,setparams=colorspace=bt709:color_trc=bt709:color_primaries=bt709",
                "-c:v",
                "libx264",
                "-colorspace",
                "bt709",
                "-color_trc",
                "bt709",
                "-color_primaries",
                "bt709",
                "-c:a",
                "aac"
            ])
            .arg(&input)
            .status()
            .unwrap()
            .success());
        let work = dir.join("work");
        let mut req = request(&input, &work, "master.mp4", 0.5, None);
        req.options.custom_regions[0].end = Some(2.);
        let clean = clean_video(&req, None, |_| {}).unwrap();
        assert_eq!((clean.chunks_cleaned, clean.chunks_copied), (1, 2));
        assert_eq!((clean.width, clean.height, clean.fps), (128, 72, 60.));

        let file = std::fs::read(&clean.output).unwrap();
        assert!(file.windows(4).any(|part| part == b"hvc1"));
        let info = crate::probe::info(&clean.output).unwrap();
        assert!(info
            .streams
            .iter()
            .any(|one| one.codec.as_deref() == Some("aac")));
        let frames = |path: &Path| -> Vec<String> {
            let out = crate::util::ffmpeg_command()
                .args(["-v", "error", "-xerror", "-i"])
                .arg(path)
                .args([
                    "-map",
                    "0:v:0",
                    "-fps_mode",
                    "passthrough",
                    "-f",
                    "framemd5",
                    "-",
                ])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|line| !line.starts_with('#'))
                .filter_map(|line| {
                    line.rsplit_once(',')
                        .map(|(_, hash)| hash.trim().to_owned())
                })
                .collect()
        };
        let pieces = chunks_in(&work)
            .iter()
            .flat_map(|name| {
                let path = work.join(name);
                let picture = crate::probe::info(&path)
                    .unwrap()
                    .streams
                    .into_iter()
                    .find(|stream| stream.kind == crate::probe::Kind::Video)
                    .unwrap();
                assert_eq!(picture.color_space.as_deref(), Some("bt709"), "{name}");
                assert_eq!(picture.color_transfer.as_deref(), Some("bt709"), "{name}");
                assert_eq!(picture.color_primaries.as_deref(), Some("bt709"), "{name}");
                let sar = picture.sar.unwrap();
                assert_eq!((sar.num, sar.den), (4, 3), "{name}");
                frames(&path)
            })
            .collect::<Vec<_>>();
        let joined = frames(&clean.output);
        assert_eq!(joined.len(), 540);
        assert_eq!(joined, pieces);

        #[cfg(target_os = "macos")]
        {
            use crate::mac_media::{Order, Reader};
            let mut reader = Reader::open(&clean.output, 128, 72).unwrap();
            let mut pixels = vec![0; 128 * 72 * 4];
            for at in [0., 4., 8., 4. - 1. / 60.] {
                assert!(reader.frame(at, &mut pixels, Order::Bgra, false).unwrap());
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    // #72: a clean cut off part-way (a restart, an update) keeps the chunks it finished, and the
    // same clean run again reuses them, also from a copy of the source fetched again (another
    // modification time) when the source is named by what it is. Other options or another removal
    // code version never reuse them.
    #[test]
    fn a_clean_cut_off_reuses_its_finished_chunks_and_only_valid_ones() {
        let dir = std::env::temp_dir().join(format!("edit-clean-resume-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("source.mp4");
        small_clip(&input);
        let work = dir.join("chunks");
        let id = Some("sha256:abc");

        // Cut off once its first chunk is made.
        let cancel = AtomicBool::new(false);
        let cut = clean_video(
            &request(&input, &work, "a.mp4", 0.5, id),
            Some(&cancel),
            |p| {
                if p.chunks_done >= 1 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
        );
        assert_eq!(cut.unwrap_err(), "cancelled");
        let kept = chunks_in(&work);
        assert_eq!(kept.len(), 1, "{kept:?}");
        let prefix = format!("chunk-v{}-", edit_clean::remove::plan::CHUNK_VERSION);
        assert!(kept[0].starts_with(&prefix), "{kept:?}");

        // A chunk an older removal code made, and one from before chunk names said their version.
        std::fs::write(work.join("chunk-v1-0000-0123456789abcdef.mp4"), b"old").unwrap();
        std::fs::write(work.join("chunk-0001-0123456789abcdef.mp4"), b"old").unwrap();

        // The source fetched again: another file, another modification time, the same footage.
        let again = dir.join("fetched-again.mp4");
        std::fs::copy(&input, &again).unwrap();
        let resumed = clean_video(&request(&again, &work, "b.mp4", 0.5, id), None, |_| {}).unwrap();
        assert_eq!((resumed.chunks_reused, resumed.chunks_cleaned), (1, 2));
        assert!(chunks_in(&work).iter().all(|n| n.starts_with(&prefix)));
        assert_eq!(chunks_in(&work).len(), 3);

        // Run again as it is: every chunk reused.
        let same = clean_video(&request(&again, &work, "c.mp4", 0.5, id), None, |_| {}).unwrap();
        assert_eq!((same.chunks_reused, same.chunks_cleaned), (3, 0));

        // Another box: nothing reused.
        let other = clean_video(&request(&again, &work, "d.mp4", 0.6, id), None, |_| {}).unwrap();
        assert_eq!((other.chunks_reused, other.chunks_cleaned), (0, 3));

        // Named by the file alone (no source id), a copy is another source: nothing reused.
        let unnamed =
            clean_video(&request(&input, &work, "e.mp4", 0.6, None), None, |_| {}).unwrap();
        assert_eq!(unnamed.chunks_reused, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A GPU with two encoder sessions free (Dec 4: effect renders held the rest): eight workers
    /// settle to two and every chunk is made, where the first refusal used to end the clean (#75).
    #[test]
    fn chunks_whose_encoder_is_refused_go_again_with_fewer_at_once() {
        let open = AtomicUsize::new(0);
        let made = parking_lot::Mutex::new(Vec::new());
        let refused = AtomicUsize::new(0);
        let backoff = [Duration::from_millis(5); 5];
        run_chunks(40, 8, None, &backoff, |pos| {
            let now = open.fetch_add(1, Ordering::SeqCst) + 1;
            std::thread::sleep(Duration::from_millis(3));
            open.fetch_sub(1, Ordering::SeqCst);
            if now > 2 {
                refused.fetch_add(1, Ordering::SeqCst);
                return Err("ffmpeg encode failed for chunk frames 0..10: OpenEncodeSessionEx failed: incompatible client key (21) (write nv12 frame to encoder: Broken pipe (os error 32))".into());
            }
            made.lock().push(pos);
            Ok(())
        })
        .unwrap();
        let mut made = made.into_inner();
        made.sort_unstable();
        assert_eq!(made, (0..40).collect::<Vec<_>>());
        assert!(refused.load(Ordering::SeqCst) > 0);
    }

    /// An encoder that never opens: tried once more per wait, then the clean fails saying so.
    #[test]
    fn an_encoder_that_never_opens_fails_after_its_tries() {
        let tries = AtomicUsize::new(0);
        let backoff = [Duration::from_millis(1); 3];
        let err = run_chunks(4, 2, None, &backoff, |pos| {
            if pos == 2 {
                tries.fetch_add(1, Ordering::SeqCst);
                return Err("untouched chunk encode failed: No capable devices found".into());
            }
            Ok(())
        })
        .unwrap_err();
        assert_eq!(tries.load(Ordering::SeqCst), 4);
        assert!(
            err.contains("No capable devices found") && err.contains("tried 4 times"),
            "{err}"
        );
    }

    /// Anything but the encoder (a decode, a full disk) ends the run at once, as before.
    #[test]
    fn other_failures_are_not_tried_again() {
        let tries = AtomicUsize::new(0);
        let backoff = [Duration::from_millis(1); 5];
        let err = run_chunks(3, 1, None, &backoff, |_| {
            tries.fetch_add(1, Ordering::SeqCst);
            Err("ffmpeg encode failed for chunk frames 0..10: No space left on device".into())
        })
        .unwrap_err();
        assert_eq!(tries.load(Ordering::SeqCst), 1);
        assert!(!err.contains("tried"), "{err}");
        let err = run_chunks(3, 1, None, &backoff, |_| {
            Err("ffmpeg decode failed for chunk frames 0..10".into())
        })
        .unwrap_err();
        assert!(err.starts_with("ffmpeg decode failed"), "{err}");
    }

    /// #80: active-time samples are spread over the track itself, however short it is in the video.
    #[test]
    fn active_span_samples_cover_a_short_track_evenly() {
        let spans = vec![
            edit_clean::Span {
                start: 10.0,
                end: 12.0,
                bbox: (0, 0, 10, 10),
            },
            edit_clean::Span {
                start: 50.0,
                end: 53.0,
                bbox: (0, 0, 10, 10),
            },
        ];
        let times = active_span_sample_times(&spans, 10);
        assert_eq!(times.len(), 10);
        assert!(times
            .iter()
            .all(|&t| (10.0..12.0).contains(&t) || (50.0..53.0).contains(&t)));
        assert_eq!(times.iter().filter(|&&t| t < 20.0).count(), 4);
        assert_eq!(times.iter().filter(|&&t| t > 20.0).count(), 6);
    }
}
