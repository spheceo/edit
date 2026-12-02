//! Video overlay, subtitle, and watermark detection and chunked removal driven
//! by `edit-clean` and Edit's bundled FFmpeg, Vision/PaddleOCR, and hardware encoders.
//!
//! Works identically for standalone CLI files (`edit clean detect|remove`) and
//! Edit project footage (server + in-app agent MCP tools):
//! - Detection samples frames across the video, runs Apple Vision (macOS) or
//!   bundled PaddleOCR (Linux), and finds static watermarks/logos plus timed
//!   subtitles/banners.
//! - Removal splits the video into short cached chunks (default 15 s), hashing
//!   each chunk by ONLY the detections and plan overrides overlapping that chunk.
//!   Tweaking `0:48-0:55` (e.g. `--range subs1@0:48-0:55=smooth`, `=keep`, or a
//!   custom box) re-renders only that single chunk (~1–2 s) and stream-copy joins
//!   every other cached chunk without re-encoding.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use edit_clean::{
    detect_text_with_options, detect_with_ignored, load_model_for_plan, Detection, Frame,
    FramePipeline, Gray, Inpainter, PipelineStats, RemoveOptions, RemovePlan, Remover, TextBox,
    Time,
};
use serde::{Deserialize, Serialize};

/// Default chunk length in seconds for cached incremental cleaning on long videos.
pub const DEFAULT_CHUNK_SECONDS: f64 = 15.0;
/// Maximum width used while sampling frames for static overlay detection & OCR.
const DETECT_MAX_WIDTH: u32 = 960;
/// Maximum width used for fast per-frame timed subtitle box detection (`text_model::boxes`).
const SCAN_BOX_MAX_WIDTH: usize = 768;
/// Target sample frames for static watermark/logo detection.
const STATIC_SAMPLES: usize = 48;
/// Target scan rate (frames per second) for timed subtitle detection (capped at `MAX_TEXT_SCANS`).
/// 2 fps locks subtitle start/end within ±0.25 s and catches brisk 1 s lines without bridging pauses.
const TEXT_SCAN_FPS: f64 = 2.0;
const MAX_TEXT_SCANS: usize = 720;
/// Temporal pre-roll / post-roll frames decoded around each chunk so 7-frame inpainting and
/// 5-frame temporal smooth fills are seamless across chunk joins.
const CHUNK_PAD_FRAMES: usize = 6;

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
    /// Removal options (`method`, `only`, `keep`, `overrides`, `range_overrides`, `custom_regions`, `smooth`, `model`, `threads`).
    pub options: RemoveOptions,
    /// Optional chunk length in seconds (defaults to [`DEFAULT_CHUNK_SECONDS`]).
    pub chunk_seconds: Option<f64>,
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
}

/// Detect static logos/watermarks and timed subtitles/text in `path`.
pub fn detect_video(
    path: &Path,
    cancel: Option<&AtomicBool>,
    progress: impl Fn(f64) + Sync,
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

    // 1. Sample evenly-spaced NV12 frames across the video for static overlay + text detection.
    let target_scans = ((duration * TEXT_SCAN_FPS).ceil() as usize).clamp(8, MAX_TEXT_SCANS);
    let scan_fps = (target_scans as f64 / duration).min(fps).max(0.05);
    progress(0.05);

    let frames = decode_nv12_sampled(path, det_w as usize, det_h as usize, scan_fps, cancel)?;
    if frames.is_empty() {
        return Err(format!(
            "could not decode any frames from {}",
            path.display()
        ));
    }
    progress(0.25);

    // Subset of frames for static watermark/logo analysis (median + persistent edges).
    let static_step = (frames.len() / STATIC_SAMPLES).max(1);
    let static_frames: Vec<Frame> = frames
        .iter()
        .step_by(static_step)
        .take(STATIC_SAMPLES)
        .cloned()
        .collect();

    let (mut found, ignored) = detect_with_ignored(&static_frames, |gray| {
        ocr_gray(gray).map_err(|e| -> edit_clean::Error { e.into() })
    })
    .map_err(|e| e.to_string())?;
    progress(0.40);

    // 2. Run fast box-only text detection in parallel across scanned frames for timed subtitles.
    //    `detect_text_with_options` only needs boxes, so skipping character recognition + running
    //    parallel workers cuts detection from >2 min down to a few seconds.
    let (scan_w, scan_h) = scan_box_dims(det_w as usize, det_h as usize);
    #[cfg(not(target_os = "macos"))]
    crate::text_model::warm_finder(scan_w as u32, scan_h as u32)?;

    let total = frames.len().max(1);
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    let scan_workers = (cores / 2).clamp(2, 8).min(total);
    let next_scan = AtomicUsize::new(0);
    let done_scan = AtomicUsize::new(0);
    let scan_results: parking_lot::Mutex<Vec<(usize, f64, Vec<TextBox>)>> =
        parking_lot::Mutex::new(Vec::with_capacity(frames.len()));
    let scan_err: parking_lot::Mutex<Option<String>> = parking_lot::Mutex::new(None);

    std::thread::scope(|scope| {
        for _ in 0..scan_workers {
            let frames = &frames;
            let next_scan = &next_scan;
            let done_scan = &done_scan;
            let scan_results = &scan_results;
            let scan_err = &scan_err;
            let progress = &progress;
            scope.spawn(move || loop {
                if is_cancelled(cancel) || scan_err.lock().is_some() {
                    break;
                }
                let i = next_scan.fetch_add(1, Ordering::Relaxed);
                let Some(frame) = frames.get(i) else {
                    break;
                };
                match ocr_nv12_boxes(frame, scan_w, scan_h) {
                    Ok(boxes) => {
                        scan_results.lock().push((i, frame.pts.seconds(), boxes));
                        let d = done_scan.fetch_add(1, Ordering::Relaxed) + 1;
                        progress(0.40 + 0.55 * (d as f64 / total as f64));
                    }
                    Err(err) => {
                        let mut guard = scan_err.lock();
                        if guard.is_none() {
                            *guard = Some(err);
                        }
                        break;
                    }
                }
            });
        }
    });

    if let Some(err) = scan_err.into_inner() {
        return Err(err);
    }
    if is_cancelled(cancel) {
        return Err("cancelled".into());
    }

    let mut ordered_scans = scan_results.into_inner();
    ordered_scans.sort_by_key(|(i, _, _)| *i);
    let scans: Vec<(f64, Vec<TextBox>)> = ordered_scans
        .into_iter()
        .map(|(_, t, boxes)| (t, boxes))
        .collect();

    let step = 1.0 / scan_fps;
    let timed = detect_text_with_options(
        &scans,
        step,
        duration,
        (det_w as usize, det_h as usize),
        &found,
        &ignored,
    );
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

/// Clean overlays/subtitles from `req.input` into `req.output` using per-chunk caching.
pub fn clean_video(
    req: &CleanRequest,
    cancel: Option<&AtomicBool>,
    progress: impl Fn(f64) + Sync,
) -> Result<CleanOutput, String> {
    let info = crate::media::probe(&req.input)?;
    let (src_w, src_h) = ((info.width & !1).max(2), (info.height & !1).max(2));
    let fps = if info.fps > 0.1 { info.fps } else { 30.0 };
    let duration = info.duration.max(0.0);
    if duration <= 0.0 {
        return Err(format!("{} has zero duration", req.input.display()));
    }

    let detections = match &req.detections {
        Some(d) => d.clone(),
        None => detect_video(&req.input, cancel, |p| progress(p * 0.25))?.detections,
    };
    let base_progress = if req.detections.is_some() { 0.0 } else { 0.25 };

    let (selected, plan) = req
        .options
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

    // Sample frames only if pure-math static/subtitle removal may run.
    let need_samples = plan.may_use(edit_clean::Method::Math)
        && selected
            .iter()
            .any(|d| !d.pixels.is_empty() || !d.spans.is_empty());
    let sample_frames = if need_samples {
        let s_fps = (STATIC_SAMPLES as f64 / duration).min(fps).max(0.05);
        decode_nv12_sampled(&req.input, src_w as usize, src_h as usize, s_fps, cancel)?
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

    // Deterministic chunk length: shorter on short clips so multi-core workers stay busy,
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
    let source_key = crate::media::media_key(&req.input);
    let enc_profile = pick_encoder();

    // Respect GPU concurrent encoder limits (consumer NVENC supports 8 sessions).
    let max_auto_workers = match enc_profile {
        ChunkEncoder::Nvenc => 8,
        ChunkEncoder::VideoToolbox | ChunkEncoder::Libx264 => 10,
    };
    let workers = if req.options.threads > 0 {
        req.options.threads
    } else {
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        (cores * 3 / 4).clamp(2, max_auto_workers)
    }
    .min(chunks_total.max(1));

    let done_count = AtomicUsize::new(0);
    let reused_count = AtomicUsize::new(0);
    let cleaned_count = AtomicUsize::new(0);
    let copied_count = AtomicUsize::new(0);

    let next_idx = AtomicUsize::new(0);
    let results: parking_lot::Mutex<Vec<(usize, PathBuf, PipelineStats)>> =
        parking_lot::Mutex::new(Vec::with_capacity(chunks_total));
    let first_err: parking_lot::Mutex<Option<String>> = parking_lot::Mutex::new(None);

    std::thread::scope(|scope| {
        for _ in 0..workers {
            let chunks = &chunks;
            let selected = &selected;
            let plan = &plan;
            let sample_frames = Arc::clone(&sample_frames);
            let math_statics = &math_statics;
            let inpainter = inpainter.clone();
            let source_key = &source_key;
            let model_key = &model_key;
            let next_idx = &next_idx;
            let results = &results;
            let first_err = &first_err;
            let done_count = &done_count;
            let reused_count = &reused_count;
            let cleaned_count = &cleaned_count;
            let copied_count = &copied_count;
            let progress = &progress;

            scope.spawn(move || loop {
                if is_cancelled(cancel) || first_err.lock().is_some() {
                    break;
                }
                let pos = next_idx.fetch_add(1, Ordering::Relaxed);
                let Some(&(ci, f_start, f_end)) = chunks.get(pos) else {
                    break;
                };
                let c_start = f_start as f64 / fps;
                let c_end = f_end as f64 / fps;
                let chunk_fp = plan.chunk_fingerprint(selected, req.options.smooth, c_start, c_end);
                let has_work = plan.chunk_has_work(selected, c_start, c_end);
                let key = hash_hex(&(
                    "clean-v3",
                    source_key,
                    ci,
                    f_start,
                    f_end,
                    src_w,
                    src_h,
                    enc_profile.tag(),
                    has_work,
                    if has_work { &chunk_fp } else { "" },
                    if has_work { model_key } else { "" },
                ));
                let chunk_path = req.work_dir.join(format!("chunk-{ci:04}-{key}.mp4"));

                let res = if chunk_path.is_file() {
                    reused_count.fetch_add(1, Ordering::Relaxed);
                    Ok(PipelineStats::default())
                } else if !has_work {
                    let r = encode_untouched_chunk(
                        &req.input,
                        &chunk_path,
                        f_start,
                        f_end - f_start,
                        src_w,
                        src_h,
                        fps,
                        enc_profile,
                    );
                    if r.is_ok() {
                        copied_count.fetch_add(1, Ordering::Relaxed);
                    }
                    r.map(|()| PipelineStats::default())
                } else {
                    let r = clean_chunk(
                        &req.input,
                        &chunk_path,
                        f_start,
                        f_end,
                        total_frames,
                        (src_w as usize, src_h as usize),
                        fps,
                        &sample_frames,
                        math_statics,
                        selected,
                        plan,
                        req.options.smooth,
                        inpainter.clone(),
                        enc_profile,
                        cancel,
                    );
                    if r.is_ok() {
                        cleaned_count.fetch_add(1, Ordering::Relaxed);
                    }
                    r
                };

                match res {
                    Ok(st) => {
                        results.lock().push((ci, chunk_path, st));
                        let done = done_count.fetch_add(1, Ordering::Relaxed) + 1;
                        let frac = done as f64 / chunks_total.max(1) as f64;
                        progress(base_progress + (0.95 - base_progress) * frac);
                    }
                    Err(err) => {
                        let mut guard = first_err.lock();
                        if guard.is_none() {
                            *guard = Some(err);
                        }
                        break;
                    }
                }
            });
        }
    });

    if let Some(err) = first_err.into_inner() {
        return Err(err);
    }
    if is_cancelled(cancel) {
        return Err("cancelled".into());
    }

    let mut ordered = results.into_inner();
    ordered.sort_by_key(|(ci, _, _)| *ci);
    let mut total_stats = PipelineStats::default();
    let mut chunk_files = Vec::with_capacity(ordered.len());
    for (_, path, st) in ordered {
        total_stats.math += st.math;
        total_stats.texture += st.texture;
        total_stats.smooth += st.smooth;
        total_stats.inpaint += st.inpaint;
        total_stats.kept += st.kept;
        chunk_files.push(path);
    }

    concat_chunks_with_audio(&chunk_files, &req.input, &req.output, &req.work_dir)?;
    prune_stale_chunks(&req.work_dir, &chunk_files);
    progress(1.0);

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
    fps: f64,
    sample_frames: &[Frame],
    math_statics: &[Option<Arc<Remover>>],
    selected: &[Detection],
    plan: &RemovePlan,
    smooth_opts: edit_clean::SmoothOptions,
    inpainter: Option<Arc<Inpainter>>,
    enc_profile: ChunkEncoder,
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
    .map_err(|e| e.to_string())?;

    let target_frames = f_end.saturating_sub(f_start).max(1);
    let pre_frames = f_start.min(CHUNK_PAD_FRAMES);
    let post_frames = total_frames.saturating_sub(f_end).min(CHUNK_PAD_FRAMES);
    let dec_start_frame = f_start - pre_frames;
    let dec_frames = target_frames + pre_frames + post_frames;
    let dec_start_s = dec_start_frame as f64 / fps;

    let mut dec = crate::util::ffmpeg_command();
    dec.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-ss",
        &format!("{dec_start_s:.6}"),
        "-i",
    ])
    .arg(input)
    .args([
        "-map",
        "0:v:0",
        "-vf",
        &format!("fps={fps:.6},scale={w}:{h}"),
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

    let mut dec_child = dec
        .spawn()
        .map_err(|e| format!("failed to spawn ffmpeg decoder: {e}"))?;
    let Some(mut dec_out) = dec_child.stdout.take() else {
        return Err("ffmpeg decoder had no stdout".into());
    };

    let tmp_path = chunk_path.with_extension("mp4.tmp");
    let mut enc = build_chunk_encoder_cmd(&tmp_path, w as u32, h as u32, fps, enc_profile);
    let mut enc_child = enc
        .spawn()
        .map_err(|e| format!("failed to spawn ffmpeg encoder: {e}"))?;
    let Some(mut enc_in) = enc_child.stdin.take() else {
        let _ = dec_child.kill();
        let _ = dec_child.wait();
        return Err("ffmpeg encoder had no stdin".into());
    };

    let y_len = w * h;
    let uv_len = w * h / 2;
    let mut y_buf = vec![0u8; y_len];
    let mut uv_buf = vec![0u8; uv_len];
    let timescale = 1000i32;
    let mut dec_idx = 0usize;
    let mut emitted_idx = 0usize;
    let mut written = 0usize;

    while dec_out.read_exact(&mut y_buf).is_ok() && dec_out.read_exact(&mut uv_buf).is_ok() {
        if is_cancelled(cancel) {
            let _ = dec_child.kill();
            let _ = enc_child.kill();
            let _ = dec_child.wait();
            let _ = enc_child.wait();
            let _ = std::fs::remove_file(&tmp_path);
            return Err("cancelled".into());
        }
        let t_s = (dec_start_frame + dec_idx) as f64 / fps;
        let frame = Frame {
            pts: Time {
                value: (t_s * f64::from(timescale)).round() as i64,
                scale: timescale,
            },
            w,
            h,
            y: y_buf.clone(),
            uv: uv_buf.clone(),
        };
        if let Some(clean) = pipeline.push(frame) {
            if emitted_idx >= pre_frames && written < target_frames {
                write_nv12(&mut enc_in, &clean)?;
                written += 1;
            }
            emitted_idx += 1;
        }
        dec_idx += 1;
    }

    for clean in pipeline.flush() {
        if emitted_idx >= pre_frames && written < target_frames {
            write_nv12(&mut enc_in, &clean)?;
            written += 1;
        }
        emitted_idx += 1;
    }
    drop(enc_in);

    let dec_status = dec_child.wait().map_err(|e| format!("decoder wait: {e}"))?;
    let enc_out = enc_child
        .wait_with_output()
        .map_err(|e| format!("encoder wait: {e}"))?;
    if !dec_status.success() {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!(
            "ffmpeg decode failed for chunk frames {f_start}..{f_end}"
        ));
    }
    if !enc_out.status.success() {
        let _ = std::fs::remove_file(&tmp_path);
        let msg = String::from_utf8_lossy(&enc_out.stderr);
        return Err(format!(
            "ffmpeg encode failed for chunk frames {f_start}..{f_end}: {}",
            msg.trim()
        ));
    }
    std::fs::rename(&tmp_path, chunk_path)
        .map_err(|e| format!("rename chunk {}: {e}", chunk_path.display()))?;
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
    fps: f64,
    enc_profile: ChunkEncoder,
) -> Result<(), String> {
    let tmp_path = chunk_path.with_extension("mp4.tmp");
    let c_start = f_start as f64 / fps;
    let mut cmd = crate::util::ffmpeg_command();
    cmd.args([
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-ss",
        &format!("{c_start:.6}"),
        "-i",
    ])
    .arg(input)
    .args([
        "-map",
        "0:v:0",
        "-an",
        "-vf",
        &format!("fps={fps:.6},scale={w}:{h}"),
        "-frames:v",
        &target_frames.max(1).to_string(),
    ]);
    enc_profile.push_codec_args(&mut cmd);
    cmd.args([
        "-pix_fmt",
        "yuv420p",
        "-video_track_timescale",
        "90000",
        "-f",
        "mp4",
    ])
    .arg(&tmp_path)
    .stdin(Stdio::null());

    let out = cmd
        .output()
        .map_err(|e| format!("untouched chunk encode failed: {e}"))?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!(
            "untouched chunk encode failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    std::fs::rename(&tmp_path, chunk_path)
        .map_err(|e| format!("rename chunk {}: {e}", chunk_path.display()))?;
    Ok(())
}

/// Remove superseded `chunk-*.mp4` files from `work_dir` while preserving the active run's chunks
/// for instant re-clean tweaks.
fn prune_stale_chunks(work_dir: &Path, keep: &[PathBuf]) {
    let kept: std::collections::HashSet<&std::ffi::OsStr> =
        keep.iter().filter_map(|p| p.file_name()).collect();
    let Ok(entries) = std::fs::read_dir(work_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if s.starts_with("chunk-")
            && (s.ends_with(".mp4") || s.ends_with(".mp4.tmp"))
            && !kept.contains(name.as_os_str())
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Stream-copy concat all chunks and mux back the original audio track untouched.
fn concat_chunks_with_audio(
    chunks: &[PathBuf],
    original: &Path,
    output: &Path,
    work_dir: &Path,
) -> Result<(), String> {
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create output dir {}: {e}", parent.display()))?;
        }
    }
    let list_path = work_dir.join("concat-list.txt");
    let mut list = String::new();
    for p in chunks {
        let escaped = p.to_string_lossy().replace('\'', "'\\''");
        list.push_str(&format!("file '{escaped}'\n"));
    }
    std::fs::write(&list_path, &list).map_err(|e| format!("write concat list: {e}"))?;

    let tmp_out = output.with_extension("clean.tmp.mp4");
    let out = crate::util::ffmpeg_command()
        .args([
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
        .arg(&list_path)
        .arg("-i")
        .arg(original)
        .args([
            "-map",
            "0:v:0",
            "-map",
            "1:a?",
            "-c:v",
            "copy",
            "-c:a",
            "copy",
            "-shortest",
            "-movflags",
            "+faststart",
        ])
        .arg(&tmp_out)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("concat chunks failed: {e}"))?;
    let _ = std::fs::remove_file(&list_path);
    if !out.status.success() {
        let _ = std::fs::remove_file(&tmp_out);
        return Err(format!(
            "concat chunks failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    std::fs::rename(&tmp_out, output)
        .map_err(|e| format!("rename output {}: {e}", output.display()))?;
    Ok(())
}

fn write_nv12(w: &mut impl Write, f: &Frame) -> Result<(), String> {
    w.write_all(&f.y)
        .and_then(|()| w.write_all(&f.uv))
        .map_err(|e| format!("write nv12 frame to encoder: {e}"))
}

#[derive(Clone, Copy)]
enum ChunkEncoder {
    VideoToolbox,
    Nvenc,
    Libx264,
}

impl ChunkEncoder {
    fn tag(self) -> &'static str {
        match self {
            ChunkEncoder::VideoToolbox => "vt",
            ChunkEncoder::Nvenc => "nvenc",
            ChunkEncoder::Libx264 => "x264",
        }
    }

    fn push_codec_args(self, cmd: &mut std::process::Command) {
        match self {
            ChunkEncoder::VideoToolbox => {
                cmd.args(["-c:v", "h264_videotoolbox", "-q:v", "72", "-g", "30"]);
            }
            ChunkEncoder::Nvenc => {
                cmd.args([
                    "-c:v",
                    "h264_nvenc",
                    "-preset",
                    "p4",
                    "-cq",
                    "18",
                    "-b:v",
                    "0",
                    "-g",
                    "30",
                ]);
            }
            ChunkEncoder::Libx264 => {
                cmd.args([
                    "-c:v", "libx264", "-preset", "veryfast", "-crf", "17", "-g", "30", "-threads",
                    "2",
                ]);
            }
        }
    }
}

fn pick_encoder() -> ChunkEncoder {
    let found = crate::export::encoders();
    if found.videotoolbox {
        ChunkEncoder::VideoToolbox
    } else if found.nvenc {
        ChunkEncoder::Nvenc
    } else {
        ChunkEncoder::Libx264
    }
}

fn build_chunk_encoder_cmd(
    out_path: &Path,
    w: u32,
    h: u32,
    fps: f64,
    enc: ChunkEncoder,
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
    enc.push_codec_args(&mut cmd);
    cmd.args([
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

/// Decode NV12 frames sampled at `sample_fps` across `path`.
fn decode_nv12_sampled(
    path: &Path,
    w: usize,
    h: usize,
    sample_fps: f64,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<Frame>, String> {
    let mut child = crate::util::ffmpeg_command()
        .args(["-hide_banner", "-loglevel", "error", "-i"])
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
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn sample decoder: {e}"))?;
    let Some(mut stdout) = child.stdout.take() else {
        return Err("sample decoder had no stdout".into());
    };
    let y_len = w * h;
    let uv_len = w * h / 2;
    let mut y_buf = vec![0u8; y_len];
    let mut uv_buf = vec![0u8; uv_len];
    let mut frames = Vec::new();
    let mut idx = 0usize;
    while stdout.read_exact(&mut y_buf).is_ok() && stdout.read_exact(&mut uv_buf).is_ok() {
        if is_cancelled(cancel) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("cancelled".into());
        }
        let t_s = idx as f64 / sample_fps;
        frames.push(Frame {
            pts: Time {
                value: (t_s * 1000.0).round() as i64,
                scale: 1000,
            },
            w,
            h,
            y: y_buf.clone(),
            uv: uv_buf.clone(),
        });
        idx += 1;
    }
    let _ = child.wait();
    Ok(frames)
}

fn scan_box_dims(det_w: usize, det_h: usize) -> (usize, usize) {
    if det_w <= SCAN_BOX_MAX_WIDTH {
        return (det_w, det_h);
    }
    let sw = SCAN_BOX_MAX_WIDTH & !1;
    let sh = ((det_h as f64 * sw as f64 / det_w as f64).round() as usize & !1).max(2);
    (sw, sh)
}

fn ocr_gray(gray: &Gray) -> Result<Vec<TextBox>, String> {
    let mut bgra = Vec::with_capacity(gray.w * gray.h * 4);
    for &y in &gray.px {
        bgra.extend_from_slice(&[y, y, y, 255]);
    }
    ocr_bgra(&bgra, gray.w as u32, gray.h as u32)
}

/// Fast text-box detection for timed subtitle scans (skips character recognition on Linux,
/// uses fast Vision mode on macOS), mapped back to `frame`'s pixel coordinates.
fn ocr_nv12_boxes(frame: &Frame, scan_w: usize, scan_h: usize) -> Result<Vec<TextBox>, String> {
    let mut bgra = Vec::with_capacity(scan_w * scan_h * 4);
    if (scan_w, scan_h) == (frame.w, frame.h) {
        for &y in &frame.y {
            bgra.extend_from_slice(&[y, y, y, 255]);
        }
    } else {
        for sy in 0..scan_h {
            let fy = (sy * frame.h / scan_h).min(frame.h - 1);
            let row = fy * frame.w;
            for sx in 0..scan_w {
                let fx = (sx * frame.w / scan_w).min(frame.w - 1);
                let y = frame.y.get(row + fx).copied().unwrap_or(0);
                bgra.extend_from_slice(&[y, y, y, 255]);
            }
        }
    }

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
