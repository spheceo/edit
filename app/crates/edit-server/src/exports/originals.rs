//! MPEG transport streams have no MP4 seek index. Seeking deep into one
//! through the range reader can take longer than FFmpeg's frame deadline.
//! Download just the originals heard or shown in this export before mixing
//! or rendering. Other formats keep their usual fast path until a decoder
//! reports a specific stalled source. Never promote a preview to an original.
use crate::{
    cache_cleanup, cloud, cloud_media,
    failure::{Failure, Kind},
    file_pins, App,
};
use edit_core::{ClipContent, CloudMedia, Media, MediaKind, Project, TrackKind};
use edit_engine::export::{Format, Plan};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

/// Only the reader this server issued for this exact original can be replaced.
pub(super) fn streamed<'a>(app: &App, media: &'a Media) -> Option<&'a CloudMedia> {
    if !media.path.starts_with("http://127.0.0.1:") {
        return None;
    }
    let source = media.cloud.as_ref()?;
    let key = &source.original;
    if !cloud::valid_key(key) {
        return None;
    }
    let name = format!("original.{}", cloud_media::extension_of(key));
    (media.path == cloud_media::reader_url(app, key, &name)).then_some(source)
}

fn used(project: &Project, plan: &Plan, format: Format) -> HashSet<String> {
    let mut ids = HashSet::new();
    if format.has_video() {
        for clip in &project.clips {
            if let ClipContent::Video { media, .. } = &clip.content {
                if clip.start < plan.end
                    && clip.end() > plan.start
                    && project
                        .track(&clip.track)
                        .is_some_and(|t| t.kind == TrackKind::Video && !t.hidden)
                {
                    ids.insert(media.clone());
                }
            }
        }
    }
    if plan.audio {
        ids.extend(
            edit_engine::render::heard_segments(project, plan.start, plan.end)
                .into_iter()
                .map(|s| s.media),
        );
    }
    ids
}

fn cloud_error(name: &str, error: &cloud::CloudError) -> Failure {
    let message = format!("Couldn't download the original for {name}. {error}");
    if error.temporary() {
        Failure::of(Kind::Passing, message)
    } else {
        Failure::new(message)
    }
}

async fn download(
    app: &App,
    source: &CloudMedia,
    path: &Path,
    name: &str,
    render_space: u64,
    report: cloud::Report,
) -> Result<(), Failure> {
    let key = &source.original;
    cloud_media::fetch_once(app, path, async {
        // A pull or a second export may have finished while we waited.
        if cloud_media::complete_copy(path, source.size) {
            return Ok(());
        }
        let object = app
            .cloud
            .head(key)
            .await
            .map_err(|e| cloud_error(name, &e))?
            .ok_or_else(|| Failure::new(format!("The original for {name} isn't in the cloud.")))?;
        if object.size == 0 || (source.size > 0 && object.size != source.size) {
            return Err(Failure::new(format!(
                "The cloud copy of {name} doesn't match the original."
            )));
        }
        let required = render_space.saturating_add(cloud::remaining_bytes(path, &object));
        cache_cleanup::admit(
            app,
            &app.store.cache_dir(),
            required,
            "Downloading the footage and exporting",
            "let the export resume",
        )
        .map_err(|message| Failure {
            room_bytes: required,
            ..Failure::of(Kind::Room, message)
        })?;
        app.cloud
            .download_object(key, path, object, Some(report))
            .await
            .map_err(|e| cloud_error(name, &e))
    })
    .await
}

/// One resumable transfer at a time, on the export worker. A network stall
/// is bounded by the cloud downloader's watchdog. Stop also ends a wait on
/// someone else's transfer of the same key. Only the render snapshot changes.
#[allow(clippy::too_many_arguments, clippy::cast_precision_loss)]
pub(super) fn prepare(
    app: &App,
    project: &mut Project,
    plan: &Plan,
    format: Format,
    stalled: &HashSet<String>,
    render_space: u64,
    stop: &AtomicBool,
    progress: impl Fn(f64, &str),
) -> Result<Option<file_pins::Pins>, Failure> {
    let used = used(project, plan, format);
    let cache = app.store.cache_dir();
    let mut files = HashMap::new();
    let mut work = Vec::new();
    for media in &project.media {
        if media.kind == MediaKind::Image || !used.contains(&media.id) {
            continue;
        }
        let Some(source) = streamed(app, media) else {
            continue;
        };
        let key = &source.original;
        if !stalled.contains(key)
            && !matches!(
                cloud_media::extension_of(key).as_str(),
                "ts" | "m2ts" | "mts" | "m2t"
            )
        {
            continue;
        }
        if !files.contains_key(key) {
            let path = cloud_media::local_path(&cache, key);
            files.insert(key.clone(), path.clone());
            work.push((source, path, &media.name));
        }
    }
    if work.is_empty() {
        return Ok(None);
    }
    let pins = file_pins::pin(files.values());
    let runtime = tokio::runtime::Handle::try_current()
        .ok()
        .or_else(|| app.effects.runtime())
        .ok_or_else(|| Failure::of(Kind::Passing, "The cloud connection isn't ready yet."))?;
    let count = work.len();
    for (i, (source, path, name)) in work.into_iter().enumerate() {
        if stop.load(Ordering::Acquire) {
            return Err(Failure::new("cancelled"));
        }
        let say = |fraction: f64| {
            let phase = format!(
                "downloading original footage, {} of {count} ({:.0}%)",
                i + 1,
                fraction * 100.
            );
            progress((i as f64 + fraction) / count as f64, &phase);
        };
        say(0.);
        runtime.block_on(async {
            let (tx, mut rx) = tokio::sync::watch::channel(0.);
            let report: cloud::Report = Arc::new(move |bytes, total| {
                let _ = tx.send(bytes as f64 / total.max(1) as f64);
            });
            let transfer = download(app, source, &path, name, render_space, report);
            tokio::pin!(transfer);
            loop {
                tokio::select! {
                    result = &mut transfer => break result,
                    Ok(()) = rx.changed() => say(*rx.borrow_and_update()),
                    () = tokio::time::sleep(super::PROGRESS_EVERY) => {}
                }
                if stop.load(Ordering::Acquire) {
                    break Err(Failure::new("cancelled"));
                }
            }
        })?;
        say(1.);
    }
    for media in &mut project.media {
        if let Some(path) = streamed(app, media).and_then(|source| files.get(&source.original)) {
            media.path = path.to_string_lossy().into_owned();
        }
    }
    Ok(Some(pins))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_streamed_drive_clip_uses_its_sound_and_only_goes_local_after_a_stall() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let app = App::open(&crate::Config::new(temp.path())).unwrap();
        let key = "edit/excerpts/drive/tape/0-1000.mp4";
        let url = cloud_media::reader_url(&app, key, "original.mp4");
        let cache = app.store.cache_dir();
        let sound =
            cloud_media::local_path(&cache, &crate::native_sources::sound_key(key).unwrap());
        std::fs::create_dir_all(sound.parent().unwrap()).unwrap();
        assert!(edit_engine::util::ffmpeg_command()
            .args(["-v", "error", "-f", "lavfi", "-i", "sine=d=1", "-c:a", "aac",])
            .arg(&sound)
            .status()
            .unwrap()
            .success());
        let mut p = Project::new("drive".into(), "Drive".into(), Default::default());
        p.tracks = serde_json::from_value(json!([{"id":"a","kind":"audio"}])).unwrap();
        p.media = serde_json::from_value(json!([{
            "id":"m","name":"tape.mp4","kind":"video","duration":1.0,"has_audio":true,
            "path":url,"cloud":{"source":"drive:tape","original":key,"size":4}
        }]))
        .unwrap();
        p.clips = serde_json::from_value(json!([{
            "id":"clip","track":"a","type":"audio","media":"m","start":0,"duration":30
        }]))
        .unwrap();
        let plan = edit_engine::export::plan(&Default::default(), &p, true).unwrap();
        let stop = AtomicBool::new(false);
        let run = |project: &mut Project, stalled: &HashSet<String>| {
            prepare(
                &app,
                project,
                &plan,
                Format::Wav,
                stalled,
                0,
                &stop,
                |_, _| {},
            )
        };
        assert!(run(&mut p, &HashSet::new()).unwrap().is_none());
        assert_eq!(p.media[0].path, url);
        let content = super::super::content_of(&p.media[0], Some(&app)).unwrap();
        let sounds = super::super::sound::prepare(&app, &p, &plan, false, &stop, |_, _| {});
        assert_eq!(sounds.paths.get("m"), Some(&sound));
        assert!(file_pins::pinned(&sound));
        drop(sounds);
        let stalled = HashSet::from([key.to_owned()]);
        // A project can't redirect the transfer or substitute some other URL.
        p.media[0].path.push_str("?other");
        assert!(run(&mut p, &stalled).unwrap().is_none());
        assert!(super::super::content_of(&p.media[0], Some(&app)).is_none());
        p.media[0].path = url;
        // Another transfer finished the full copy before this worker got the gate.
        let path = cloud_media::local_path(&cache, key);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"full").unwrap();
        let pins = run(&mut p, &stalled).unwrap().unwrap();
        assert_eq!(Path::new(&p.media[0].path), path);
        assert_eq!(
            super::super::content_of(&p.media[0], Some(&app)),
            Some(content)
        );
        assert!(file_pins::pinned(&path));
        drop(pins);
        assert!(!file_pins::pinned(&path));
    }
}
