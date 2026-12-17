// Cache video-only pieces by the exporter's frame hash. Join them with the
// current export's audio so a sound-only fix never reuses an old soundtrack.
use super::{ffmpeg, run_tool, Arc, Path, Stop, TOOL_MOST};
use std::sync::atomic::Ordering;

async fn encode(
    mut args: Vec<String>,
    output: &Path,
    hardware: bool,
    stop: &Arc<Stop>,
) -> Result<(), String> {
    let partial = output.with_extension("partial.mp4");
    let codec = if hardware {
        &["-c:v", "h264_videotoolbox", "-b:v", "3M"][..]
    } else {
        &["-c:v", "libx264", "-preset", "veryfast", "-crf", "26"][..]
    };
    args.extend(codec.iter().map(|s| s.to_string()));
    finish(args, &partial, output, stop).await
}

async fn finish(
    mut args: Vec<String>,
    partial: &Path,
    output: &Path,
    stop: &Arc<Stop>,
) -> Result<(), String> {
    args.push(partial.to_string_lossy().into_owned());
    let result = run_tool(args, stop, TOOL_MOST)
        .await
        .and_then(|_| std::fs::rename(partial, output).map_err(|e| e.to_string()));
    if result.is_err() {
        let _ = std::fs::remove_file(partial);
    }
    result
}

fn command() -> Vec<String> {
    vec![
        ffmpeg(),
        "-v".into(),
        "error".into(),
        "-nostdin".into(),
        "-y".into(),
    ]
}

pub(super) async fn whole(
    source: &Path,
    dest: &Path,
    stop: &Arc<Stop>,
    hardware: bool,
) -> Result<(), String> {
    let mut args = command();
    args.extend(
        [
            "-i",
            &source.to_string_lossy(),
            "-vf",
            "scale=-2:720",
            "-map_chapters",
            "-1",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-movflags",
            "+faststart",
        ]
        .map(String::from),
    );
    if hardware && cfg!(target_os = "macos") && encode(args.clone(), dest, true, stop).await.is_ok()
    {
        return Ok(());
    }
    if stop.flag.load(Ordering::Acquire) {
        return Err("the share was cancelled".into());
    }
    encode(args, dest, false, stop).await
}

pub(super) async fn pieces(
    folder: &Path,
    source: &Path,
    dest: &Path,
    stop: &Arc<Stop>,
) -> Result<bool, String> {
    let Some(last) = crate::export_bar::last_chunks(folder) else {
        return Ok(false);
    };
    if last.output != source
        || source.metadata().map(|m| m.len()).ok() != Some(last.size)
        || last.fps <= 0.0
    {
        return Ok(false);
    }
    let hardware = cfg!(target_os = "macos");
    // Never concatenate pieces made by incompatible encoders.
    let dir = folder
        .join("review")
        .join(if hardware { "vt" } else { "x264" });
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut list = String::new();
    let mut at = 0i64;
    let mut keep = std::collections::HashSet::new();
    for (key, start, frames) in last.chunks {
        if stop.flag.load(Ordering::Acquire) {
            return Err("the share was cancelled".into());
        }
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            || frames <= 0
            || start != at
        {
            return Ok(false);
        }
        at = at.saturating_add(frames);
        let name = format!("{key}.mp4");
        let piece = dir.join(&name);
        if !piece.is_file() {
            let mut args = command();
            args.extend(
                [
                    "-ss",
                    &format!("{:.6}", start as f64 / last.fps),
                    "-i",
                    &source.to_string_lossy(),
                    "-frames:v",
                    &frames.to_string(),
                    "-an",
                    "-map_chapters",
                    "-1",
                    "-vf",
                    "scale=-2:720",
                ]
                .map(String::from),
            );
            encode(args, &piece, hardware, stop).await?;
        }
        list.push_str(&format!("file '{name}'\n"));
        keep.insert(name);
    }
    let manifest = dir.join("pieces.txt");
    std::fs::write(&manifest, list).map_err(|e| e.to_string())?;
    let mut args = command();
    args.extend(
        [
            "-f",
            "concat",
            "-i",
            &manifest.to_string_lossy(),
            "-i",
            &source.to_string_lossy(),
            "-map",
            "0:v:0",
            "-map",
            "1:a:0?",
            "-map_chapters",
            "-1",
            "-c:v",
            "copy",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-movflags",
            "+faststart",
        ]
        .map(String::from),
    );
    finish(args, &dest.with_extension("partial.mp4"), dest, stop).await?;
    for path in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = path.file_name();
        if name
            .to_str()
            .is_some_and(|s| s.ends_with(".mp4") && !keep.contains(s))
        {
            let _ = std::fs::remove_file(path.path());
        }
    }
    Ok(true)
}
