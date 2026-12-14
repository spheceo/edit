//! Where a script's footage comes from (youtube.ts, the part Script mode's core needs): a YouTube link's video id, its
//! title, and the video itself downloaded by yt-dlp (`youtube_auth::ytdlp`: `EDIT_YTDLP`, Edit's own in `<home>/bin`,
//! else one on PATH). A download goes beside its place and is moved in whole, so half a video is never taken for one.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::App;

/// The video id of a YouTube link (watch, youtu.be, shorts, live, embed), or `None`.
pub fn video_id(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url.trim()).ok()?;
    let host = parsed.host_str()?.to_lowercase();
    let host = ["www.", "m.", "music."]
        .iter()
        .find_map(|prefix| host.strip_prefix(prefix))
        .unwrap_or(&host)
        .to_owned();
    let parts: Vec<&str> = parsed
        .path_segments()
        .map(|parts| parts.filter(|part| !part.is_empty()).collect())
        .unwrap_or_default();
    let id = match host.as_str() {
        "youtu.be" => parts.first().map(|part| (*part).to_owned()),
        "youtube.com" | "youtube-nocookie.com" => match parts.first().copied() {
            Some("watch") => parsed
                .query_pairs()
                .find(|(name, _)| name == "v")
                .map(|(_, value)| value.into_owned()),
            Some("shorts" | "live" | "embed" | "v") => parts.get(1).map(|part| (*part).to_owned()),
            _ => None,
        },
        _ => None,
    }?;
    (id.len() == 11
        && id
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || char == '-' || char == '_'))
    .then_some(id)
}

fn binary(app: &App) -> Result<PathBuf, String> {
    crate::youtube_auth::ytdlp(app.store.home())
        .ok_or_else(|| format!("yt-dlp isn't on {} yet.", app.machine))
}

fn base_args() -> Vec<String> {
    ["--ignore-config", "--no-warnings", "--no-playlist"]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// A YouTube video's title, as yt-dlp reads it.
pub async fn title(app: &App, url: &str) -> Result<String, String> {
    let mut argv = vec![binary(app)?.to_string_lossy().into_owned()];
    argv.extend(base_args());
    argv.extend([
        "--skip-download".to_owned(),
        "--print".to_owned(),
        "title".to_owned(),
        url.to_owned(),
    ]);
    let output = crate::process::run_async(argv, Duration::from_secs(90))
        .await
        .map_err(|error| format!("yt-dlp: {error}"))?;
    let said = output.stdout_text();
    let title = said.lines().next().unwrap_or("").trim().to_owned();
    if !output.status.success() || title.is_empty() {
        return Err(crate::process::last_line(
            &output.stderr_text(),
            "yt-dlp couldn't read the video",
        ));
    }
    Ok(title)
}

/// Downloads the YouTube video at `url` to `dest` (an .mp4, at most 1080p): nothing when it's there already. `stop`
/// ends it early. Up to three hours.
pub async fn fetch_video(
    app: &App,
    url: &str,
    dest: &Path,
    on_percent: Option<Arc<dyn Fn(u32) + Send + Sync>>,
    stop: Option<Arc<AtomicBool>>,
) -> Result<(), String> {
    if dest.is_file() && std::fs::metadata(dest).is_ok_and(|meta| meta.len() > 0) {
        return Ok(());
    }
    if video_id(url).is_none() {
        return Err(format!("{url} isn't a YouTube video link."));
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let partial = dest.with_extension("downloading.mp4");
    let _ = std::fs::remove_file(&partial);
    let mut argv = vec![binary(app)?.to_string_lossy().into_owned()];
    argv.extend(base_args());
    argv.extend([
        "--newline".to_owned(),
        "-f".to_owned(),
        "bv*[height<=1080]+ba/b[height<=1080]/b".to_owned(),
        "--merge-output-format".to_owned(),
        "mp4".to_owned(),
        "--no-part".to_owned(),
        "-o".to_owned(),
        partial.to_string_lossy().into_owned(),
        url.to_owned(),
    ]);
    let mut command =
        crate::process::Group::command(&argv).map_err(|error| format!("yt-dlp: {error}"))?;
    let log = partial.with_extension("log");
    let file = std::fs::File::create(&log).map_err(|error| error.to_string())?;
    let errors = file.try_clone().map_err(|error| error.to_string())?;
    command.stdout(file).stderr(errors);
    let mut child =
        crate::process::Group::spawn(command).map_err(|error| format!("yt-dlp: {error}"))?;
    let began = std::time::Instant::now();
    let mut shown = 0;
    let ended = loop {
        if stop
            .as_ref()
            .is_some_and(|stop| stop.load(Ordering::Acquire))
        {
            child.kill();
            break Err(super::jobs::STOPPED.to_owned());
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if began.elapsed() > Duration::from_secs(3 * 3600) => {
                child.kill();
                break Err("yt-dlp took more than three hours.".to_owned());
            }
            Ok(None) => {
                if let Some(report) = &on_percent {
                    let said = std::fs::read_to_string(&log).unwrap_or_default();
                    let percent = said
                        .lines()
                        .rev()
                        .find_map(|line| {
                            let at = line.find('%')?;
                            line.get(..at)?.rsplit(' ').next()?.parse::<f64>().ok()
                        })
                        .map_or(0, |percent| percent.clamp(0.0, 100.0) as u32);
                    if percent != shown {
                        shown = percent;
                        report(percent);
                    }
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Err(error) => break Err(format!("yt-dlp: {error}")),
        }
    };
    let said = std::fs::read_to_string(&log).unwrap_or_default();
    let _ = std::fs::remove_file(&log);
    let landed = match ended {
        Ok(status) if status.success() && partial.is_file() => {
            std::fs::rename(&partial, dest).map_err(|error| error.to_string())
        }
        Ok(_) => Err(crate::process::last_line(
            &said,
            "yt-dlp couldn't download the video",
        )),
        Err(error) => Err(error),
    };
    if landed.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    landed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_video_id_is_read_from_each_kind_of_link() {
        for url in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=10",
            "https://youtu.be/dQw4w9WgXcQ",
            "https://m.youtube.com/shorts/dQw4w9WgXcQ",
            "https://www.youtube.com/live/dQw4w9WgXcQ",
        ] {
            assert_eq!(video_id(url).as_deref(), Some("dQw4w9WgXcQ"), "{url}");
        }
        assert_eq!(video_id("https://example.com/watch?v=dQw4w9WgXcQ"), None);
        assert_eq!(video_id("https://youtube.com/watch?v=short"), None);
    }
}
