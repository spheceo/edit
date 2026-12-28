//! Local overlay and subtitle removal. Detection fits the same source-sized
//! masks as the preview. The CPU repairs only verified ink. Hardware video
//! encoding shares Edit's existing session budget with effects and exports.
//! Reuse the fitted geometry in the first render and source-keyed HEVC chunks
//! on later runs. Keep the original audio, picture clock and colour metadata.
//! Only played chunks and a small trim margin get repaired. Unused chunks
//! use the cheaper copy path. Cache publication is atomic and resumable.

mod analysis;
mod copies;
pub use analysis::{detect_ranges, Coverage, Prepared};

pub mod overlays;
pub mod watermark;

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

pub use edit_clean::{remove::plan::CHUNK_VERSION, Found, RemoveOptions, Times};
use edit_clean::{
    ComputeDevice, Detection, Frame, PipelineStats, RemovePlan, Repair, Searches, Time,
};
use serde::{Deserialize, Serialize};

use crate::util::{TempFileGuard, Watched};
use crate::{export::EncoderProfile, master_encode::MasterEncoder as ChunkEncoder};
pub const DEFAULT_CHUNK_SECONDS: f64 = 10.;
const STATIC_SAMPLES: usize = 48;
const CHUNK_PAD_FRAMES: usize = 7;
/// Seconds either side of a played range still cleaned (`CleanRequest::used`): a small trim
/// outward never shows footage that wasn't cleaned.
const USED_MARGIN_SECONDS: f64 = 2.0;
/// A chunk copied as it is (re-encoded, nothing removed) costs about this much of one cleaned,
/// for progress and time left.
const COPY_WEIGHT: f64 = 0.05;

struct PlannedChunk {
    ci: usize,
    f_start: usize,
    f_end: usize,
    has_work: bool,
    chunk_path: PathBuf,
    cached: bool,
    /// Where in `req.used` it's first played (`usize::MAX` when it isn't, or there's no `used`).
    first_played: usize,
}

/// Result of running overlay/subtitle detection on a video file.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DetectOutput {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration: f64,
    pub detections: Vec<Detection>,
    /// Brief lettering in the windows just looked at that may be part of the scene, so it's left alone.
    pub unsure: Vec<Unsure>,
}

/// Where and when it is, in frame pixels and source seconds.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct Unsure {
    pub start: f64,
    pub end: f64,
    pub bbox: (usize, usize, usize, usize),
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
    /// Removal options (`method`, `only`, `keep`, `overrides`, `range_overrides`, `custom_regions`, `smooth`, `guides`, `remove_timestamp`, `threads`, `device`).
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
    /// Existing renders own all encoder slots. No chunk timer is running yet.
    pub waiting_for_encoder: bool,
    pub fraction: f64,
    pub chunks_done: usize,
    pub chunks_total: usize,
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
    /// Guides asked for that matched nothing, by number from 1 (0: the camera clock). The rest
    /// were applied (#225).
    #[serde(default)]
    pub unmatched: Vec<usize>,
    /// Local pixel processing, independent of the hardware video encoder.
    #[serde(default)]
    pub backend: String,
    /// Chunk encoder used (`"hw-nvenc"`, `"hw-videotoolbox"`, or `"sw-x265"`).
    #[serde(default)]
    pub encoder: String,
}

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
    detect_ranges(path, None, None, cancel, progress).map(|(found, _, _)| found)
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
        edit_formats::reject_if(samples.is_empty(), "track seed matched no frames")?;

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
                // A tracker predicts where to look. Missing evidence must
                // never turn its entire path into a moving blur.
                method: match seed.method.unwrap_or(options.method) {
                    edit_clean::Method::Auto => Some(edit_clean::Method::Math),
                    _ => seed.method,
                },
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

/// A hand box with no times is on for the whole video. Say so where any of it is filled by `math`,
/// which has to find the mark first: with no span it was never looked for, so nothing was cleaned
/// and nothing said so. Opaque fills need no search and keep the box as drawn.
fn time_math_boxes(selected: &mut [Detection], plan: &RemovePlan, duration: f64) {
    for (i, d) in selected.iter_mut().enumerate() {
        let math = d.manual
            && d.spans.is_empty()
            && plan
                .methods_over(i, d, 0., duration)
                .iter()
                .any(|(_, _, method)| *method == edit_clean::Method::Math);
        if math {
            d.spans.push(edit_clean::Span {
                opaque: false,
                start: 0.,
                end: duration,
                bbox: d.bbox,
            });
        }
    }
}

/// What detection searches for to clean frames `start..end`, for the chunk's cache key. A window is
/// fitted on more than the chunk's own frames, so this takes in a guide just outside them.
fn search_keys(
    prepared: &Prepared,
    options: &RemoveOptions,
    selected: &[Detection],
    start: usize,
    end: usize,
) -> Vec<String> {
    let mut keys = vec![];
    let mut at = start;
    while at < end {
        let section = prepared.section(at);
        keys.push(Searches::new(options, selected, section.offset, section.end).key(selected));
        at = section.last.max(at + 1);
    }
    keys
}

/// Hand-tracked regions need independent samples. Automatically followed
/// marks already have a fitted moving mask in each analysis window.
fn moving_mark_sample_times(selected: &[Detection], plan: &RemovePlan, duration: f64) -> Vec<f64> {
    let mut times = Vec::new();
    for (i, d) in selected.iter().enumerate() {
        if !d.manual {
            continue;
        }
        // A whole-video manual box can have an open end. Clip it first,
        // otherwise every sample is infinite.
        let spans: Vec<edit_clean::Span> = d
            .spans
            .iter()
            .filter(|s| s.start < duration)
            .flat_map(|s| {
                plan.methods_over(i, d, s.start, s.end.min(duration))
                    .into_iter()
                    .filter(|(_, _, method)| {
                        matches!(method, edit_clean::Method::Auto | edit_clean::Method::Math)
                    })
                    .map(|(start, end, _)| edit_clean::Span { start, end, ..*s })
            })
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
    let limit = STATIC_SAMPLES * 2;
    if times.len() > limit {
        return (0..limit)
            .filter_map(|i| times.get((2 * i + 1) * times.len() / (2 * limit)).copied())
            .collect();
    }
    times
}

/// Clean overlays/subtitles from `req.input` into `req.output` using per-chunk caching.
pub fn clean_video(
    req: &CleanRequest,
    cancel: Option<&AtomicBool>,
    progress: impl Fn(CleanProgress) + Sync,
) -> Result<CleanOutput, String> {
    clean_prepared(req, None, cancel, progress)
}

/// Reuse the masks from a preceding scan of the same original.
pub fn clean_prepared(
    req: &CleanRequest,
    prepared: Option<&Prepared>,
    cancel: Option<&AtomicBool>,
    progress: impl Fn(CleanProgress) + Sync,
) -> Result<CleanOutput, String> {
    run_with_cancel(cancel, || {
        let mut request = req.clone();
        let detected = if request.detections.is_none() {
            let (found, source, _) = detect_ranges(
                &request.input,
                request.used.as_deref(),
                None,
                cancel,
                |fraction| {
                    progress(CleanProgress {
                        fraction: fraction * 0.25,
                        ..CleanProgress::default()
                    })
                },
            )?;
            request.detections = Some(found.detections);
            Some(source)
        } else {
            None
        };
        let base = if detected.is_some() { 0.25 } else { 0. };
        clean_video_inner(
            &request,
            cancel,
            |mut p| {
                p.fraction = base + (1. - base) * p.fraction;
                progress(p);
            },
            detected.as_ref().or(prepared),
        )
    })
}
fn clean_video_inner(
    req: &CleanRequest,
    cancel: Option<&AtomicBool>,
    progress: impl Fn(CleanProgress) + Sync,
    prepared: Option<&Prepared>,
) -> Result<CleanOutput, String> {
    let encoder = pick_encoder(req.encoder, req.options.device)?;
    match clean_video_with_encoder(req, cancel, &progress, prepared, encoder) {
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
            clean_video_with_encoder(req, cancel, &progress, prepared, ChunkEncoder::Libx265)
        }
        result => result,
    }
}

const CLEAN_ENCODER_BUSY: &str = "the machine's hardware-encoder budget is full";
const CLEAN_NVENC_FALLBACK: &str = "CUDA couldn't encode the clean";

// If an export was just started, don't commit the entire recording to a
// software encode because the first hardware slot is briefly busy. Only
// wait for the first slot, never for extra parallelism. Cancellation, an
// unavailable encoder, or expiry of the budget all end this wait.
fn first_encoder<T>(
    budget: Duration,
    cancel: Option<&AtomicBool>,
    mut claim: impl FnMut() -> Option<T>,
    busy: impl Fn() -> bool,
    mut waiting: impl FnMut(),
) -> Result<T, String> {
    let started = Instant::now();
    let mut last = None;
    loop {
        crate::util::check_cancel_flag(cancel)?;
        if let Some(slot) = claim() {
            return Ok(slot);
        }
        let left = budget.saturating_sub(started.elapsed());
        if left.is_zero() || !busy() {
            return Err(CLEAN_ENCODER_BUSY.into());
        }
        if last.is_none_or(|at: Instant| at.elapsed() >= Duration::from_secs(2)) {
            waiting();
            last = Some(Instant::now());
        }
        std::thread::sleep(left.min(Duration::from_millis(200)));
    }
}

/// Write variable-rate material on its native frame grid where practical.
/// A switch from 15 to 30 fps averages to a rate that drops motion from
/// the faster section. Ignore implausible time bases and tiny container
/// rounding differences on otherwise constant-rate recordings.
fn picture_rate(average: f64, stream: Option<&crate::probe::Stream>) -> f64 {
    let average = if average.is_finite() && average > 0.1 {
        average
    } else {
        30.
    };
    stream
        .and_then(|s| s.r_frame_rate.value())
        .filter(|&nominal| nominal > average * 1.01 && nominal <= (2. * average).min(120.))
        .unwrap_or(average)
}

fn clean_video_with_encoder(
    req: &CleanRequest,
    cancel: Option<&AtomicBool>,
    progress: impl Fn(CleanProgress) + Sync,
    prepared: Option<&Prepared>,
    enc_profile: ChunkEncoder,
) -> Result<CleanOutput, String> {
    crate::util::check_cancel_flag(cancel)?;
    let info = crate::media::probe(&req.input)?;
    let (src_w, src_h) = ((info.width & !1).max(2), (info.height & !1).max(2));
    let exact_src_size = src_w == info.width && src_h == info.height;
    let picture = crate::probe::info(&req.input).ok().and_then(|info| {
        info.streams
            .into_iter()
            .find(|stream| stream.kind == crate::probe::Kind::Video && !stream.attached_pic)
    });
    let fps = picture_rate(info.fps, picture.as_ref());
    let duration = picture
        .as_ref()
        .and_then(|video| video.duration)
        .filter(|duration| *duration > 0.)
        .unwrap_or(info.duration);
    let frame_tags = picture.as_ref().map_or_else(String::new, raw_frame_tags);
    if duration <= 0.0 {
        return Err(format!("{} has zero duration", req.input.display()));
    }

    let detections = req.detections.clone().unwrap_or_default();
    let base_progress = 0.;
    let mut options = req.options.clone();
    let (w, h) = (src_w as usize, src_h as usize);
    let local;
    let prepared = if let Some(source) = prepared.filter(|s| {
        s.input == req.input
            && s.size == (w, h)
            && s.fps == fps
            && s.total == (duration * fps).round().max(1.) as usize
    }) {
        source
    } else {
        local = Prepared::new(&req.input, (w, h), fps, duration);
        &local
    };
    overlays::Options {
        guides: options.guides.clone(),
        remove_timestamp: options.remove_timestamp,
    }
    .validate_source(duration)?;
    expand_track_seed_regions(&req.input, &mut options, (src_w, src_h), fps, duration)?;
    let (mut selected, plan) = options
        .resolve(&detections, (w, h))
        .map_err(|e| e.to_string())?;
    time_math_boxes(&mut selected, &plan, duration);
    let selected = selected;

    std::fs::create_dir_all(&req.work_dir)
        .map_err(|e| format!("create work dir {}: {e}", req.work_dir.display()))?;
    // Never let two in-process runs share the same chunk cache directory concurrently (#58).
    let dir_mutex = work_dir_lock(&req.work_dir);
    let _dir_guard = dir_mutex.lock();
    crate::util::check_cancel_flag(cancel)?;

    let default_chunk = DEFAULT_CHUNK_SECONDS;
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
    // Preserve independent seeks when the nominal rate differs from the
    // sample count, as on variable-rate phone recordings.
    let steady_clock = picture
        .as_ref()
        .and_then(|s| s.avg_frame_rate.value())
        .is_some_and(|n| (fps - n).abs() * duration < 0.25);
    // A direct CUDA path would keep a ten-bit input in ten bits while the
    // repairs emit NV12. All chunks must use the same 8-bit HEVC profile.
    let can_pass_cuda = use_hw_decode
        && exact_src_size
        && enc_profile == ChunkEncoder::Nvenc
        && picture.is_some_and(|video| video.pix_fmt.as_deref() == Some("yuv420p"));

    // Key the chunk by the verified detections and requests that affect it.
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
            let hinted = options.remove_timestamp
                || options
                    .guides
                    .iter()
                    .any(|g| g.start < c_end && g.end > c_start);
            let has_work = hinted || plan.chunk_has_work(&selected, c_start, c_end);
            let searches = search_keys(prepared, &options, &selected, f_start, f_end);
            let path_for = |work: bool| {
                let key = hash_hex(&(
                    "clean-v4",
                    &source_key,
                    ci,
                    f_start,
                    f_end,
                    src_w,
                    src_h,
                    enc_profile.profile_name(),
                    work,
                    if work { &chunk_fp } else { "" },
                    work.then_some((&searches, options.remove_timestamp)),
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
            let chunk_path = if unused {
                path_for(false)
            } else {
                cleaned_path
            };
            // Guided cache hits must prove at least one requested frame
            // actually matched. Never turn a failed guide into success on retry.
            let guided = has_work && hinted;
            let cached = valid_chunk(&chunk_path, f_end - f_start)
                && (!guided || found_in(&chunk_path).is_some());
            PlannedChunk {
                ci,
                f_start,
                f_end,
                has_work,
                chunk_path,
                cached,
                first_played: played.flatten().unwrap_or(usize::MAX),
            }
        })
        .collect();
    // The chunks to clean first, the first played first (#61), then the copies; each by its weight.
    planned_chunks.sort_by_key(|c| (!(c.has_work && !c.cached), c.first_played, c.ci));
    let weight_of = |c: &PlannedChunk| {
        if c.cached {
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

    let backend_label = if any_uncached_work { "cpu" } else { "cached" }.to_owned();
    let times = if any_uncached_work {
        moving_mark_sample_times(&selected, &plan, duration)
    } else {
        vec![]
    };
    let tracked = if times.is_empty() {
        vec![None; selected.len()]
    } else {
        let limit = (200 * 1024 * 1024 / (w * h * 3 / 2)).clamp(4, 96);
        let times: Vec<_> = times
            .iter()
            .step_by(times.len().div_ceil(limit))
            .copied()
            .collect();
        let frames = decode_nv12_at_times(&req.input, w, h, &times, true, cancel)?;
        Repair::fit_tracked_marks((w, h), &frames, &selected.iter().collect::<Vec<_>>(), &plan)
    };

    if any_uncached_work {
        for (i, (d, mark)) in selected.iter().zip(&tracked).enumerate() {
            if !d.manual || mark.as_ref().is_some_and(|m| m.confident) {
                continue;
            }
            let required = d.spans.iter().any(|s| {
                let end = s.end.min(duration);
                s.start < end
                    && plan
                        .methods_over(i, d, s.start, end)
                        .iter()
                        .any(|(start, end, method)| {
                            *method == edit_clean::Method::Math
                                && req.used.as_ref().is_none_or(|ranges| {
                                    ranges.iter().any(|[a, b]| start < b && end > a)
                                })
                        })
            });
            if required {
                return Err(format!("Could not verify the moving or hand-boxed mark {}. Use a tighter timed guide. The timeline is unchanged for this source.",d.id));
            }
        }
    }

    // Limit simultaneous full-resolution decoders on shared-memory Macs.
    // Split a fixed CPU budget between active chunks and ordered frame workers.
    let cores = std::thread::available_parallelism().map_or(2, usize::from);
    let concurrency = match enc_profile {
        // Keep headroom for an export that starts during an existing clean.
        ChunkEncoder::Nvenc => crate::gpu::cap().saturating_sub(1).clamp(1, 3),
        ChunkEncoder::VideoToolbox => 2,
        ChunkEncoder::Libx265 => 2,
    };
    let mut workers = if options.threads > 0 {
        options.threads
    } else {
        cores.div_ceil(3)
    }
    .clamp(1, concurrency.max(1))
    .min(if w * h > 2560 * 1440 { 1 } else { 3 })
    .min(chunks_total.max(1));

    // Effects and exports share these hardware slots. Before, the whole clean counted as one whatever its fan-out, so eight NVENC
    // chunk encoders could open beside renders and exports until the driver refused one 24 minutes
    // in. With no slots, restart with the software encoder's own chunk cache.
    let mut _encoder_slots: Vec<crate::gpu::Slot> = Vec::new();
    if enc_profile == ChunkEncoder::Nvenc && planned_chunks.iter().any(|chunk| !chunk.cached) {
        let frames = planned_chunks
            .iter()
            .filter(|c| !c.cached)
            .map(|c| c.f_end - c.f_start)
            .sum::<usize>();
        let budget = Duration::from_secs_f64((frames as f64 / fps * 0.25).min(90.));
        _encoder_slots.push(first_encoder(
            budget,
            cancel,
            || crate::gpu::take("a clean encoder"),
            crate::gpu::budget_full,
            || {
                progress(CleanProgress {
                    waiting_for_encoder: true,
                    ..CleanProgress::default()
                })
            },
        )?);
        for _ in 1..workers {
            match crate::gpu::take("a clean encoder") {
                Some(slot) => _encoder_slots.push(slot),
                None => break,
            }
        }
        if _encoder_slots.len() < workers {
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

    let frame_workers = if options.threads > 0 {
        1
    } else {
        cores
            .div_ceil(2)
            .div_ceil(workers.min(to_clean.max(1)))
            .clamp(1, if w * h > 2560 * 1440 { 2 } else { 6 })
    };
    progress(CleanProgress {
        waiting_for_encoder: false,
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

    let copies = copies::Encoder {
        input: &req.input,
        size: (src_w, src_h),
        exact_src_size,
        fps,
        profile: enc_profile,
        use_hw_decode,
        can_pass_cuda,
        cancel,
        separate: AtomicBool::new(!steady_clock),
    };
    // Leave gaps, repairs, cache hits and the final short tail independent.
    // Adjacent copies can share one encoder without sharing their cache keys.
    let jobs = copies.jobs(&planned_chunks, workers);
    run_chunks(jobs.len(), workers, cancel, &ENCODER_BACKOFF, |pos| {
        let job = jobs.get(pos).ok_or("Missing cleanup job")?;
        let (pc, rest) = job.split_first().ok_or("Empty cleanup job")?;
        let (ci, f_start, f_end) = (pc.ci, pc.f_start, pc.f_end);
        let chunk_path = pc.chunk_path.clone();
        let st = if pc.cached {
            reused_count.fetch_add(1, Ordering::Relaxed);
            PipelineStats {
                found: found_in(&chunk_path).unwrap_or_default(),
                ..PipelineStats::default()
            }
        } else if !pc.has_work {
            copies.encode(job).map_err(chunk_error)?;
            copied_count.fetch_add(job.len(), Ordering::Relaxed);
            PipelineStats::default()
        } else {
            let mut st = clean_chunk(
                &req.input,
                &chunk_path,
                f_start,
                f_end,
                total_frames,
                (src_w as usize, src_h as usize),
                exact_src_size,
                fps,
                &ChunkRepair {
                    prepared,
                    tracked: &tracked,
                    selected: &selected,
                    methods: &plan,
                    options: &options,
                    threads: frame_workers,
                },
                enc_profile,
                &frame_tags,
                clean_hw_decode,
                cancel,
            )
            .map_err(chunk_error)?;
            st.found.settle(1. / fps);
            if let Ok(data) = serde_json::to_vec(&st.found) {
                let _ = std::fs::write(chunk_path.with_extension("found"), data);
            }
            cleaned_count.fetch_add(1, Ordering::Relaxed);
            st
        };
        {
            let mut results = results.lock();
            results.push((ci, chunk_path, st));
            results.extend(
                rest.iter()
                    .map(|c| (c.ci, c.chunk_path.clone(), PipelineStats::default())),
            );
        }
        let mut done = done_weight.lock();
        *done += weight_of(pc) * job.len() as f64;
        let frac = if total_weight > 0.0 {
            *done / total_weight
        } else {
            1.0
        };
        progress(CleanProgress {
            waiting_for_encoder: false,
            fraction: base_progress + (0.95 - base_progress) * frac,
            chunks_done: cleaned_count.load(Ordering::Relaxed),
            chunks_total: to_clean,
        });
        Ok(())
    })
    .map_err(|err| {
        if err == "cancelled" {
            err
        } else {
            let kept = cleaned_count.load(Ordering::Relaxed) + copied_count.load(Ordering::Relaxed);
            format!("{err} ({kept} chunks made this run are kept: cleaning it again reuses them)")
        }
    })?;
    crate::util::check_cancel_flag(cancel)?;

    let mut ordered = results.into_inner();
    ordered.sort_by_key(|(ci, _, _)| *ci);
    let mut total_stats = PipelineStats::default();
    let mut chunk_files = Vec::with_capacity(ordered.len());
    for (_, path, st) in ordered {
        total_stats.add(&st);
        chunk_files.push(path);
    }
    total_stats.found.settle(1. / fps);

    let unmatched = unmatched(
        &options.guides,
        options.remove_timestamp,
        req.used.as_deref(),
        &total_stats.found.verified,
    )?;

    concat_chunks_with_audio(
        &chunk_files,
        &req.input,
        &req.output,
        &req.work_dir,
        MasterClock {
            total_frames,
            chunk_frames,
            fps,
        },
        cancel,
    )?;
    prune_stale_chunks(&req.work_dir, &chunk_files);
    progress(CleanProgress {
        waiting_for_encoder: false,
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
        unmatched,
        backend: backend_label,
        encoder: enc_profile.profile_name().to_owned(),
    })
}

/// The guides (and the camera clock, 0) asked for in what's played that matched nothing. One bad
/// guide of thirty doesn't undo the others (#225): it fails only when none of them matched.
fn unmatched(
    guides: &[edit_clean::overlays::Guide],
    clock: bool,
    used: Option<&[[f64; 2]]>,
    verified: &std::collections::BTreeSet<usize>,
) -> Result<Vec<usize>, String> {
    let mut asked: Vec<usize> = clock.then_some(0).into_iter().collect();
    asked.extend(guides.iter().enumerate().filter_map(|(i, guide)| {
        used.is_none_or(|ranges| {
            ranges
                .iter()
                .any(|[from, to]| guide.start < *to && guide.end > *from)
        })
        .then_some(i + 1)
    }));
    let missed: Vec<usize> = asked
        .iter()
        .copied()
        .filter(|one| !verified.contains(one))
        .collect();
    if missed.is_empty() || missed.len() < asked.len() {
        return Ok(missed);
    }
    if missed == [0] {
        return Err("Couldn't isolate a top-right camera timestamp. The timeline is unchanged for this source.".into());
    }
    let named = missed
        .iter()
        .filter_map(|one| {
            let guide = guides.get(one.checked_sub(1)?)?;
            Some(format!(
                "guide {one} at {:.2}–{:.2}s",
                guide.start, guide.end
            ))
        })
        .take(8)
        .collect::<Vec<_>>()
        .join(", ");
    Err(format!("Couldn't verify {named}. Tighten the bounds or adjust the times. The timeline is unchanged for this source."))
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
    crate::util::check_cancel_flag(cancel)?;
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
    crate::util::quiet_ffmpeg()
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
fn stderr_tail(pipe: Option<impl Read>) -> String {
    let mut tail: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    if let Some(mut pipe) = pipe {
        loop {
            match pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    tail.extend(buf.iter().take(n));
                    tail.drain(..tail.len().saturating_sub(1024));
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    }
    String::from_utf8_lossy(&tail).trim().to_owned()
}

/// The command writes straight to disk. With no picture pipe to feed or
/// read, this worker can drain stderr itself until FFmpeg exits or is stopped.
fn write_file(mut cmd: Command, name: &str, cancel: Option<&AtomicBool>) -> Result<(), String> {
    crate::util::check_cancel_flag(cancel)?;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = Watched::new(
        cmd.spawn()
            .map_err(|e| format!("{name} spawn failed: {e}"))?,
    );
    let errors = stderr_tail(child.child.stderr.take());
    let status = child.wait().map_err(|e| format!("{name} failed: {e}"))?;
    crate::util::check_cancel_flag(cancel)?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{name} failed: {errors}"))
    }
}

/// Repaired chunks and watermark previews both pass raw NV12 frames
/// through Rust. Close both picture pipes before waiting for either child.
fn through_frames<T>(
    mut dec: Command,
    mut enc: Command,
    what: &str,
    cancel: Option<&AtomicBool>,
    process: impl FnOnce(std::process::ChildStdout, std::process::ChildStdin) -> Result<T, String>,
) -> Result<T, String> {
    fn open(
        cmd: &mut Command,
        role: &str,
    ) -> Result<(Watched, std::thread::JoinHandle<String>), String> {
        let child = cmd
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("failed to spawn ffmpeg {role}: {e}"))?;
        let mut child = Watched::new(child);
        let pipe = child.child.stderr.take();
        let errors = crate::util::spawn_named(format!("clean-{role}"), move || stderr_tail(pipe))
            .map_err(|e| e.to_string())?;
        Ok((child, errors))
    }
    crate::util::check_cancel_flag(cancel)?;
    let (mut decoder, dec_err) = open(dec.stdin(Stdio::null()).stdout(Stdio::piped()), "decoder")?;
    let frames = decoder
        .child
        .stdout
        .take()
        .ok_or("ffmpeg decoder had no stdout")?;
    let (mut encoder, enc_err) = open(enc.stdin(Stdio::piped()).stdout(Stdio::null()), "encoder")?;
    let pipe = encoder
        .child
        .stdin
        .take()
        .ok_or("ffmpeg encoder had no stdin")?;
    let output = match process(frames, pipe) {
        Ok(output) => output,
        Err(error) => {
            crate::util::check_cancel_flag(cancel)?;
            decoder.stop();
            let _ = encoder.wait();
            let details = enc_err.join().unwrap_or_default();
            return Err(match crate::util::ffmpeg_said(&details) {
                Some(said) => format!("ffmpeg encode failed for {what}: {said} ({error})"),
                None => error,
            });
        }
    };
    let decoded = decoder.wait().map_err(|e| format!("decoder wait: {e}"))?;
    let encoded = encoder.wait().map_err(|e| format!("encoder wait: {e}"))?;
    crate::util::check_cancel_flag(cancel)?;
    if !decoded.success() {
        return Err(format!(
            "ffmpeg decode failed for {what}: {}",
            dec_err.join().unwrap_or_default()
        ));
    }
    if !encoded.success() {
        return Err(format!(
            "ffmpeg encode failed for {what}: {}",
            enc_err.join().unwrap_or_default()
        ));
    }
    Ok(output)
}

fn chunk_filter(fps: f64, size: (u32, u32), exact: bool) -> String {
    let (w, h) = size;
    if exact {
        format!("fps={fps:.6}")
    } else {
        format!("fps={fps:.6},scale={w}:{h}")
    }
}

fn output_command() -> Command {
    let mut cmd = crate::util::ffmpeg_command();
    cmd.arg("-y").args(crate::util::QUIET);
    cmd
}

struct ChunkRepair<'a> {
    prepared: &'a Prepared,
    tracked: &'a [Option<Arc<edit_clean::TrackedMark>>],
    selected: &'a [Detection],
    methods: &'a RemovePlan,
    options: &'a RemoveOptions,
    threads: usize,
}

/// Decode a few unmodified neighbours beside each chunk for moving backgrounds.
/// Only the exact requested frame interval is emitted to the encoder.
#[allow(clippy::too_many_arguments)]
fn clean_chunk(
    input: &Path,
    chunk_path: &Path,
    f_start: usize,
    f_end: usize,
    total_frames: usize,
    size: (usize, usize),
    exact_src_size: bool,
    fps: f64,
    repair: &ChunkRepair<'_>,
    enc_profile: ChunkEncoder,
    frame_tags: &str,
    use_hw_decode: bool,
    cancel: Option<&AtomicBool>,
) -> Result<PipelineStats, String> {
    let attempt = |hardware| {
        clean_chunk_once(
            input,
            chunk_path,
            f_start,
            f_end,
            total_frames,
            size,
            exact_src_size,
            fps,
            repair,
            enc_profile,
            frame_tags,
            hardware,
            cancel,
        )
    };
    match attempt(use_hw_decode) {
        Err(err)
            if use_hw_decode
                && !is_cancelled(cancel)
                && err.starts_with("ffmpeg decode failed")
                && !is_cuda_oom(&err) =>
        {
            crate::log::warn("clean", format!("{err}, retrying software decode"));
            attempt(false)
        }
        result => result,
    }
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
    repair: &ChunkRepair<'_>,
    enc_profile: ChunkEncoder,
    frame_tags: &str,
    use_hw_decode: bool,
    cancel: Option<&AtomicBool>,
) -> Result<PipelineStats, String> {
    let target_frames = f_end - f_start;
    let dec_start_frame = f_start.saturating_sub(CHUNK_PAD_FRAMES);
    let dec_end = (f_end + CHUNK_PAD_FRAMES).min(total_frames);
    let dec_frames = dec_end - dec_start_frame;
    let dec_start_s = dec_start_frame as f64 / fps;
    let vf = chunk_filter(fps, (w as u32, h as u32), exact_src_size);
    let mut dec = crate::util::quiet_ffmpeg();
    dec.args(hw_decode_args(use_hw_decode))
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
        ]);
    let mut tmp_guard = TempFileGuard::new(unique_tmp_path(chunk_path, "tmp.mp4"));
    let enc = build_chunk_encoder_cmd(
        tmp_guard.path(),
        w as u32,
        h as u32,
        fps,
        enc_profile,
        frame_tags,
    );
    let what = format!("chunk frames {f_start}..{f_end}");
    let (written, stats) = through_frames(dec, enc, &what, cancel, |mut dec_out, mut enc_in| {
        let mut at = f_start;
        let mut written = 0;
        let mut stats = PipelineStats::default();
        while at < f_end {
            crate::util::check_cancel_flag(cancel)?;
            let section = repair.prepared.section(at);
            let last = section.last.min(f_end);
            let searches =
                Searches::new(repair.options, repair.selected, section.offset, section.end);
            let plan = if !searches.options.remove_timestamp
                && searches.options.guides.is_empty()
                && repair.selected.iter().all(|d| d.manual)
            {
                Arc::new(overlays::Plan::empty((w, h)))
            } else {
                repair.prepared.fit(section, &searches.options, cancel)?
            };
            let policy = Repair::new(
                section.offset,
                section.end,
                &plan.regions,
                &searches,
                repair.selected,
                repair.methods,
                repair.tracked,
                repair.options.smooth,
            );
            let range = (if at == f_start { dec_start_frame } else { at })..(if last == f_end {
                dec_end
            } else {
                last
            });
            let (count, part) = overlays::process(
                &mut dec_out,
                &mut enc_in,
                &plan,
                fps,
                Some(policy),
                repair.threads,
                range,
                at..last,
            )?;
            written += count;
            stats.add(&part);
            at = last;
        }
        Ok((written, stats))
    })?;
    if written != target_frames {
        return Err(format!(
            "ffmpeg decode failed for {what} (written {written})"
        ));
    }
    if !valid_chunk(tmp_guard.path(), target_frames) {
        return Err(format!(
            "Encoded chunk is missing frames at {f_start}..{f_end}"
        ));
    }
    std::fs::rename(tmp_guard.path(), chunk_path)
        .map_err(|e| format!("rename chunk {}: {e}", chunk_path.display()))?;
    tmp_guard.disarm();

    Ok(stats)
}

// A cancelled write, truncated cache download or incomplete tail must never
// shorten a master. This reads the MP4 index without decoding the picture.
fn valid_chunk(path: &Path, frames: usize) -> bool {
    path.is_file() && crate::probe::indexed_picture_count(path).is_ok_and(|n| n == frames as i64)
}

fn found_in(path: &Path) -> Option<Found> {
    serde_json::from_slice(&std::fs::read(path.with_extension("found")).ok()?).ok()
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
        if s.ends_with(".matches")
            && !kept.contains(
                entry
                    .path()
                    .with_extension("mp4")
                    .file_name()
                    .unwrap_or_default(),
            )
        {
            let _ = std::fs::remove_file(entry.path());
        } else if s.ends_with(".tmp.mp4") {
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

// Both kinds of chunk need exactly the same clock. At 120 kHz, 23.976,
// 29.97 and 59.94 fps all have an integer number of ticks per picture.
const TRACK_TIMESCALE: &str = "120000";

struct MasterClock {
    total_frames: usize,
    chunk_frames: usize,
    fps: f64,
}

impl MasterClock {
    fn chunk_duration(&self, i: usize) -> f64 {
        // FFmpeg's concat clock is in microseconds. Round each absolute
        // boundary once so the error cannot accumulate across an hour.
        let boundary = |k: usize| {
            let frame = k.saturating_mul(self.chunk_frames).min(self.total_frames);
            (frame as f64 * 1_000_000. / self.fps).round()
        };
        (boundary(i + 1) - boundary(i)) / 1_000_000.
    }
}

/// Keep the complete picture even if the audio ends early. Real camera and
/// web sources have up to several AAC or Opus packets past the final frame
/// (65 ms on a 29.97 fps source). Allow that padding while bounding a stray
/// audio track that would otherwise extend the master by seconds.
fn concat_chunks_with_audio(
    chunks: &[PathBuf],
    original: &Path,
    output: &Path,
    work_dir: &Path,
    clock: MasterClock,
    cancel: Option<&AtomicBool>,
) -> Result<(), String> {
    crate::util::check_cancel_flag(cancel)?;
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create output dir {}: {e}", parent.display()))?;
        }
    }
    let list_guard = TempFileGuard::new(unique_tmp_path(&work_dir.join("concat-list"), "txt"));
    let mut list = String::new();
    for (i, p) in chunks.iter().enumerate() {
        let escaped = p.to_string_lossy().replace('\'', "'\\''");
        list.push_str(&format!(
            "file '{escaped}'\nduration {:.6}\n",
            clock.chunk_duration(i)
        ));
    }
    std::fs::write(list_guard.path(), &list).map_err(|e| format!("write concat list: {e}"))?;

    let mut tmp_out = TempFileGuard::new(unique_tmp_path(output, "clean.tmp.mp4"));
    let mut cmd = output_command();
    cmd.args(["-f", "concat", "-safe", "0", "-i"])
        .arg(list_guard.path())
        .args([
            "-t",
            &format!("{:.9}", clock.total_frames as f64 / clock.fps + 0.100),
        ])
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
        .arg(tmp_out.path());
    write_file(cmd, "concat chunks", cancel)?;
    let total_frames = clock.total_frames;
    if !valid_chunk(tmp_out.path(), total_frames) {
        return Err(format!(
            "The cleaned master has an incomplete picture index ({total_frames} frames expected)"
        ));
    }
    std::fs::rename(tmp_out.path(), output)
        .map_err(|e| format!("rename output {}: {e}", output.display()))?;
    tmp_out.disarm();
    Ok(())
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
    let mut cmd = output_command();
    cmd.args([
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
            TRACK_TIMESCALE,
            "-f",
            "mp4",
        ])
        .arg(out_path);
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
    on_frame: impl FnMut(usize, Frame) -> bool,
) -> Result<(), String> {
    stream_samples(path, (w, h), sample_fps, false, None, cancel, on_frame)
}

fn stream_samples(
    path: &Path,
    (w, h): (usize, usize),
    sample_fps: f64,
    keyframes: bool,
    start: Option<f64>,
    cancel: Option<&AtomicBool>,
    mut on_frame: impl FnMut(usize, Frame) -> bool,
) -> Result<(), String> {
    let mut cmd = crate::util::quiet_ffmpeg();
    if keyframes {
        // Request discard at the demuxer too. A decoder-only skip still
        // decodes the inter frames of some long VP9 sources.
        cmd.args([
            "-discard:v",
            "nokey",
            "-skip_frame",
            "nokey",
            "-threads",
            "3",
        ]);
    } else if cfg!(target_os = "macos") {
        cmd.args(hw_decode_args(hw_decodes(path)));
    }
    if let Some(at) = start {
        cmd.args(["-ss", &format!("{at:.9}")]);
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
    let mut idx = 0;
    loop {
        let mut y = vec![0; w * h];
        let mut uv = vec![0; w * h / 2];
        let Some((first, tail)) = y.split_first_mut() else {
            return Err("Empty sample".into());
        };
        if stdout
            .read(std::slice::from_mut(first))
            .map_err(|e| e.to_string())?
            == 0
        {
            break;
        }
        stdout
            .read_exact(tail)
            .and_then(|_| stdout.read_exact(&mut uv))
            .map_err(|_| "Incomplete video sample")?;
        crate::util::check_cancel_flag(cancel)?;
        let frame = Frame {
            w,
            h,
            y,
            uv,
            pts: Time {
                value: (1_000_000. * idx as f64 / sample_fps).round() as i64,
                scale: 1_000_000,
            },
        };
        if !on_frame(idx, frame) {
            child.stop();
            return Ok(());
        }
        idx += 1;
    }
    crate::util::check_cancel_flag(cancel)?;
    let status = child.wait().map_err(|e| e.to_string())?;
    edit_formats::reject_if(!status.success(), "Unable to decode overlay samples")?;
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
                    let mut cmd = crate::util::quiet_ffmpeg();
                    if !accurate {
                        // Seeks run in parallel. Each decoder only needs one keyframe.
                        cmd.args([
                            "-skip_frame",
                            "nokey",
                            "-noaccurate_seek",
                            "-threads",
                            "1",
                            "-filter_threads",
                            "1",
                        ]);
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

    crate::util::check_cancel_flag(cancel)?;
    let mut frames = out.into_inner();
    frames.sort_by_key(|(idx, _)| *idx);
    Ok(frames.into_iter().map(|(_, f)| f).collect())
}

#[cfg(test)]
/// Decode a small batch of sampled NV12 frames into memory (used only for <= 48 static math samples).
fn decode_nv12_sampled(
    path: &Path,
    w: usize,
    h: usize,
    sample_fps: f64,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<Frame>, String> {
    let mut frames = Vec::new();
    stream_nv12_sampled(path, w, h, sample_fps, cancel, |_, f| {
        frames.push(f);
        true
    })?;
    Ok(frames)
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

        let mut samples = vec![f; 12];
        for (i, picture) in samples.iter_mut().enumerate() {
            picture.pts = Time {
                value: i as i64,
                scale: 6,
            };
        }
        let plan = overlays::Plan::fit(
            None,
            &samples,
            2.,
            &overlays::Options::default(),
            &Default::default(),
        )
        .unwrap();
        assert!(
            plan.regions.iter().any(|r| r.kind == "subtitle"
                && r.bounds.0 <= x0 + 20
                && r.bounds.2 >= pen as usize - 20
                && r.bounds.3 > 280
                && r.bounds.1 < 300),
            "{:?}",
            plan.regions
        );
    }

    use super::*;
    #[test]
    fn a_file_encode_checks_stop_before_launch_and_keeps_the_last_error() {
        let flag = AtomicBool::new(true);
        let run = || {
            let mut cmd = crate::util::quiet_ffmpeg();
            cmd.arg("-invalid_option_for_edit");
            write_file(cmd, "test encode", Some(&flag)).unwrap_err()
        };
        assert_eq!(run(), "cancelled");
        flag.store(false, Ordering::Release);
        let message = run();
        assert!(message.starts_with("test encode failed: "), "{message}");
        assert!(message.contains("invalid_option_for_edit"), "{message}");
        let mut bytes = vec![b'a'; 256 * 1024];
        bytes.extend(b"last");
        let end = stderr_tail(Some(bytes.as_slice()));
        assert_eq!(end.len(), 1024);
        assert!(end.ends_with("last"));
    }

    #[test]
    fn cpu_device_picks_sw_x265_by_default() {
        let enc = pick_encoder(None, ComputeDevice::Cpu).unwrap();
        assert_eq!(enc.profile_name(), "sw-x265");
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
            source_id: source_id.map(str::to_owned),
        }
    }

    #[test]
    fn a_math_box_with_no_times_is_looked_for_like_one_drawn_for_the_whole_video() {
        let dir = std::env::temp_dir().join(format!("edit-clean-untimed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("source.mp4");
        small_clip(&input);
        // Nothing see-through is under this box, so there is no mark to undo and the clean must
        // say so. Without times it used to report a cleaned file with every frame as it was.
        for times in [(Some(0.), Some(12.)), (None, None)] {
            let work = dir.join("chunks");
            let mut ask = request(&input, &work, "out.mp4", 0.5, None);
            let region = &mut ask.options.custom_regions[0];
            region.method = Some(edit_clean::Method::Math);
            (region.start, region.end) = times;
            let said = clean_video(&ask, None, |_| {}).unwrap_err();
            assert!(
                said.contains("Could not verify the moving or hand-boxed mark custom1"),
                "{times:?}: {said}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_override_inside_a_whole_video_box_is_looked_for_where_it_applies() {
        let region = edit_clean::CustomRegion {
            bbox: [0.1, 0.7, 0.5, 0.9],
            start: None,
            end: None,
            method: Some(edit_clean::Method::Smooth),
            id: None,
            subs: false,
            track: false,
        };
        let mut options = RemoveOptions {
            custom_regions: vec![region],
            ..RemoveOptions::default()
        };
        let timed = |options: &RemoveOptions| {
            let (mut selected, plan) = options.resolve(&[], (640, 360)).unwrap();
            time_math_boxes(&mut selected, &plan, 60.);
            let at = moving_mark_sample_times(&selected, &plan, 60.);
            (selected[0].spans.len(), at)
        };
        // An opaque fill needs no search.
        assert_eq!(timed(&options), (0, vec![]));
        options.range_overrides = vec![edit_clean::TimeRangeOverride {
            start: 40.,
            end: 44.,
            selector: None,
            method: edit_clean::Method::Math,
        }];
        let (spans, at) = timed(&options);
        assert_eq!(spans, 1);
        assert!(!at.is_empty() && at.iter().all(|t| (40.0..44.0).contains(t)));
    }

    #[test]
    fn one_guide_that_matches_nothing_does_not_undo_the_others() {
        let guide = |start: f64| edit_clean::overlays::Guide {
            kind: edit_clean::overlays::Target::Subtitle,
            bounds: [0.2, 0.7, 0.8, 0.8],
            start,
            end: start + 2.,
        };
        let guides = [guide(0.), guide(10.), guide(20.)];
        let found = |all: &[usize]| all.iter().copied().collect();
        assert_eq!(
            unmatched(&guides, false, None, &found(&[1, 2, 3])),
            Ok(vec![])
        );
        assert_eq!(
            unmatched(&guides, false, None, &found(&[1, 3])),
            Ok(vec![2])
        );
        // What the edit doesn't play isn't missed.
        assert_eq!(
            unmatched(&guides, false, Some(&[[0., 5.]]), &found(&[1])),
            Ok(vec![])
        );
        let failed = unmatched(&guides, false, Some(&[[9., 30.]]), &found(&[])).unwrap_err();
        assert!(
            failed.contains("guide 2 at 10.00–12.00s, guide 3") && !failed.contains("guide 1 "),
            "{failed}"
        );
    }

    #[test]
    fn a_chunk_is_keyed_by_every_guide_its_windows_are_fitted_on() {
        let prepared = Prepared::new(Path::new("clip"), (1920, 1080), 30., 60.);
        let key = |start: f64, first: usize| {
            let options = RemoveOptions {
                guides: vec![edit_clean::overlays::Guide {
                    kind: edit_clean::overlays::Target::Subtitle,
                    bounds: [0.2, 0.7, 0.8, 0.85],
                    start,
                    end: start + 2.,
                }],
                ..RemoveOptions::default()
            };
            search_keys(&prepared, &options, &[], first, first + 300)
        };
        let bare = search_keys(&prepared, &RemoveOptions::default(), &[], 0, 300);
        // The first ten seconds are fitted on a little more than ten seconds.
        assert_ne!(key(10.1, 0), bare);
        assert_ne!(key(10.1, 0), key(10.2, 0));
        assert_eq!(key(11., 0), bare);
        // Chunks that don't line up with the windows read both.
        assert_eq!(key(18., 150).len(), 2);
        assert_ne!(key(18., 150), key(30., 150));
    }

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
    fn mixed_cadence_keeps_fast_motion_on_the_source_clock() {
        let dir = unique_tmp_path(&std::env::temp_dir().join("edit-clean-vfr"), "test");
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("variable.mp4");
        assert!(crate::util::ffmpeg_command()
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=128x96:r=30:d=10"
            ])
            .args([
                "-vf",
                "select='if(lt(t,4.2),not(mod(n,2)),1)'",
                "-fps_mode",
                "vfr",
                "-c:v",
                "libx264"
            ])
            .arg(&input)
            .status()
            .unwrap()
            .success());
        let (detected, prepared, _) = detect_ranges(&input, None, None, None, |_| {}).unwrap();
        assert_eq!(detected.fps, 30.);
        let mut req = request(&input, &dir.join("work"), "master.mp4", 0.5, None);
        req.options.custom_regions[0].end = Some(2.);
        let out = clean_prepared(&req, Some(&prepared), None, |_| {}).unwrap();
        let stream = watermark::picture(&out.output).unwrap();
        assert_eq!(stream.nb_frames, Some(300));
        assert_eq!(stream.duration, Some(10.));
        assert_eq!(out.fps, detected.fps);
        std::fs::remove_dir_all(dir).unwrap();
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

        // The inverse case, with an AAC tail longer than one video frame.
        let sound = dir.join("sound.m4a");
        assert!(crate::util::ffmpeg_command()
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=d=9.065",
                "-c:a",
                "aac"
            ])
            .arg(&sound)
            .status()
            .unwrap()
            .success());
        let with_tail = dir.join("with-tail.mp4");
        let parts: Vec<_> = chunks_in(&work)
            .iter()
            .map(|name| work.join(name))
            .collect();
        concat_chunks_with_audio(
            &parts,
            &sound,
            &with_tail,
            &work,
            MasterClock {
                total_frames: 540,
                chunk_frames: 240,
                fps: 60.,
            },
            None,
        )
        .unwrap();
        let packets = |path: &Path| {
            let result = crate::util::ffmpeg_command()
                .args(["-v", "error", "-i"])
                .arg(path)
                .args(["-map", "0:a:0", "-c:a", "copy", "-f", "hash", "-"])
                .output()
                .unwrap();
            assert!(result.status.success() && !result.stdout.is_empty());
            result.stdout
        };
        assert_eq!(packets(&with_tail), packets(&sound));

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

        // A file with the right name but no complete picture index can't
        // be counted as a hit or shorten the adopted master.
        let damaged = work.join(&kept[0]);
        std::fs::write(&damaged, b"incomplete").unwrap();
        let restored = clean_video(
            &request(&again, &work, "restored.mp4", 0.5, id),
            None,
            |_| {},
        )
        .unwrap();
        assert_eq!((restored.chunks_reused, restored.chunks_cleaned), (2, 1));
        assert_eq!(
            crate::probe::indexed_picture_count(&restored.output).unwrap(),
            crate::probe::indexed_picture_count(&same.output).unwrap()
        );

        // Another box: nothing reused.
        let other = clean_video(&request(&again, &work, "d.mp4", 0.6, id), None, |_| {}).unwrap();
        assert_eq!((other.chunks_reused, other.chunks_cleaned), (0, 3));

        // Named by the file alone (no source id), a copy is another source: nothing reused.
        let unnamed =
            clean_video(&request(&input, &work, "e.mp4", 0.6, None), None, |_| {}).unwrap();
        assert_eq!(unnamed.chunks_reused, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_busy_encoder_is_only_temporary_and_a_cancel_ends_the_wait() {
        let cancel = AtomicBool::new(false);
        let mut calls = 0;
        let slot = first_encoder(
            Duration::from_secs(3),
            Some(&cancel),
            || {
                calls += 1;
                (calls == 2).then_some(42)
            },
            || true,
            || {},
        );
        assert_eq!(slot, Ok(42));
        let cancelled = first_encoder::<()>(
            Duration::from_secs(3),
            Some(&cancel),
            || None,
            || true,
            || cancel.store(true, Ordering::Release),
        );
        assert_eq!(cancelled.unwrap_err(), "cancelled");
        for (limit, available) in [(Duration::ZERO, true), (Duration::from_secs(60), false)] {
            let full = first_encoder::<()>(
                limit,
                None,
                || None,
                || available,
                || panic!("should fall back immediately"),
            );
            assert_eq!(full.unwrap_err(), CLEAN_ENCODER_BUSY);
        }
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
                opaque: false,
                start: 10.0,
                end: 12.0,
                bbox: (0, 0, 10, 10),
            },
            edit_clean::Span {
                opaque: false,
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
