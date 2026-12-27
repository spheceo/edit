// Cache video-only pieces by the exporter's frame hash. Join them with the
// current export's audio so a sound-only fix never reuses an old soundtrack.
use super::{ffmpeg, run_tool_reporting, Arc, Path, Stop, TOOL_MOST};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

#[derive(Clone)]
pub(super) struct Progress {
    pub app: std::sync::Weak<crate::App>,
    pub project: String,
    pub duration: f64,
}

impl Progress {
    pub fn update(&self, seconds: f64) {
        if self.duration <= 0. || !seconds.is_finite() {
            return;
        }
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let percent = (100. * seconds / self.duration).clamp(0., 99.).floor();
        let mut shares = app.reviews.sharing.lock();
        if let Some(line) = shares.get_mut(&self.project) {
            if line != "cancelling" {
                *line = format!("making the review copy {percent}%");
            }
        }
        drop(shares);
        app.jobs.beat(&super::share_key(&self.project));
    }
}

/// Whether pieces are made by VideoToolbox. Pieces made by incompatible encoders are never put together.
pub(super) const HARDWARE: bool = cfg!(target_os = "macos");

/// Where a chunk folder keeps its review pieces.
pub(super) fn pieces_dir(folder: &Path) -> PathBuf {
    folder
        .join("review")
        .join(if HARDWARE { "vt" } else { "x264" })
}

/// One chunk's piece: `frames` of `source` from `at` seconds in (its own file's start, with none).
pub(super) async fn piece(
    source: &Path,
    at: Option<f64>,
    frames: i64,
    piece: &Path,
    behind: bool,
    stop: &Arc<Stop>,
) -> Result<(), String> {
    let mut args = command();
    if let Some(at) = at {
        args.extend(["-ss".to_owned(), format!("{at:.6}")]);
    }
    args.extend(
        [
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
    if behind {
        args = crate::process::low_priority(&args);
    }
    encode(args, piece, HARDWARE, stop, None).await
}

async fn encode(
    mut args: Vec<String>,
    output: &Path,
    hardware: bool,
    stop: &Arc<Stop>,
    progress: Option<&Progress>,
) -> Result<(), String> {
    let partial = output.with_extension("partial.mp4");
    let codec = if hardware {
        &["-c:v", "h264_videotoolbox", "-b:v", "3M"][..]
    } else {
        &["-c:v", "libx264", "-preset", "veryfast", "-crf", "26"][..]
    };
    args.extend(codec.iter().map(|s| s.to_string()));
    finish(args, &partial, output, stop, progress).await
}

pub(super) async fn finish(
    mut args: Vec<String>,
    partial: &Path,
    output: &Path,
    stop: &Arc<Stop>,
    progress: Option<&Progress>,
) -> Result<(), String> {
    if progress.is_some() {
        args.extend(["-progress".to_owned(), "pipe:1".to_owned()]);
    }
    args.push(partial.to_string_lossy().into_owned());
    let result = run_tool_reporting(args, stop, TOOL_MOST, progress.cloned())
        .await
        .and_then(|_| std::fs::rename(partial, output).map_err(|e| e.to_string()));
    if result.is_err() {
        let _ = std::fs::remove_file(partial);
    }
    result
}

pub(super) fn command() -> Vec<String> {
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
    progress: Option<&Progress>,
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
    if hardware
        && cfg!(target_os = "macos")
        && encode(args.clone(), dest, true, stop, progress)
            .await
            .is_ok()
    {
        return Ok(());
    }
    if stop.flag.load(Ordering::Acquire) {
        return Err("the share was cancelled".into());
    }
    encode(args, dest, false, stop, progress).await
}

/// Concatenating without re-encoding uses the first piece's SPS/PPS for
/// every frame. Even two hardware encodes can differ after a system update.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Setup {
    codec: Option<String>,
    profile: Option<String>,
    level: Option<i64>,
    width: Option<u32>,
    height: Option<u32>,
    pixels: Option<String>,
    extra: Vec<u8>,
}

fn setup_of(path: &Path) -> Result<Setup, String> {
    let info = edit_engine::probe::info(path)?;
    let video = info
        .selected("v:0")
        .ok_or("a review piece has no picture")?;
    let extra =
        edit_engine::probe::picture_setup(path)?.ok_or("a review piece has no codec setup")?;
    Ok(Setup {
        codec: video.codec.clone(),
        profile: video.profile.clone(),
        level: video.level,
        width: video.width,
        height: video.height,
        pixels: video.pix_fmt.clone(),
        extra,
    })
}

/// Keep the common setup, preferring the first on ties.
fn odd_pieces(setups: &[Setup]) -> Vec<usize> {
    let mut counts = HashMap::new();
    for setup in setups {
        *counts.entry(setup).or_insert(0usize) += 1;
    }
    let common = setups.iter().rev().max_by_key(|setup| counts.get(*setup));
    setups
        .iter()
        .enumerate()
        .filter_map(|(i, setup)| (Some(setup) != common).then_some(i))
        .collect()
}

pub(super) fn check_pieces(paths: &[PathBuf], stop: &Stop) -> Result<(), String> {
    let mut setups = Vec::with_capacity(paths.len());
    for piece in paths {
        if stop.flag.load(Ordering::Acquire) {
            return Err("the share was cancelled".into());
        }
        setups.push(setup_of(piece)?);
    }
    let odd = odd_pieces(&setups);
    if odd.is_empty() {
        return Ok(());
    }
    // A whole copy is made now. Only incompatible cached pieces need to
    // be regenerated on a later share.
    for path in odd.iter().filter_map(|index| paths.get(*index)) {
        let _ = std::fs::remove_file(path);
    }
    Err(format!(
        "{} of {} pieces were encoded unlike the rest",
        odd.len(),
        paths.len()
    ))
}

pub(super) async fn pieces(
    folder: &Path,
    source: &Path,
    dest: &Path,
    stop: &Arc<Stop>,
    progress: Option<&Progress>,
) -> Result<bool, String> {
    let Some(last) = crate::export_bar::last_chunks(folder) else {
        return Ok(false);
    };
    if last.output != source
        || !crate::drives::settled(source).await
        || tokio::fs::metadata(source).await.map(|m| m.len()).ok() != Some(last.size)
        || last.fps <= 0.0
    {
        return Ok(false);
    }
    let dir = pieces_dir(folder);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut list = String::new();
    let mut pieces = Vec::new();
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
        let file = dir.join(&name);
        if !file.is_file() {
            piece(
                source,
                Some(start as f64 / last.fps),
                frames,
                &file,
                false,
                stop,
            )
            .await?;
        }
        list.push_str(&format!("file '{name}'\n"));
        keep.insert(name);
        pieces.push(file);
        if let Some(progress) = progress {
            progress.update(at as f64 / last.fps);
        }
    }
    if pieces.is_empty() {
        return Ok(false);
    }
    let stopping = Arc::clone(stop);
    tokio::task::spawn_blocking(move || check_pieces(&pieces, &stopping))
        .await
        .map_err(|error| error.to_string())??;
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
    finish(args, &dest.with_extension("partial.mp4"), dest, stop, None).await?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_must_match_codec_setup_even_with_identical_dimensions() {
        let piece = Setup {
            codec: Some("h264".into()),
            profile: Some("High".into()),
            level: Some(31),
            width: Some(1280),
            height: Some(720),
            pixels: Some("yuv420p".into()),
            extra: vec![1, 100, 0, 31],
        };
        let other = Setup {
            extra: vec![1, 100, 12, 31],
            ..piece.clone()
        };
        assert!(odd_pieces(&[]).is_empty());
        assert_eq!(
            odd_pieces(&[other.clone(), piece.clone(), piece.clone()]),
            vec![0]
        );
        assert_eq!(odd_pieces(&[piece.clone(), other]), vec![1]);
        assert!(odd_pieces(&[piece.clone(), piece]).is_empty());
    }
}
