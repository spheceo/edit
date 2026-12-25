//! Share padded YouTube excerpts by source and millisecond span. A ready range needs only a
//! probe. Otherwise seek the registered original, or ask YouTube for just this section.
//! Project origins use seconds, independently of the registry's millisecond keys.
use super::*;
use crate::{cloud_media as cloud, script_import::Excerpt};
use edit_core::CloudMedia;
use std::time::Duration;

fn span_key(from: f64, to: f64) -> String {
    format!(
        "{}-{}",
        (from * 1000.).round() as u64,
        (to * 1000.).round() as u64
    )
}

fn spans(ranges: &[(f64, f64)]) -> Vec<(f64, f64)> {
    // Merging a chain of nearby picks can exceed YouTube's ten-minute section limit.
    // Split between picks so a requested scene never straddles two files.
    let mut sorted = ranges.to_vec();
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut result = Vec::new();
    let mut group = Vec::new();
    for range in sorted {
        group.push(range);
        let merged = crate::script_import::spans(&group, f64::MAX);
        if !matches!(merged.as_slice(), [(from,to)] if to - from <= 600.) {
            group.pop();
            result.extend(crate::script_import::spans(&group, f64::MAX));
            group.clear();
            group.push(range);
        }
    }
    result.extend(crate::script_import::spans(&group, f64::MAX));
    result
}

async fn download(
    app: &App,
    id: &str,
    whole: Option<&str>,
    from: f64,
    to: f64,
    path: &Path,
) -> Result<(), String> {
    if let Some(key) = whole {
        let mut command = tokio::process::Command::from(edit_engine::util::ffmpeg_command());
        command
            .kill_on_drop(true)
            .args([
                "-nostdin",
                "-loglevel",
                "error",
                "-ss",
                &from.to_string(),
                "-i",
                &cloud::reader_url(app, key, "original.mp4"),
                "-t",
                &(to - from).to_string(),
                "-map",
                "0:v:0",
                "-map",
                "0:a?",
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-crf",
                "17",
                "-c:a",
                "aac",
                "-movflags",
                "+faststart",
            ])
            .arg(path);
        let result = tokio::time::timeout(Duration::from_secs(600), command.output())
            .await
            .map_err(|_| "cutting the cloud excerpt timed out")?
            .map_err(|e| e.to_string())?;
        if !result.status.success() {
            return Err("couldn't cut the excerpt from the cloud original".into());
        }
    } else {
        let ffmpeg = crate::config::tool("ffmpeg");
        let section = format!("*{from}-{to}");
        let mut args = vec![
            "--no-playlist",
            "--no-progress",
            "--download-sections",
            &section,
            "--force-keyframes-at-cuts",
            "-f",
            "bv*[ext=mp4]+ba[ext=m4a]/b[ext=mp4]",
            "--merge-output-format",
            "mp4",
            "-o",
            path.to_str().ok_or("invalid scratch path")?,
        ];
        if Path::new(&ffmpeg).is_absolute() {
            args.extend([
                "--ffmpeg-location",
                ffmpeg.to_str().ok_or("invalid ffmpeg path")?,
            ]);
        }
        let runtime = crate::youtube_auth::runtime_args();
        args.extend(runtime.iter().map(String::as_str));
        from_youtube(app, id, &args).await?;
    }
    Ok(())
}

/// The longest a range waits here for YouTube to let up: past it the agent does the rest of the edit meanwhile.
const LET_UP: Duration = Duration::from_secs(3 * 60);

/// One section of a video from YouTube. Turned away, it asks again after a moment, then a minute, then two (#244: a
/// whole batch was given up on the first refusal); when YouTube won't let up that soon, it says when to ask again. A
/// video that can't be had says why, and what would get it. As footage's downloads, Chrome's sign-in is the last way in.
async fn from_youtube(app: &App, id: &str, args: &[&str]) -> Result<(), String> {
    use crate::ideas::youtube;
    let mut given: Vec<String> = ["--no-warnings", "--socket-timeout", "20"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    given.extend(args.iter().map(|arg| (*arg).to_owned()));
    let mut retry = youtube::Retry::new();
    let began = std::time::Instant::now();
    loop {
        let refused =
            match youtube::ask_signed_in_last(app, id, &given, |asked| asked.code == 0, None).await
            {
                Ok(_) => return Ok(()),
                Err(refused) => refused,
            };
        if !refused.retryable() {
            return Err(youtube::with_way_in(app.store.home(), refused.message).await);
        }
        let left = youtube::cooldown_left();
        // Through the proxy it's soon asked from other addresses, over and over: for as long as a round may wait in all.
        let proxied = !youtube::proxy_url(app).await.is_empty();
        let over = proxied && began.elapsed() > LET_UP;
        let wait = retry.next(left, proxied).map(Duration::from_millis);
        let Some(wait) = wait.filter(|wait| *wait <= LET_UP && !over) else {
            let at = left.max(Duration::from_secs(10 * 60));
            return Err(later(crate::files::now_ms() + at.as_millis() as u64));
        };
        crate::diag::warn(
            "youtube",
            &format!(
                "{id}: a B-roll range was refused; asking again in {} s",
                wait.as_secs()
            ),
        );
        tokio::time::sleep(wait).await;
    }
}

/// What a range YouTube won't give now says.
fn later(at: u64) -> String {
    format!(
        "YouTube is turning downloads away for now, which passes: go on with the rest of the edit and ask for this range again after {}",
        crate::ideas::youtube::retry_at(at)
    )
}

async fn one(
    app: &Arc<App>,
    id: &str,
    whole: Option<&str>,
    from: f64,
    to: f64,
) -> Result<cloud::Made, String> {
    let span = span_key(from, to);
    let source = format!("youtube:{id}#{span}");
    // Bound concurrency and recheck the registry after another request publishes the same range.
    static SLOTS: [tokio::sync::Mutex<()>; 2] = [const { tokio::sync::Mutex::const_new(()) }; 2];
    let _slot = SLOTS
        .get(source.bytes().fold(0u8, |a, b| a ^ b) as usize % SLOTS.len())
        .ok_or("no download slot")?
        .lock()
        .await;
    let record = cloud::get_record(app, &source).await?;
    let original = cloud::ready_original(record.as_ref());
    let proxy = cloud::ready_proxy(record.as_ref());
    if let (Some(record), Some(original), Some(proxy)) = (&record, &original, proxy) {
        let path = PathBuf::from(cloud::reader_url(app, original, &record.name));
        let probe = blocking(move || edit_engine::media::probe(&path)).await?;
        return Ok(cloud::Made {
            path: cloud::playback_path(&proxy, app.port()),
            name: record.name.clone(),
            probe,
            cloud: Some(CloudMedia {
                source,
                original: original.clone(),
                proxy: Some(proxy),
                size: record.bytes(),
            }),
        });
    }
    let cache = app.store.cache_dir();
    let scratch = blocking(move || {
        tempfile::tempdir_in(cloud::scratch_dir(&cache)?).map_err(|e| e.to_string())
    })
    .await?;
    let name = format!("{id}-{span}.mp4");
    let path = scratch.path().join(&name);
    if let Some(key) = &original {
        cloud::fetch_key(app, key, &path).await?;
    } else {
        download(app, id, whole, from, to, &path).await?;
    }
    let file = path.clone();
    let (probe, size) = blocking(move || {
        Ok((
            edit_engine::media::probe(&file)?,
            std::fs::metadata(file).map_err(|e| e.to_string())?.len(),
        ))
    })
    .await?;
    let original = record
        .as_ref()
        .map(|r| r.original_key.clone())
        .filter(|k| crate::cloud::valid_key(k))
        .unwrap_or_else(|| format!("edit/excerpts/youtube/{id}/{span}.mp4"));
    let proxy = cloud::proxy_key(&source).ok_or("no excerpt proxy key")?;
    let copy = cloud::put_back(
        app,
        &path,
        &probe,
        &CloudMedia {
            source,
            original,
            proxy: Some(proxy),
            size,
        },
        &name,
    )
    .await?;
    let path = cloud::playback_path(
        copy.proxy.as_deref().ok_or("no excerpt proxy key")?,
        app.port(),
    );
    Ok(cloud::Made {
        path,
        name,
        probe,
        cloud: Some(copy),
    })
}

pub(crate) async fn import(
    app: &Arc<App>,
    project: &str,
    id: &str,
    ranges: &[(f64, f64)],
) -> Result<(Vec<Excerpt>, Vec<String>), String> {
    if !app.cloud.enabled() {
        return Err("B-roll sourcing needs cloud storage; sign in to Edit".into());
    }
    if !cloud::youtube_id_ok(id) {
        return Err("not a YouTube source".into());
    }
    let file = format!("youtube:{id}");
    let whole = cloud::get_record(app, &file).await?;
    let original = cloud::ready_original(whole.as_ref());
    let mut cut = Vec::new();
    let mut items = Vec::new();
    for (from, to) in spans(ranges) {
        let item = one(app, id, original.as_deref(), from, to).await?;
        cut.push(Excerpt {
            path: item.path.clone().into(),
            from,
            to: to.min(from + item.probe.duration),
        });
        items.push((item, format!("{file}#{from}-{to}")));
    }
    let app = app.clone();
    let project = project.to_owned();
    let ids = blocking(move || {
        let (_, ids) = app.store.update(&project, crate::mcp::ORIGIN, |p| {
            let mut ids = Vec::new();
            for (item, origin) in &items {
                if let Some(media) = p.media.iter().find(|m| {
                    m.path == item.path
                        || m.cloud
                            .as_ref()
                            .zip(item.cloud.as_ref())
                            .is_some_and(|(a, b)| a.source == b.source)
                }) {
                    ids.push(media.id.clone());
                    continue;
                }
                let id = p.fresh_id("m");
                let mut media = crate::import::media_from(
                    &id,
                    &crate::import::Made {
                        path: item.path.clone(),
                        name: item.name.clone(),
                        probe: item.probe.clone(),
                    },
                )?;
                media.cloud = item.cloud.clone();
                media.origin = Some(origin.clone());
                p.media.push(media);
                ids.push(id);
            }
            Ok(ids)
        })?;
        for (item, _) in items {
            app.media.ensure(&item.path, &item.probe, false);
            if item.probe.has_audio {
                app.media.warm_loudness(&item.path);
            }
        }
        Ok(ids)
    })
    .await?;
    Ok((cut, ids))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nearby_picks_share_the_same_padded_registry_span() {
        let picks = [(50., 60.), (10., 12.), (510., 520.)];
        assert_eq!(spans(&picks), crate::script_import::spans(&picks, f64::MAX));
        assert_eq!(spans(&picks), [(0., 70.), (500., 530.)]);
    }
    #[test]
    fn keys_are_milliseconds_and_ranges_are_bounded() {
        assert_eq!(span_key(1.2346, 25.0), "1235-25000");
        let ranges = [(480., 720.), (0., 240.), (240., 480.)];
        let cuts = spans(&ranges);
        assert_eq!(cuts.len(), 2);
        assert!(cuts.iter().all(|(a, b)| b - a <= 600.));
        assert!(ranges
            .iter()
            .all(|(a, b)| cuts.iter().any(|(x, y)| x <= a && y >= b)));
    }
    #[test]
    fn a_range_refused_for_now_says_when_to_ask_again_and_not_to_wait_for_it() {
        let said = later(crate::files::now_ms());
        assert!(said.contains("go on with the rest"), "{said}");
        // Never read as something only a person can put right.
        assert_eq!(
            crate::failure::surely_words(&said),
            None,
            "an ordinary passing refusal"
        );
    }
}
