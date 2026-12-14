//! A script's footage as FFmpeg sees it (script/media.ts, the part Script mode's core needs): what a file holds
//! (`streams`, from ffprobe) and its 480p preview (`encode_proxy`, libx264, the import's settings). Each runs off the
//! server's thread with a timeout that grows with the footage, and stops when its job is stopped.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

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

/// What `path` holds, from ffprobe; an error when it can't be read as footage.
pub async fn streams(path: &Path) -> Result<Streams, String> {
    let argv = vec![
        tool("ffprobe"),
        "-v".to_owned(),
        "error".to_owned(),
        "-show_entries".to_owned(),
        "stream=codec_type:format=duration".to_owned(),
        "-of".to_owned(),
        "json".to_owned(),
        path.to_string_lossy().into_owned(),
    ];
    let output = crate::process::run_async(argv, Duration::from_secs(60))
        .await
        .map_err(|error| format!("ffprobe: {error}"))?;
    if !output.status.success() {
        return Err(crate::process::last_line(
            &String::from_utf8_lossy(&output.stderr),
            "ffprobe couldn't read it",
        ));
    }
    let found: Value = serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())?;
    let kinds: Vec<&str> = found
        .get("streams")
        .and_then(Value::as_array)
        .map(|all| {
            all.iter()
                .filter_map(|one| one.get("codec_type").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    let seconds = found
        .get("format")
        .and_then(|format| format.get("duration"))
        .and_then(|duration| {
            duration
                .as_str()
                .and_then(|text| text.parse::<f64>().ok())
                .or_else(|| duration.as_f64())
        })
        .unwrap_or(0.0);
    Ok(Streams {
        video: kinds.contains(&"video"),
        audio: kinds.contains(&"audio"),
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
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let argv: Vec<String> = [
        tool("ffmpeg").as_str(),
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-i",
        &source.to_string_lossy(),
        "-vf",
        "scale=-2:480,fps=30",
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
        &dest.to_string_lossy(),
    ]
    .iter()
    .map(|part| (*part).to_owned())
    .collect();
    let limit = Duration::from_millis(((duration_ms * 4.0) as u64).max(600_000));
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
                return Err(crate::process::last_line(
                    &said,
                    "FFmpeg couldn't make the preview",
                ));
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
