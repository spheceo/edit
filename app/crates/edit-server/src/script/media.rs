//! A script's footage as FFmpeg sees it (script/media.ts, the part Script mode's core needs): what a file holds
//! (`streams`, read by `edit_engine::probe`), its 480p preview (`encode_proxy`, libx264, the import's settings), and
//! for a case of several recordings each one's piece of the preview (`encode_piece`: one frame size, sound-only
//! recordings over black) joined without encoding again (`join_pieces`). Each runs off the server's thread with a
//! timeout that grows with the footage, and stops when its job is stopped (or its import's task is dropped: the
//! FFmpeg's process group goes with it).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::config;

/// What a file holds: whether it has a picture, a sound, and how long it lasts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Streams {
    pub video: bool,
    pub audio: bool,
    pub duration_ms: f64,
}

fn tool(name: &str) -> String {
    config::tool(name).to_string_lossy().into_owned()
}

/// What `path` holds, read via `edit_engine::probe`; an error when it can't be read as footage.
pub async fn streams(path: &Path) -> Result<Streams, String> {
    let owned = path.to_path_buf();
    let info = tokio::task::spawn_blocking(move || {
        edit_engine::probe::info_within(&owned, Duration::from_secs(60))
    })
    .await
    .map_err(|error| format!("probe join: {error}"))??;
    let video = info
        .streams
        .iter()
        .any(|stream| stream.kind == edit_engine::probe::Kind::Video);
    let audio = info
        .streams
        .iter()
        .any(|stream| stream.kind == edit_engine::probe::Kind::Audio);
    let seconds = info.format.duration.unwrap_or(0.0);
    Ok(Streams {
        video,
        audio,
        duration_ms: (seconds * 1000.0).round(),
    })
}

/// Whether `path` is footage FFmpeg reads.
pub async fn readable(path: &Path) -> bool {
    path.is_file()
        && streams(path)
            .await
            .is_ok_and(|found| found.video || found.audio)
}

/// FFmpeg's options reading `source`, a file or a cloud address. An address needs `url_args`: the shipped FFmpeg knows no
/// certificates of its own, so without them every HTTPS read is refused (Dec 27: a script made from a YouTube video the
/// cloud already had tried its preview ten times over four hours, "Input/output error" each time).
fn reading(source: &Path) -> Vec<String> {
    edit_engine::util::url_args(source)
        .iter()
        .map(|part| (*part).to_owned())
        .chain(["-i".to_owned(), source.to_string_lossy().into_owned()])
        .collect()
}

/// The 480p preview of `source` at `dest`: 30 fps H.264 and AAC, moov first. Up to four times the footage's length
/// (at least ten minutes); `stop` ends it early.
pub async fn encode_proxy(
    source: &Path,
    dest: &Path,
    duration_ms: f64,
    stop: Option<Arc<AtomicBool>>,
) -> Result<(), String> {
    encode(
        &reading(source),
        "scale=-2:480,fps=30",
        &[],
        dest,
        duration_ms,
        stop,
    )
    .await
}

/// One recording's piece of a joined preview: 854×480 (letterboxed), 30 fps, stereo 48 kHz, so pieces join without
/// encoding again; a recording with no picture plays over black.
pub async fn encode_piece(
    source: &Path,
    dest: &Path,
    found: &Streams,
    stop: Option<Arc<AtomicBool>>,
) -> Result<(), String> {
    let seconds = format!("{:.3}", (found.duration_ms / 1000.0).max(0.1));
    let mut input: Vec<String> = Vec::new();
    let mut maps: Vec<String> = Vec::new();
    if found.video {
        input.extend(reading(source));
        if !found.audio {
            input.extend(
                [
                    "-f",
                    "lavfi",
                    "-t",
                    &seconds,
                    "-i",
                    "anullsrc=r=48000:cl=stereo",
                ]
                .iter()
                .map(|part| (*part).to_owned()),
            );
            maps.extend(
                ["-map", "0:v:0", "-map", "1:a:0"]
                    .iter()
                    .map(|part| (*part).to_owned()),
            );
        }
    } else {
        input.extend(
            [
                "-f",
                "lavfi",
                "-t",
                &seconds,
                "-i",
                "color=c=black:s=854x480:r=30",
            ]
            .iter()
            .map(|part| (*part).to_owned()),
        );
        input.extend(reading(source));
        maps.extend(
            ["-map", "0:v:0", "-map", "1:a:0", "-shortest"]
                .iter()
                .map(|part| (*part).to_owned()),
        );
    }
    let mut tail = maps;
    tail.extend(
        ["-ar", "48000", "-ac", "2"]
            .iter()
            .map(|part| (*part).to_owned()),
    );
    encode(
        &input,
        "scale=854:480:force_original_aspect_ratio=decrease,pad=854:480:(ow-iw)/2:(oh-ih)/2,setsar=1,fps=30",
        &tail,
        dest,
        found.duration_ms,
        stop,
    )
    .await
}

/// A piece like `encode_piece`'s with nothing in it: black and silent for `duration_ms`, where a recording is gone.
pub async fn black_piece(
    dest: &Path,
    duration_ms: f64,
    stop: Option<Arc<AtomicBool>>,
) -> Result<(), String> {
    let seconds = format!("{:.3}", (duration_ms / 1000.0).max(0.1));
    let input = [
        "-f",
        "lavfi",
        "-t",
        &seconds,
        "-i",
        "color=c=black:s=854x480:r=30",
        "-f",
        "lavfi",
        "-t",
        &seconds,
        "-i",
        "anullsrc=r=48000:cl=stereo",
    ]
    .map(str::to_owned);
    let tail = ["-map", "0:v:0", "-map", "1:a:0", "-ar", "48000", "-ac", "2"].map(str::to_owned);
    encode(&input, "setsar=1,fps=30", &tail, dest, duration_ms, stop).await
}

/// `duration_ms` of a joined preview from `start_ms`, as a piece of its own again.
pub async fn cut_piece(
    preview: &Path,
    dest: &Path,
    start_ms: f64,
    duration_ms: f64,
    stop: Option<Arc<AtomicBool>>,
) -> Result<(), String> {
    let mut input = vec![
        "-ss".to_owned(),
        format!("{:.3}", start_ms / 1000.0),
        "-t".to_owned(),
        format!("{:.3}", duration_ms / 1000.0),
    ];
    input.extend(reading(preview));
    let tail = ["-ar", "48000", "-ac", "2"].map(str::to_owned);
    encode(
        &input,
        "scale=854:480:force_original_aspect_ratio=decrease,pad=854:480:(ow-iw)/2:(oh-ih)/2,setsar=1,fps=30",
        &tail,
        dest,
        duration_ms,
        stop,
    )
    .await
}

/// The pieces joined in order into `dest`, copied as they are (they were made alike by `encode_piece`).
pub async fn join_pieces(
    pieces: &[std::path::PathBuf],
    dest: &Path,
    duration_ms: f64,
    stop: Option<Arc<AtomicBool>>,
) -> Result<(), String> {
    let list = dest.with_extension("join.txt");
    let quoted: String = pieces
        .iter()
        .map(|piece| {
            format!(
                "file '{}'\n",
                piece.to_string_lossy().replace('\'', "'\\''")
            )
        })
        .collect();
    std::fs::write(&list, quoted).map_err(|error| error.to_string())?;
    let argv: Vec<String> = [
        tool("ffmpeg").as_str(),
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "concat",
        "-safe",
        "0",
        "-i",
        &list.to_string_lossy(),
        "-c",
        "copy",
        "-movflags",
        "+faststart",
        "-f",
        "mp4",
        &dest.to_string_lossy(),
    ]
    .iter()
    .map(|part| (*part).to_owned())
    .collect();
    let done = run_ffmpeg(
        argv,
        duration_ms / 4.0,
        stop,
        "FFmpeg couldn't join the preview",
    )
    .await;
    let _ = std::fs::remove_file(&list);
    done
}

async fn encode(
    input: &[String],
    filter: &str,
    tail: &[String],
    dest: &Path,
    duration_ms: f64,
    stop: Option<Arc<AtomicBool>>,
) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut argv: Vec<String> = [
        tool("ffmpeg").as_str(),
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
    ]
    .iter()
    .map(|part| (*part).to_owned())
    .collect();
    argv.extend(input.iter().cloned());
    argv.extend(["-vf".to_owned(), filter.to_owned()]);
    argv.extend(tail.iter().cloned());
    argv.extend(
        [
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "27",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "30",
            "-c:a",
            "aac",
            "-b:a",
            "96k",
            "-movflags",
            "+faststart",
            "-f",
            "mp4",
        ]
        .iter()
        .map(|part| (*part).to_owned()),
    );
    argv.push(dest.to_string_lossy().into_owned());
    run_ffmpeg(
        argv,
        duration_ms * 4.0,
        stop,
        "FFmpeg couldn't make the preview",
    )
    .await
}

/// FFmpeg run in a group of its own (low priority), up to `most_ms` (at least ten minutes); `stop` kills it.
async fn run_ffmpeg(
    argv: Vec<String>,
    most_ms: f64,
    stop: Option<Arc<AtomicBool>>,
    failed: &str,
) -> Result<(), String> {
    let lease = crate::encoder::background(|| {
        stop.as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
    })
    .await
    .map_err(|_| super::jobs::STOPPED.to_owned())?;
    let limit = Duration::from_millis((most_ms as u64).max(600_000));
    let mut command = crate::process::Group::command(&crate::process::low_priority(&argv))
        .map_err(|error| format!("ffmpeg: {error}"))?;
    // Bad input can print a failure per frame. Drain the pipe as the
    // encoder runs so it cannot block on its own diagnostics.
    command
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let mut child =
        crate::process::Group::spawn(command).map_err(|error| format!("ffmpeg: {error}"))?;
    let stderr = child.child().stderr.take();
    let errors = tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut tail = Vec::new();
        if let Some(mut stream) = stderr {
            let mut part = [0u8; 4096];
            while let Ok(len) = stream.read(&mut part) {
                if len == 0 {
                    break;
                }
                tail.extend_from_slice(part.get(..len).unwrap_or_default());
                if tail.len() > 16384 {
                    tail.drain(..tail.len() - 8192);
                }
            }
        }
        String::from_utf8_lossy(&tail).into_owned()
    });
    let started = std::time::Instant::now();
    let mut last = started;
    let mut alone = Duration::ZERO;
    loop {
        if !lease.shared() {
            alone += last.elapsed();
        }
        last = std::time::Instant::now();
        if stop
            .as_ref()
            .is_some_and(|stop| stop.load(Ordering::Acquire))
        {
            child.kill();
            return Err(super::jobs::STOPPED.to_owned());
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => {
                let said = tokio::time::timeout(Duration::from_secs(1), errors)
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default();
                return Err(crate::process::last_line(&said, failed));
            }
            Ok(None)
                if alone > limit
                    || started.elapsed() > limit.saturating_add(Duration::from_secs(3600)) =>
            {
                child.kill();
                return Err("FFmpeg took too long making the preview.".to_owned());
            }
            Ok(None) => tokio::time::sleep(Duration::from_millis(200)).await,
            Err(error) => return Err(format!("ffmpeg: {error}")),
        }
    }
}

/// The footage's loudest sample in each 20 ms (0 to 1), read through FFmpeg in up to four times its length (at least ten
/// minutes). `source` may be a file or an address; `stop` ends it early.
pub async fn peaks(source: String, stop: Option<Arc<AtomicBool>>) -> Result<Vec<f32>, String> {
    let length = streams(Path::new(&source))
        .await
        .map_or(0.0, |found| found.duration_ms);
    let limit = Duration::from_millis(((length * 4.0) as u64).max(600_000));
    let mut argv = vec![tool("ffmpeg")];
    argv.extend(["-hide_banner", "-loglevel", "error"].map(str::to_owned));
    argv.extend(reading(Path::new(&source)));
    argv.extend(["-vn", "-ac", "1", "-ar", "24000", "-f", "s16le", "pipe:1"].map(str::to_owned));
    tokio::task::spawn_blocking(move || read_peaks(&argv, limit, stop.as_deref()))
        .await
        .map_err(|error| format!("reading the sound: {error}"))?
}

/// 24 kHz mono s16: 480 samples a window.
const WINDOW: usize = 480;

fn read_peaks(
    argv: &[String],
    limit: Duration,
    stop: Option<&AtomicBool>,
) -> Result<Vec<f32>, String> {
    use std::io::Read;
    const FAILED: &str = "Could not read the audio.";
    let mut command = crate::process::Group::command(&crate::process::low_priority(argv))
        .map_err(|error| format!("ffmpeg: {error}"))?;
    command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child =
        crate::process::Group::spawn(command).map_err(|error| format!("ffmpeg: {error}"))?;
    let mut sound = child.child().stdout.take().ok_or(FAILED)?;
    // Read on a thread of its own, so a read that never answers still ends with the stop or the limit.
    let (send, heard) = std::sync::mpsc::sync_channel::<Vec<u8>>(64);
    let reading = std::thread::spawn(move || {
        let mut chunk = vec![0_u8; 64 * 1024];
        while let Ok(count) = sound.read(&mut chunk) {
            let Some(bytes) = chunk.get(..count).filter(|bytes| !bytes.is_empty()) else {
                break;
            };
            if send.send(bytes.to_vec()).is_err() {
                break;
            }
        }
    });
    let began = std::time::Instant::now();
    let (mut out, mut held, mut loud, mut filled) = (Vec::new(), None::<u8>, 0_u16, 0_usize);
    let ended = loop {
        if stop.is_some_and(|stop| stop.load(Ordering::Acquire)) {
            break Err(super::jobs::STOPPED.to_owned());
        }
        if began.elapsed() > limit {
            break Err(FAILED.to_owned());
        }
        match heard.recv_timeout(Duration::from_millis(200)) {
            Ok(bytes) => {
                for byte in bytes {
                    let Some(low) = held.take() else {
                        held = Some(byte);
                        continue;
                    };
                    loud = loud.max(i16::from_le_bytes([low, byte]).unsigned_abs());
                    filled += 1;
                    if filled == WINDOW {
                        out.push(f32::from(loud) / 32_768.0);
                        (loud, filled) = (0, 0);
                    }
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break Ok(()),
        }
    };
    drop(heard);
    if ended.is_err() {
        child.kill();
        let _ = reading.join();
        return ended.map(|()| out);
    }
    let _ = reading.join();
    let status = child
        .wait_until(std::time::Instant::now() + Duration::from_secs(20))
        .map_err(|error| format!("ffmpeg: {error}"))?;
    if !status.is_some_and(|status| status.success()) {
        return Err(FAILED.to_owned());
    }
    if filled > 0 {
        out.push(f32::from(loud) / 32_768.0);
    }
    Ok(out)
}

// Dec 18: The Rust port used the unshipped ffprobe to check for truncated footage.
// The last packet may be minutes before a truncated recording's advertised
// duration. Seek to its tail first. Never scan a cloud original over HTTP.
pub(super) async fn playable_ms(path: &Path, claimed: f64) -> f64 {
    if !path.is_file() || claimed <= 2000. {
        return claimed;
    }
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let Ok(info) = edit_engine::probe::info_within(&path, Duration::from_secs(20)) else {
            return claimed;
        };
        let end = |seek: bool| {
            let from = seek.then_some(claimed / 1000. - 2.);
            let deadline =
                std::time::Instant::now() + Duration::from_secs(if seek { 20 } else { 300 });
            info.streams
                .iter()
                .filter_map(|stream| {
                    let limit = deadline.checked_duration_since(std::time::Instant::now())?;
                    edit_engine::probe::packets_end(&path, &stream.index.to_string(), from, limit)
                        .ok()
                        .flatten()
                })
                .map(|seconds| (seconds * 1000.).round())
                .reduce(f64::max)
        };
        if end(true).is_some_and(|ms| ms + 2000. >= claimed) {
            return claimed;
        }
        end(false)
            .filter(|ms| *ms > 0. && *ms + 2000. < claimed)
            .unwrap_or(claimed)
    })
    .await
    .unwrap_or(claimed)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn a_cloud_original_is_read_with_the_systems_certificates_and_a_file_as_it_is() {
        let cloud = super::reading(Path::new("https://cloud.example/a%20b.mp4?sig=1"));
        if let Some(file) = edit_engine::util::certificates() {
            assert!(
                cloud.windows(2).any(|pair| pair == ["-ca_file", file]),
                "{cloud:?}"
            );
        }
        assert_eq!(
            cloud[cloud.len() - 2..],
            ["-i", "https://cloud.example/a%20b.mp4?sig=1"]
        );
        assert_eq!(super::reading(Path::new("/a b.mp4")), ["-i", "/a b.mp4"]);
    }

    #[tokio::test]
    async fn playable_ms_uses_packets_instead_of_an_overstated_duration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sound.wav");
        let Ok(status) = edit_engine::util::ffmpeg_command()
            .args(["-v", "error", "-f", "lavfi", "-i", "sine=duration=3"])
            .arg(&path)
            .status()
        else {
            return;
        };
        assert!(status.success());
        assert_eq!(super::playable_ms(&path, 3000.).await, 3000.);
        assert_eq!(super::playable_ms(&path, 8000.).await, 3000.);
    }
}
