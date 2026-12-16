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

/// The 480p preview of `source` at `dest`: 30 fps H.264 and AAC, moov first. Up to four times the footage's length
/// (at least ten minutes); `stop` ends it early.
pub async fn encode_proxy(
    source: &Path,
    dest: &Path,
    duration_ms: f64,
    stop: Option<Arc<AtomicBool>>,
) -> Result<(), String> {
    let source = source.to_string_lossy().into_owned();
    let input = vec!["-i".to_owned(), source];
    encode(&input, "scale=-2:480,fps=30", &[], dest, duration_ms, stop).await
}

/// One recording's piece of a joined preview: 854×480 (letterboxed), 30 fps, stereo 48 kHz, so pieces join without
/// encoding again; a recording with no picture plays over black.
pub async fn encode_piece(
    source: &Path,
    dest: &Path,
    found: &Streams,
    stop: Option<Arc<AtomicBool>>,
) -> Result<(), String> {
    let source = source.to_string_lossy().into_owned();
    let seconds = format!("{:.3}", (found.duration_ms / 1000.0).max(0.1));
    let mut input: Vec<String> = Vec::new();
    let mut maps: Vec<String> = Vec::new();
    if found.video {
        input.extend(["-i".to_owned(), source]);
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
                "-i",
            ]
            .iter()
            .map(|part| (*part).to_owned()),
        );
        input.push(source);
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
    let limit = Duration::from_millis((most_ms as u64).max(600_000));
    let mut command = crate::process::Group::command(&crate::process::low_priority(&argv))
        .map_err(|error| format!("ffmpeg: {error}"))?;
    // Only errors are said (`-loglevel error`), so the pipe never fills while it runs.
    command
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let mut child =
        crate::process::Group::spawn(command).map_err(|error| format!("ffmpeg: {error}"))?;
    let began = std::time::Instant::now();
    loop {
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
                let mut said = String::new();
                if let Some(mut stderr) = child.child().stderr.take() {
                    use std::io::Read;
                    let _ = stderr.read_to_string(&mut said);
                }
                return Err(crate::process::last_line(&said, failed));
            }
            Ok(None) if began.elapsed() > limit => {
                child.kill();
                return Err("FFmpeg took too long making the preview.".to_owned());
            }
            Ok(None) => tokio::time::sleep(Duration::from_millis(200)).await,
            Err(error) => return Err(format!("ffmpeg: {error}")),
        }
    }
}
