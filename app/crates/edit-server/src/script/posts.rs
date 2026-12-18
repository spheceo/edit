//! Short videos from the post sites accepted by the script importer (posts.ts).
//! Never borrow a personal login. Keep only a complete, successful download.
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, LazyLock, Weak},
    time::{Duration, Instant},
};

use super::preview::{post_canonical, post_site};
use crate::{process::Group, App};

const MAX_BYTES: u64 = 800 * 1024 * 1024;
const PICTURES: &str = "That post is pictures only, with no video to play.";
const LOGIN: &str = "That post is only shown to someone signed in to ";

/// Private or picture-only posts need a replacement or an explicit skip.
pub fn needs_person(error: &str) -> bool {
    error.starts_with(PICTURES) || error.starts_with(LOGIN)
}

fn site(url: &str) -> &str {
    post_site(url)
        .and_then(|site| site.split('.').next())
        .unwrap_or("post")
}

pub fn name_of(url: &str) -> String {
    let id = reqwest::Url::parse(url)
        .ok()
        .and_then(|parsed| {
            parsed
                .path_segments()?
                .rfind(|part| !part.is_empty())
                .map(|part| {
                    part.chars()
                        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                        .take(128)
                        .collect::<String>()
                })
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "post".into());
    format!("{} {id}", site(url))
}

fn failure(url: &str, stderr: &str) -> String {
    let why = stderr
        .lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix("ERROR:"))
        .unwrap_or("the download failed or timed out")
        .trim();
    let why = why
        .strip_prefix('[')
        .and_then(|text| text.split_once(']'))
        .map_or(why, |(_, text)| text.trim());
    let lower = why.to_ascii_lowercase();
    if ["no video in this post", "no video formats found"]
        .iter()
        .any(|part| lower.contains(part))
    {
        format!("{PICTURES} Go on without it (the edit can show it as a screenshot), or give another link.")
    } else if [
        "empty media response",
        "login required",
        "log in",
        "cookies",
    ]
    .iter()
    .any(|part| lower.contains(part))
    {
        format!(
            "{LOGIN}{}. Go on without it, or give another link to the same video.",
            site(url)
        )
    } else {
        format!(
            "{}: {}",
            name_of(url),
            why.chars().take(300).collect::<String>()
        )
    }
}

fn canonical(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.port().is_some() {
        return None;
    }
    post_canonical(url)
}

fn args(url: &str) -> Vec<String> {
    let mut out = [
        "--ignore-config",
        "--no-warnings",
        "--no-progress",
        "--socket-timeout",
        "20",
        "-f",
        "bv*+ba/b",
        "--merge-output-format",
        "mp4",
        "--max-filesize",
        "800M",
    ]
    .map(str::to_owned)
    .to_vec();
    // Only the numeric carousel index survives canonicalization.
    if let Some((_, index)) = url.split_once("?img_index=") {
        out.extend(["--playlist-items".into(), index.into()]);
    } else {
        out.push("--no-playlist".into());
    }
    out
}

/// Exclude .part, .f137.mp4 and other unmerged files, empty files and links.
async fn finished(dir: &Path, key: &str) -> Option<PathBuf> {
    let mut entries = tokio::fs::read_dir(dir).await.ok()?;
    while let Some(entry) = entries.next_entry().await.ok()? {
        let path = entry.path();
        if path.file_stem().and_then(|s| s.to_str()) != Some(key) {
            continue;
        }
        let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
            continue;
        };
        if !edit_engine::media::VIDEO_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) {
            continue;
        }
        if tokio::fs::symlink_metadata(&path)
            .await
            .is_ok_and(|meta| meta.is_file() && (1..=MAX_BYTES).contains(&meta.len()))
        {
            return Some(path);
        }
    }
    None
}

type Gate = tokio::sync::Mutex<()>;

fn gate(path: PathBuf) -> Arc<Gate> {
    static LOCKS: LazyLock<parking_lot::Mutex<HashMap<PathBuf, Weak<Gate>>>> =
        LazyLock::new(Default::default);
    let mut locks = LOCKS.lock();
    locks.retain(|_, lock| lock.strong_count() > 0);
    let gate = locks.get(&path).and_then(Weak::upgrade).unwrap_or_default();
    locks.insert(path, Arc::downgrade(&gate));
    gate
}

/// A second request for the same canonical post reuses the completed file.
pub async fn download(app: &Arc<App>, url: &str, dir: &Path) -> Result<PathBuf, String> {
    let binary = crate::youtube_auth::download_binary(app.store.home()).await;
    download_using(url, dir, || {
        binary.ok_or_else(|| format!("yt-dlp isn't on {} yet.", app.machine))
    })
    .await
}

async fn download_using(
    url: &str,
    dir: &Path,
    binary: impl FnOnce() -> Result<PathBuf, String>,
) -> Result<PathBuf, String> {
    let url = canonical(url).ok_or("That link isn't a supported HTTPS video post.")?;
    let key = format!("{:x}", crate::wyhash::hash(url.as_bytes()));
    let gate = gate(dir.join(&key));
    let _held = gate.lock().await;
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(path) = finished(dir, &key).await {
        return Ok(path);
    }
    let binary = binary()?;
    let temp = tempfile::tempdir_in(dir).map_err(|e| e.to_string())?;
    let log = temp.path().join("errors.log");
    let errors = std::fs::File::create(&log).map_err(|e| e.to_string())?;
    let mut command = Command::new(binary);
    command
        .args(crate::youtube_auth::runtime_args())
        .args(args(&url))
        .arg("-o")
        .arg(temp.path().join(format!("{key}.%(ext)s")))
        .arg("--")
        .arg(&url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(errors);
    // Owning the process group here also ends yt-dlp and ffmpeg if the import is cancelled.
    let mut child = Group::spawn(command).map_err(|e| format!("yt-dlp: {e}"))?;
    let began = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            if status.success() {
                if let Some(file) = finished(temp.path(), &key).await {
                    let dest = dir.join(file.file_name().ok_or("No video file name")?);
                    tokio::fs::rename(file, &dest)
                        .await
                        .map_err(|e| e.to_string())?;
                    return Ok(dest);
                }
            }
            return Err(failure(
                &url,
                &tokio::fs::read_to_string(log).await.unwrap_or_default(),
            ));
        }
        if began.elapsed() >= Duration::from_secs(300) {
            return Err(format!("{}: the download timed out", name_of(&url)));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_post_sites_and_numeric_carousel_indices_are_used() {
        let url = canonical("https://www.instagram.com/p/DU6q9WeEjRX/?s=20&img_index=3#tracking")
            .unwrap();
        assert_eq!(name_of(&url), "instagram DU6q9WeEjRX");
        assert!(args(&url).ends_with(&["--playlist-items".into(), "3".into()]));
        let bad = canonical("https://www.instagram.com/p/video/?img_index=1,2").unwrap();
        assert_eq!(args(&bad).last().unwrap(), "--no-playlist");
        for bad in [
            "https://x.com.evil.example/",
            "http://x.com/",
            "https://login@x.com/",
            "https://x.com:8443/",
        ] {
            assert!(canonical(bad).is_none());
        }
    }

    #[tokio::test]
    async fn a_cached_post_is_one_finished_video() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.f137.mp4", "a.mp4.part", "a.jpg", "ab.mp4"] {
            std::fs::write(dir.path().join(name), b"not final").unwrap();
        }
        std::fs::write(dir.path().join("a.mp4"), b"").unwrap();
        assert!(finished(dir.path(), "a").await.is_none());
        let final_path = dir.path().join("a.webm");
        std::fs::write(&final_path, b"ready").unwrap();
        assert_eq!(finished(dir.path(), "a").await, Some(final_path));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_post_is_published_only_on_success_and_fetched_once() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let tool = home.path().join("test-downloader");
        std::fs::write(
            &tool,
            r#"#!/bin/sh
set -eu
test "$1" = "--ignore-config"
while [ "$1" != "-o" ]; do shift; done
out=$(printf "%s" "$2" | sed 's/%(ext)s$/webm/')
printf "ready" > "$out"
case "$4" in
   *private*) echo "ERROR: Login required" >&2; exit 1 ;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700)).unwrap();
        let folder = home.path().join("posts");
        let error = download_using("https://vimeo.com/private", &folder, || Ok(tool.clone()))
            .await
            .unwrap_err();
        assert!(needs_person(&error));
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
        let url = "https://vimeo.com/123";
        let path = download_using(url, &folder, || Ok(tool.clone()))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"ready");
        let again = download_using("https://vimeo.com/123?s=20", &folder, || {
            Err("unexpected second download".into())
        })
        .await
        .unwrap();
        assert_eq!(again, path);
    }

    #[test]
    fn a_private_or_image_only_post_needs_the_person() {
        let url = "https://www.instagram.com/p/example/";
        for message in [
            "ERROR: [Instagram] No video in this post",
            "ERROR: Login required",
        ] {
            assert!(needs_person(&failure(url, message)));
        }
        assert!(!needs_person(&failure(url, "ERROR: connection timed out")));
    }
}
