//! The V2 timeline's pictures and waveforms (apps/server/src/timeline_media.ts). A picture is asked for by moment:
//! `GET …/media/{media}/frames?t=1.25,3.5&h=72` answers the frames of that media at those seconds of it, each the
//! frame FFmpeg decodes at that time from wherever the media is read here (its preview, its whole cloud copy, the
//! original, or the cloud's stream through this server). Each is kept under `<cache>/timeline/<key>/<h>/<ms>.jpg`,
//! the key the media's content (a graphic's render, its cloud source, else the engine's media key of its file), so
//! reopening costs nothing and every project using the file shares them. A waveform is made when it's first asked
//! for (`peaks_here`) and kept where import keeps one.
//!
//! Blocking throughout (callers are on the blocking pool): two FFmpeg runs at once (each one thread, niced), each
//! ended after 45 s; two waveforms at once.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use edit_core::{Media, MediaKind};
use parking_lot::{Condvar, Mutex};
use sha2::{Digest, Sha256};

use crate::diag;
use crate::files::{is_file, next_file_id};
use crate::http::host::{query_param, PLAYBACK_ROUTE};
use crate::media::{cloud_local_path, playback_key, stream_key, Processor};

/// Picture heights a page may ask for (px).
pub const HEIGHTS: [u32; 4] = [36, 72, 108, 144];
/// Times asked for at once: a clip's visible cells at most.
pub const MOST_TIMES: usize = 32;
/// The times one FFmpeg run decodes.
const PER_RUN: usize = 8;
/// A run that takes longer than this is ended (a read stuck on the line).
const RUN_TIME: Duration = Duration::from_secs(45);

/// A counting gate: at most `all` holders at once, the rest waiting until one lets go.
pub struct Gate {
    free: Mutex<usize>,
    freed: Condvar,
}

impl Gate {
    pub const fn new(all: usize) -> Self {
        Self {
            free: Mutex::new(all),
            freed: Condvar::new(),
        }
    }

    /// Runs `work` holding a place; waits (blocking) until a holder lets go of one, each held at most a run's time.
    pub fn with<T>(&self, work: impl FnOnce() -> T) -> T {
        {
            let mut free = self.free.lock();
            while *free == 0 {
                self.freed.wait(&mut free);
            }
            *free -= 1;
        }
        struct Release<'a>(&'a Gate);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                *self.0.free.lock() += 1;
                self.0.freed.notify_one();
            }
        }
        let _release = Release(self);
        work()
    }
}

static RUNS: LazyLock<Gate> = LazyLock::new(|| Gate::new(2));
static PEAK_RUNS: LazyLock<Gate> = LazyLock::new(|| Gate::new(2));

/// What a media's frames are kept under: its render for a graphic, its content for the rest.
pub fn frame_key(media: &Media) -> String {
    let name = match (&media.effect, &media.effect_key, &media.cloud) {
        (Some(effect), Some(key), _) => format!(
            "effect:{effect}:{key}:{}",
            if media.stacked_alpha {
                "stacked"
            } else {
                "whole"
            }
        ),
        (_, _, Some(cloud)) if !cloud.source.is_empty() => format!("cloud:{}", cloud.source),
        _ => format!("file:{}", crate::media::source_key(Path::new(&media.path))),
    };
    let digest = Sha256::digest(name.as_bytes());
    digest
        .iter()
        .take(10)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The folder a media's frames of height `h` are kept in.
pub fn frame_dir(cache: &Path, media: &Media, h: u32) -> PathBuf {
    cache
        .join("timeline")
        .join(frame_key(media))
        .join(h.to_string())
}

/// `t` (seconds) as the whole milliseconds its file is named by.
fn millis(t: f64) -> u64 {
    (t * 1000.0).round().max(0.0) as u64
}

/// A graphic whose render isn't made yet: nothing to show of it.
pub fn unrendered(media: &Media) -> bool {
    media.effect.is_some() && media.effect_key.is_none()
}

/// The page's ask (`?t=<seconds,…>&h=<px>`): `None` when they aren't up to 32 times and a height of the ladder.
pub fn parse_ask(query: &str) -> Option<(Vec<f64>, u32)> {
    let number = |text: &str| -> f64 {
        let text = text.trim();
        if text.is_empty() {
            0.0
        } else {
            text.parse::<f64>().unwrap_or(f64::NAN)
        }
    };
    let h = number(&query_param(query, "h").unwrap_or_else(|| "72".to_owned()));
    let times: Vec<f64> = query_param(query, "t")
        .unwrap_or_default()
        .split(',')
        .filter(|one| !one.is_empty())
        .map(number)
        .collect();
    let height = HEIGHTS.iter().copied().find(|one| f64::from(*one) == h)?;
    if times.is_empty()
        || times.len() > MOST_TIMES
        || times.iter().any(|t| !t.is_finite() || *t < 0.0)
    {
        return None;
    }
    Some((times, height))
}

/// A loopback stream of the cloud's on this server, read as background work.
fn streamed(port: u16, path: &str) -> Option<String> {
    let key = playback_key(path)?;
    let encoded: String = key
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect();
    Some(format!(
        "http://127.0.0.1:{port}{PLAYBACK_ROUTE}?key={encoded}&behind=1"
    ))
}

/// The whole cloud copy of a media here (local_previews.ts `pathOf`).
fn cloud_copy(cache: &Path, media: &Media) -> Option<PathBuf> {
    stream_key(media.cloud.as_ref(), "proxy").map(|key| cloud_local_path(cache, &key))
}

/// What a media's sound is read from here: its file, its whole cloud copy, or the stream.
pub fn sound_input(processor: &Processor, port: u16, media: &Media) -> Option<String> {
    here_or_streamed(processor, port, media)
}

/// What a media's pictures are read from here: its preview, its original, its whole cloud copy, or the stream.
pub fn picture_input(processor: &Processor, port: u16, media: &Media) -> Option<String> {
    if unrendered(media) {
        return None;
    }
    if media.kind == MediaKind::Video && media.effect.is_none() {
        let paths = processor.paths(&media.path);
        if is_file(&paths.proxy_done) && is_file(&paths.proxy) {
            return Some(paths.proxy.to_string_lossy().into_owned());
        }
    }
    here_or_streamed(processor, port, media)
}

fn here_or_streamed(processor: &Processor, port: u16, media: &Media) -> Option<String> {
    match crate::drives::present_blocking(Path::new(&media.path)) {
        Ok(true) => return Some(media.path.clone()),
        Err(_) => return None,
        Ok(false) => {}
    }
    if let Some(local) = cloud_copy(processor.cache(), media) {
        if local != Path::new(&media.path) && is_file(&local) {
            return Some(local.to_string_lossy().into_owned());
        }
    }
    streamed(port, &media.path)
        .or_else(|| edit_engine::util::is_url(Path::new(&media.path)).then(|| media.path.clone()))
}

/// One FFmpeg run: each of `times` of `input` decoded where it is into its own JPEG at `outs`, written beside it first
/// and moved into place. True when it ended well.
fn run(input: &str, times: &[f64], outs: &[PathBuf], h: u32, media: &Media) -> bool {
    let image = media.kind == MediaKind::Image;
    let crop = if media.stacked_alpha {
        "crop=iw:ih/2:0:0,"
    } else {
        ""
    };
    let path = Path::new(input);
    let partial: Vec<PathBuf> = outs
        .iter()
        .map(|out| {
            let mut name = out.as_os_str().to_owned();
            name.push(format!(
                ".partial-{}-{}.jpg",
                std::process::id(),
                next_file_id()
            ));
            PathBuf::from(name)
        })
        .collect();
    let mut argv: Vec<String> = vec![
        edit_engine::util::ffmpeg().to_string_lossy().into_owned(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-nostdin".into(),
        "-y".into(),
    ];
    for t in times {
        argv.extend(["-threads".to_owned(), "1".to_owned()]);
        if !image {
            argv.extend(["-ss".to_owned(), format!("{t:.3}")]);
        }
        argv.extend([
            "-protocol_whitelist".to_owned(),
            edit_engine::util::protocols(path).to_owned(),
        ]);
        argv.extend(
            edit_engine::util::url_args(path)
                .iter()
                .map(|arg| (*arg).to_owned()),
        );
        argv.extend(["-i".to_owned(), input.to_owned()]);
    }
    let graph = (0..times.len())
        .map(|at| format!("[{at}:v]{crop}scale=-2:{h}:flags=bilinear,setsar=1[o{at}]"))
        .collect::<Vec<_>>()
        .join(";");
    argv.extend([
        "-filter_threads".to_owned(),
        "1".to_owned(),
        "-filter_complex".to_owned(),
        graph,
    ]);
    for (at, out) in partial.iter().enumerate() {
        argv.extend([
            "-map".to_owned(),
            format!("[o{at}]"),
            "-frames:v".to_owned(),
            "1".to_owned(),
            "-q:v".to_owned(),
            "5".to_owned(),
            out.to_string_lossy().into_owned(),
        ]);
    }
    let ok = match crate::process::run(&crate::process::low_priority(&argv), RUN_TIME) {
        Ok(done) if done.status.success() => true,
        Ok(done) => {
            diag::warn(
                "timeline",
                &format!(
                    "frames of {}: {}",
                    media.name,
                    crate::process::last_line(&done.stderr_text(), "ffmpeg failed")
                ),
            );
            false
        }
        Err(error) => {
            diag::warn("timeline", &format!("frames of {}: {error}", media.name));
            false
        }
    };
    for (from, out) in partial.iter().zip(outs) {
        match std::fs::metadata(from) {
            Ok(meta) if meta.len() > 0 => {
                let _ = std::fs::rename(from, out);
            }
            _ => {
                let _ = std::fs::remove_file(from);
            }
        }
    }
    ok
}

/// Seconds of `media` within it: at or after its start, before its last frame.
pub fn within(media: &Media, t: f64) -> f64 {
    if media.kind == MediaKind::Image || !t.is_finite() {
        return 0.0;
    }
    let fps = if media.fps > 0.0 { media.fps } else { 30.0 };
    let last = media.duration - 1.0 / fps.max(1.0);
    t.min(last.max(0.0)).max(0.0)
}

/// The frames of `media` at `times` (seconds of it), each its JPEG or `None` when it couldn't be made now.
pub fn frames_of(
    processor: &Processor,
    port: u16,
    media: &Media,
    times: &[f64],
    h: u32,
) -> Vec<Option<Vec<u8>>> {
    let Some(input) = picture_input(processor, port, media) else {
        return times.iter().map(|_| None).collect();
    };
    let dir = frame_dir(processor.cache(), media, h);
    let clamped: Vec<f64> = times
        .iter()
        .map(|t| millis(within(media, *t)) as f64 / 1000.0)
        .collect();
    let out_of = |t: f64| dir.join(format!("{}.jpg", millis(t)));
    let mut fresh: Vec<f64> = Vec::new();
    for t in &clamped {
        if !is_file(&out_of(*t)) && !fresh.iter().any(|one| millis(*one) == millis(*t)) {
            fresh.push(*t);
        }
    }
    if !fresh.is_empty() && std::fs::create_dir_all(&dir).is_ok() {
        for group in fresh.chunks(PER_RUN) {
            let outs: Vec<PathBuf> = group.iter().map(|t| out_of(*t)).collect();
            RUNS.with(|| run(&input, group, &outs, h, media));
            // A moment at a file's very end can give no frame: half a second before it.
            let short: Vec<(f64, PathBuf)> = group
                .iter()
                .zip(&outs)
                .filter(|(t, out)| **t > 0.25 && !is_file(out))
                .map(|(t, out)| ((t - 0.5).max(0.0), out.clone()))
                .collect();
            if !short.is_empty() {
                let (times, outs): (Vec<f64>, Vec<PathBuf>) = short.into_iter().unzip();
                RUNS.with(|| run(&input, &times, &outs, h, media));
            }
        }
    }
    clamped
        .iter()
        .map(|t| std::fs::read(out_of(*t)).ok())
        .collect()
}

/// As `frames_of`, for a media whose picture at some of `times` is `original`'s: a sparse cleaned copy where it isn't
/// clean (edit-core cleaned.rs) gives those from the original, never its filler.
pub fn frames_shown(
    processor: &Processor,
    port: u16,
    media: &Media,
    original: Option<&Media>,
    times: &[f64],
    h: u32,
) -> Vec<Option<Vec<u8>>> {
    if !media.is_sparse() {
        return frames_of(processor, port, media, times, h);
    }
    type At = Vec<(usize, f64)>;
    let (own, stood_in): (At, At) = times
        .iter()
        .copied()
        .enumerate()
        .partition(|(_, t)| media.picture_id(*t) == media.id);
    let mut out: Vec<Option<Vec<u8>>> = times.iter().map(|_| None).collect();
    for (group, from) in [(own, Some(media)), (stood_in, original)] {
        let Some(from) = from else { continue };
        if group.is_empty() {
            continue;
        }
        let at: Vec<f64> = group.iter().map(|(_, t)| *t).collect();
        for ((slot, _), frame) in group.iter().zip(frames_of(processor, port, from, &at, h)) {
            if let Some(one) = out.get_mut(*slot) {
                *one = frame;
            }
        }
    }
    out
}

/// The frames as one body: their count (u32 LE), each one's length (u32; 0 for one not made), then the JPEGs.
pub fn pack_frames(frames: &[Option<Vec<u8>>]) -> Vec<u8> {
    let total: usize = frames.iter().flatten().map(Vec::len).sum();
    let mut out = Vec::with_capacity(4 + frames.len() * 4 + total);
    out.extend_from_slice(&u32::try_from(frames.len()).unwrap_or(0).to_le_bytes());
    for frame in frames {
        let length = frame.as_ref().map_or(0, Vec::len);
        out.extend_from_slice(&u32::try_from(length).unwrap_or(0).to_le_bytes());
    }
    for frame in frames.iter().flatten() {
        out.extend_from_slice(frame);
    }
    out
}

/// The waveform of `media` here, made now if it has none (kept where import keeps one): its path, or `None` when it
/// has no sound or it couldn't be made now (its import is making it, or the sound can't be read).
pub fn peaks_here(processor: &Processor, port: u16, media: &Media) -> Option<PathBuf> {
    let out = processor.paths(&media.path).peaks;
    if is_file(&out) {
        return Some(out);
    }
    if media.kind == MediaKind::Image || (media.kind == MediaKind::Video && !media.has_audio) {
        return None;
    }
    let path = Path::new(&media.path);
    let key = crate::media::source_key(path);
    if processor.busy_key(&key) {
        return None;
    }
    PEAK_RUNS.with(|| {
        if is_file(&out) {
            return Some(out.clone());
        }
        let analysed = edit_engine::media::analysis_input_with_key(path, &key);
        let input = if analysed != Path::new(&media.path) {
            analysed.to_string_lossy().into_owned()
        } else {
            here_or_streamed(processor, port, media)?
        };
        std::fs::create_dir_all(out.parent()?).ok()?;
        let mut partial = out.as_os_str().to_owned();
        partial.push(format!(
            ".partial-{}-{}",
            std::process::id(),
            next_file_id()
        ));
        let partial = PathBuf::from(partial);
        let made = edit_engine::util::catch("making a waveform", || {
            edit_engine::media::make_peaks(Path::new(&input), &partial)
        })
        .and_then(|made| made)
        .and_then(|()| std::fs::rename(&partial, &out).map_err(|error| error.to_string()));
        let _ = std::fs::remove_file(&partial);
        match made {
            Ok(()) => Some(out.clone()),
            Err(error) => {
                diag::warn("timeline", &format!("waveform of {}: {error}", media.name));
                None
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_are_read_as_the_page_sends_them() {
        assert_eq!(parse_ask("t=1.25,3.5&h=72"), Some((vec![1.25, 3.5], 72)));
        assert_eq!(parse_ask("t=1"), Some((vec![1.0], 72)));
        assert_eq!(parse_ask("t=1&h=73"), None);
        assert_eq!(parse_ask("h=72"), None);
        assert_eq!(parse_ask("t=-1"), None);
        assert_eq!(parse_ask("t=x"), None);
        let many = (0..33).map(|n| n.to_string()).collect::<Vec<_>>().join(",");
        assert_eq!(parse_ask(&format!("t={many}")), None);
    }

    #[test]
    fn frames_are_packed_with_their_lengths_first() {
        let packed = pack_frames(&[Some(vec![1, 2]), None, Some(vec![3])]);
        assert_eq!(
            packed,
            vec![3, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 2, 3]
        );
    }
}
