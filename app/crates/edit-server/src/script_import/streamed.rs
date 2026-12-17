//! Cut only the requested stretches of a ready cloud recording. Give
//! FFmpeg the server's loopback reader, never a bearer token or a user URL.
//! Keep downloaded excerpts local. Never pass the missing original to import.
use super::{cut_into, excerpt_path, keyframe_before, spans, App, Excerpt, Path, PathBuf, Project};
use crate::cloud_media;
use std::sync::Arc;

pub(super) async fn ready(
    app: &Arc<App>,
    project: &Project,
    file: &str,
    ranges: &[(f64, f64)],
) -> Option<(PathBuf, Vec<Excerpt>)> {
    if ranges.is_empty()
        || app.port() == 0
        || !app.cloud.enabled()
        || !cloud_media::cloud_project(app, &project.id)
        || !cloud_media::drive_id_ok(file)
        || super::script_copy(app, project, file).is_some()
    {
        return None;
    }
    let row = cloud_media::get_record(app, &format!("drive:{file}"))
        .await
        .ok()??;
    let original = cloud_media::ready_original(Some(&row))?;
    if !cloud_media::drive_copy::matching(file, &original) {
        return None;
    }
    let name = original.rsplit('/').next()?;
    if !matches!(
        name.rsplit('.').next()?.to_ascii_lowercase().as_str(),
        "mp4" | "mov" | "m4v"
    ) {
        return None;
    }
    let local = cloud_media::local_path(&app.store.cache_dir(), &original);
    if local.try_exists().unwrap_or(true) {
        return None;
    }
    let head = app.cloud.head(&original).await.ok()??;
    if head.size == 0 || (row.bytes() != 0 && head.size != row.bytes()) {
        return None;
    }
    let url = cloud_media::reader_url(app, &original, name);
    let cuts = read(app, Path::new(&url), &local, ranges, head.size).await?;
    Some((local, cuts))
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
async fn read(
    app: &Arc<App>,
    source: &Path,
    local: &Path,
    ranges: &[(f64, f64)],
    bytes: u64,
) -> Option<Vec<Excerpt>> {
    let info = crate::script::media::streams(source).await.ok()?;
    let duration = info.duration_ms / 1000.;
    let intervals = spans(ranges, duration);
    let used: f64 = intervals.iter().map(|(from, to)| to - from).sum();
    if !info.video
        || !duration.is_finite()
        || duration <= 0.
        || used <= 0.
        || used >= duration * 0.6
    {
        return None;
    }
    let mut cuts = Vec::new();
    for (from, to) in intervals {
        if app
            .cloud_media
            .stopping
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return None;
        }
        let start = keyframe_before(source, from).await.ok()?;
        if start < 0. || start > from + 0.001 || !start.is_finite() {
            return None;
        }
        let path = excerpt_path(local, start, to);
        let _pin = crate::file_pins::pin([&path]);
        let exists = path.try_exists().ok()?;
        if !exists {
            let required = ((bytes as f64) * (to - start) / duration * 1.25).ceil() as u64;
            let owner = Arc::clone(app);
            tokio::task::spawn_blocking(move || {
                crate::cache_cleanup::admit(
                    &owner,
                    &owner.store.cache_dir(),
                    required,
                    "This excerpt",
                    "retry the import",
                )
            })
            .await
            .ok()?
            .ok()?;
            cut_into(source, start, to, &path, true, true).await.ok()?;
        }
        if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
            return None;
        }
        let made = crate::script::media::streams(&path).await.ok()?;
        if !made.video || (info.audio && !made.audio) || made.duration_ms / 1000. + 0.1 < to - start
        {
            // Incomplete cuts must not become candidates for later reuse.
            if !exists {
                let _ = tokio::fs::remove_file(&path).await;
            }
            return None;
        }
        cuts.push(Excerpt {
            path,
            from: start,
            to,
        });
    }
    Some(cuts)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn only_an_excerpt_is_written_when_a_script_needs_a_short_stretch() {
        use axum::{
            http::{HeaderMap, StatusCode},
            routing::get,
            Router,
        };
        let house = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(house.path())).unwrap();
        let movie = house.path().join("recording.mp4");
        assert!(std::process::Command::new(super::super::tool("ffmpeg"))
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=96x64:rate=10:duration=80",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=80",
                "-g",
                "10",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-c:a",
                "aac",
                "-movflags",
                "+faststart"
            ])
            .arg(&movie)
            .status()
            .unwrap()
            .success());
        let content = Arc::new(std::fs::read(&movie).unwrap());
        let length = content.len();
        let router = Router::new().route(
            "/recording.mp4",
            get(move |headers: HeaderMap| {
                let data = content.clone();
                async move {
                    let begin = headers
                        .get("range")
                        .and_then(|h| h.to_str().ok())
                        .and_then(|r| r.strip_prefix("bytes="))
                        .and_then(|r| r.split_once('-'))
                        .and_then(|(a, _)| a.parse::<usize>().ok())
                        .unwrap_or(0);
                    let part = data.get(begin..).unwrap_or_default().to_vec();
                    (
                        StatusCode::PARTIAL_CONTENT,
                        [
                            (
                                "content-range",
                                format!("bytes {begin}-{}/{length}", length - 1),
                            ),
                            ("accept-ranges", "bytes".to_owned()),
                        ],
                        part,
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/recording.mp4", listener.local_addr().unwrap());
        let serving = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let dest = house.path().join("cloud/video.mp4");
        let made = read(&app, Path::new(&url), &dest, &[(40., 42.)], length as u64)
            .await
            .unwrap();
        let one = made.first().unwrap();
        assert!(one.path.is_file() && !dest.exists());
        assert!(one.from <= 30.001 && one.to >= 52.);
        assert!(
            read(&app, Path::new(&url), &dest, &[(0., 79.)], length as u64)
                .await
                .is_none()
        );
        serving.abort();
    }
}
