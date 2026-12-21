//! Keep the sound of heard cloud footage beside the video cache. An export
//! can make a copy from its original, playback only from its smaller proxy.
//! A failed optimization leaves the media out of the map so the engine reads
//! the unmodified source. Never allow an arbitrary project URL as input.
use super::excerpts;
use crate::{cache_cleanup, cloud_media, file_pins, native_sources::sound_key, App};
use edit_core::Project;
use edit_engine::{export::Plan, probe, util};
use parking_lot::Mutex;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::runtime::Handle;

const LIMIT: Duration = Duration::from_secs(900);
const POLL: Duration = Duration::from_millis(200);

pub(crate) struct Copies {
    pub paths: HashMap<String, PathBuf>,
    pub pins: file_pins::Pins,
}

struct Source {
    key: String,
    path: PathBuf,
    input: Option<PathBuf>,
}

fn readable(path: &Path, seconds: f64, stop: &AtomicBool) -> bool {
    if stop.load(Ordering::Acquire) || !path.is_file() {
        return false;
    }
    let Ok(info) = probe::info_within(path, Duration::from_secs(60)) else {
        return false;
    };
    let Some(audio) = info.first(probe::Kind::Audio) else {
        return false;
    };
    audio
        .codec
        .as_deref()
        .is_some_and(|c| !matches!(c, "" | "unknown" | "none"))
        && audio.channels.unwrap_or_default() > 0
        && audio.sample_rate.unwrap_or_default() > 0
        && audio
            .duration
            .or(info.format.duration)
            .is_some_and(|d| d > 0. && d + 0.25 >= seconds)
}

fn copy(input: &Path, target: &Path, seconds: f64, stop: &AtomicBool) -> Option<()> {
    let folder = target.parent()?;
    std::fs::create_dir_all(folder).ok()?;
    for codec in ["copy", "pcm_s16le"] {
        if stop.load(Ordering::Acquire) {
            return None;
        }
        let file = tempfile::Builder::new()
            .prefix(".sound-")
            .suffix(".mov")
            .tempfile_in(folder)
            .ok()?
            .into_temp_path();
        let mut command = util::ffmpeg_command();
        command
            .args([
                "-v",
                "error",
                "-nostdin",
                "-y",
                "-protocol_whitelist",
                util::protocols(input),
            ])
            .args(util::url_args(input))
            .arg("-i")
            .arg(input)
            .args(["-map", "0:a:0", "-vn", "-sn", "-dn", "-c:a", codec])
            .arg(&file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if excerpts::run(command, &file, stop, LIMIT).is_some()
            && readable(&file, seconds, stop)
            && !stop.load(Ordering::Acquire)
        {
            file.persist(target).ok()?;
            return Some(());
        }
    }
    None
}

fn ensure(
    app: &Arc<App>,
    source: &Source,
    seconds: f64,
    runtime: Option<&Handle>,
    stop: &AtomicBool,
) -> Option<PathBuf> {
    let Source { key, path, input } = source;
    let gate = excerpts::gate(path);
    let _guard = loop {
        if stop.load(Ordering::Acquire) {
            return None;
        }
        if let Some(g) = gate.try_lock_for(POLL) {
            break g;
        }
    };
    if readable(path, seconds, stop) {
        return Some(path.clone());
    }
    let runtime = runtime.filter(|_| app.cloud.enabled() && !stop.load(Ordering::Acquire))?;
    let free = cache_cleanup::free_bytes(path.ancestors().find(|p| p.is_dir())?)
        .saturating_sub(cache_cleanup::KEEP_FREE_BYTES);
    if free == 0 {
        return None;
    }
    if !path.is_file() {
        let fetched = runtime.block_on(async {
            tokio::select! {
                result = async {
                    let head = app.cloud.head(key).await.ok()??;
                    if head.size == 0 || head.size > free {return None;}
                    cloud_media::fetch_key(app,key,path).await.ok()
                } => result,
                _ = tokio::time::sleep(LIMIT) => None,
                _ = async {while !stop.load(Ordering::Acquire) {tokio::time::sleep(POLL).await;}} => None,
            }
        });
        if fetched.is_some() && readable(path, seconds, stop) {
            return Some(path.clone());
        }
    }
    let input = input.as_ref()?;
    let _pin = file_pins::pin([input]);
    copy(input, path, seconds, stop)?;
    let app = app.clone();
    let upload = path.clone();
    let key = key.clone();
    let hold = file_pins::pin([path]);
    runtime.spawn(async move {
        let _hold = hold;
        let _ = app
            .cloud
            .upload_behind(&upload, &key, None, Some(&app.cloud_media.stopping))
            .await;
    });
    Some(path.clone())
}

pub(crate) fn prepare(
    app: &Arc<App>,
    project: &Project,
    plan: &Plan,
    playback: bool,
    stop: &AtomicBool,
    progress: impl Fn(usize, usize) + Sync,
) -> Copies {
    let cache = app.store.cache_dir();
    let mut seen = HashSet::new();
    let mut work = vec![];
    if plan.audio && !stop.load(Ordering::Acquire) {
        for seg in edit_engine::render::heard_segments(project, plan.start, plan.end) {
            if !seen.insert(seg.media.clone()) {
                continue;
            }
            let Some(media) = project.media(&seg.media) else {
                continue;
            };
            let Some(cloud) = &media.cloud else {
                continue;
            };
            let original = &cloud.original;
            // Drive imports can be full-quality excerpts. Use their verified
            // sound here or in the cloud instead of reopening the video on
            // every cut. Don't fetch the entire tape to make a missing copy.
            let drive_excerpt = !playback && original.starts_with("edit/excerpts/drive/");
            if !original.starts_with("edit/originals/") && !drive_excerpt {
                continue;
            }
            let Some(key) = sound_key(original) else {
                continue;
            };
            let mut input = None;
            if !playback {
                if super::originals::streamed(app, media).is_none() {
                    continue;
                }
                if !drive_excerpt {
                    input = Some(PathBuf::from(&media.path));
                }
            }
            let mut sources = vec![Source {
                path: cloud_media::local_path(&cache, &key),
                key,
                input,
            }];
            if let Some(proxy) = cloud.proxy.as_ref().filter(|p| {
                playback && (p.starts_with("edit/proxies/") || p.starts_with("edit/pieces/v3/"))
            }) {
                if let Some(key) = sound_key(proxy) {
                    let local = cloud_media::local_path(&cache, proxy);
                    let input = if local.is_file() {
                        local
                    } else {
                        PathBuf::from(cloud_media::reader_url(app, proxy, "proxy.mp4"))
                    };
                    sources.push(Source {
                        path: cloud_media::local_path(&cache, &key),
                        key,
                        input: Some(input),
                    });
                }
            }
            work.push((seg.media, media.duration, sources));
        }
    }
    let pins = file_pins::pin(
        work.iter()
            .flat_map(|(_, _, s)| s.iter().map(|source| &source.path)),
    );
    let runtime = Handle::try_current().ok().or_else(|| app.effects.runtime());
    let next = AtomicUsize::new(0);
    let finished = Mutex::new((0, HashMap::new()));
    progress(0, work.len());
    std::thread::scope(|scope| {
        for _ in 0..3.min(work.len()) {
            let _ = std::thread::Builder::new()
                .name("cloud sound".into())
                .spawn_scoped(scope, || {
                    while !stop.load(Ordering::Acquire) {
                        let Some((id, seconds, sources)) =
                            work.get(next.fetch_add(1, Ordering::Relaxed))
                        else {
                            break;
                        };
                        let copy = sources
                            .iter()
                            .find_map(|s| ensure(app, s, *seconds, runtime.as_ref(), stop));
                        let mut done = finished.lock();
                        if let Some(path) = copy {
                            done.1.insert(id.clone(), path);
                        }
                        done.0 += 1;
                        progress(done.0, work.len());
                    }
                });
        }
    });
    Copies {
        paths: finished.into_inner().1,
        pins,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_verified_audio_replaces_a_copy_and_a_cancel_keeps_it() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("video.mp4");
        let target = temp.path().join("sound.mov");
        assert!(util::ffmpeg_command()
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=s=32x32:d=1",
                "-f",
                "lavfi",
                "-i",
                "sine=d=1",
                "-c:v",
                "libx264",
                "-c:a",
                "aac"
            ])
            .arg(&input)
            .status()
            .unwrap()
            .success());
        let stop = AtomicBool::new(false);
        std::fs::write(&target, "broken").unwrap();
        assert!(!readable(&target, 1., &stop));
        copy(&input, &target, 1., &stop).unwrap();
        assert!(probe::info(&target)
            .unwrap()
            .first(probe::Kind::Video)
            .is_none());
        assert!(!readable(&target, 2., &stop));
        let before = std::fs::read(&target).unwrap();
        assert!(copy(&input, &target, 3., &stop).is_none());
        stop.store(true, Ordering::Release);
        assert!(copy(&input, &target, 1., &stop).is_none());
        assert_eq!(std::fs::read(&target).unwrap(), before);
    }
}
