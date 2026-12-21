//! A writer script rendered on the ordinary smooth-playback queue. The clock is
//! accumulated in milliseconds, rounded only at boundaries, so edits never drift
//! a frame per clip. The derived project is local and never enters project sync.
use super::{file, App};
use crate::http::error::{bad, failed, not_found, ApiError, ApiResult};
use crate::script::{self, store};
use crate::store::Live;
use axum::http::StatusCode;
use edit_core::{Project, Settings, TrackKind};
use edit_engine::media::Probe;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

type Stamp = (SystemTime, u64, u64);
pub(super) struct Prepared {
    pub live: Live,
    stamp: (Stamp, Stamp),
    cut: Value,
}

// Match Bun's script namespace. Long render IDs exceed the filesystem's
// filename limit once the engine encodes a temporary path. The project
// routes must reject this namespace even if a viewer guesses a script ID.
fn key(id: &str) -> String {
    format!("script-{id}")
}
pub(crate) fn script_id(key: &str) -> Option<&str> {
    key.strip_prefix("script-").filter(|id| store::id_ok(id))
}
pub(super) fn live(app: &App, id: &str) -> Option<Live> {
    if script_id(id).is_some() {
        app.playback.cuts.lock().get(id).map(|p| p.live.clone())
    } else {
        app.store.get(id)
    }
}
fn stamp(path: &Path) -> Option<Stamp> {
    let meta = path.metadata().ok()?;
    use std::os::unix::fs::MetadataExt;
    Some((meta.modified().ok()?, meta.len(), meta.ino()))
}
fn build(id: &str, script: &Value, path: &Path, mut probe: Probe) -> ApiResult<(Live, Value)> {
    if probe.width == 0 || probe.height == 0 {
        return Err(bad("its footage has no picture"));
    }
    let rev = script.get("revision").and_then(Value::as_u64).unwrap_or(0);
    let mut project = Project::new(
        id.to_owned(),
        id.to_owned(),
        Settings {
            width: probe.width,
            height: probe.height,
            fps: 30,
            ntsc: false,
        },
    );
    let track = |kind| {
        project
            .tracks
            .iter()
            .find(|t| t.kind == kind)
            .map(|t| t.id.clone())
            .ok_or_else(|| failed("missing playback track"))
    };
    let picture = track(TrackKind::Video)?;
    let audio = track(TrackKind::Audio)?;
    // Replacing proxy.mp4 can leave the same path, duration and script
    // revision. Give its replacement a different picture and chunk identity.
    let source = stamp(path).ok_or_else(|| not_found("missing playback proxy"))?;
    let media = format!("m{}", super::hash_json(&format!("{source:?}")));
    let has_audio = probe.has_audio;
    probe.fps = 30.;
    project.media.push(
        crate::import::media_from(
            &media,
            &crate::import::Made {
                path: path.to_string_lossy().into_owned(),
                name: "Footage".to_owned(),
                probe,
            },
        )
        .map_err(bad)?,
    );
    let mut clips = Vec::new();
    let mut ms = 0.;
    let mut frame = 0_i64;
    let mut footage = false;
    for clip in script
        .get("clips")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let from = clip
            .get("startMs")
            .and_then(Value::as_f64)
            .ok_or_else(|| bad("missing clip start"))?;
        let to = clip
            .get("endMs")
            .and_then(Value::as_f64)
            .ok_or_else(|| bad("missing clip end"))?;
        let gap = clip.get("kind").and_then(Value::as_str) == Some("cut-in");
        let start = frame;
        ms += (to - from).max(0.);
        frame = (ms * 30. / 1000.).round() as i64;
        let duration = frame - start;
        clips.push(
            json!({"id":clip.get("id"),"kind":if gap{"cut-in"}else{"footage"},
            "start_frame":start,"end_frame":frame,
            "source_start_ms":(!gap).then_some(from),"source_end_ms":(!gap).then_some(to)}),
        );
        if duration <= 0 {
            continue;
        }
        let to_clip = |value| {
            serde_json::from_value(value).map_err(|e| bad(format!("bad script playback clip: {e}")))
        };
        if gap {
            let id = project.fresh_id("c");
            project.clips.push(to_clip(json!({"id":id,"type":"solid","track":picture,"start":start,"duration":duration,"fill":[0,0,0,1]}))?);
        } else {
            footage = true;
            let link = project.fresh_id("l");
            for (kind, track) in [("video", &picture), ("audio", &audio)] {
                if kind == "audio" && !has_audio {
                    continue;
                }
                let id = project.fresh_id("c");
                project.clips.push(to_clip(
                    json!({"id":id,"type":kind,"track":track,"start":start,"duration":duration,
                    "media":media,"source_in":from/1000.,"link":link}),
                )?);
            }
        }
    }
    if !footage {
        return Err(bad("This script has no cut yet."));
    }
    let cut = json!({"rev":rev,"fps":30,"frames":frame,"clips":clips});
    Ok((
        Live {
            rev,
            project: Arc::new(project),
            json: Arc::from(""),
        },
        cut,
    ))
}
fn remember(app: &App, key: &str, cut: &Value) -> ApiResult<()> {
    let path = file(app, key).with_extension("cuts.json");
    let mut cuts = read_cuts(&path);
    cuts.retain(|other| other.get("rev") != cut.get("rev"));
    cuts.insert(0, cut.clone());
    cuts.truncate(3);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| failed(e.to_string()))?;
    }
    crate::files::write_atomic(
        &path,
        &serde_json::to_vec(&cuts).map_err(|e| failed(e.to_string()))?,
    )
    .map_err(|e| failed(e.to_string()))
}
fn read_cuts(path: &Path) -> Vec<Value> {
    std::fs::read(path)
        .ok()
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_default()
}

pub(crate) fn clock(app: &App, key: &str, rev: Option<u64>) -> ApiResult<Value> {
    if let Some(rev) = rev {
        return read_cuts(&file(app, key).with_extension("cuts.json"))
            .into_iter()
            .find(|cut| cut.get("rev").and_then(Value::as_u64) == Some(rev))
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::GONE,
                    "that revision's cut isn't kept: ask for the playback again",
                )
            });
    }
    app.playback
        .cuts
        .lock()
        .get(key)
        .map(|p| p.cut.clone())
        .ok_or_else(|| not_found("no playback of that script here"))
}
fn prepare(app: &App, id: &str, prepare: bool) -> ApiResult<Option<String>> {
    let data = script::data_of(app);
    app.script.check_for(app, &data, id)?;
    let key = key(id);
    if !prepare {
        return Ok(Some(key));
    }
    let dir = store::script_dir(&data, id)?;
    let proxy = store::proxy_path(&dir);
    let script_path = dir.join("script.json");
    let saved = stamp(&script_path).ok_or_else(|| not_found("That script is missing."))?;
    let video = stamp(&proxy);
    if video.is_some_and(|video| {
        app.playback
            .cuts
            .lock()
            .get(&key)
            .is_some_and(|p| p.stamp == (saved, video))
    }) {
        return Ok(Some(key));
    }
    let script = app.script.read_for(app, &data, id)?;
    if !script
        .get("clips")
        .and_then(Value::as_array)
        .is_some_and(|clips| {
            clips.iter().any(|clip| {
                clip.get("kind").and_then(Value::as_str) != Some("cut-in")
                    && clip["endMs"].as_f64().unwrap_or_default()
                        > clip["startMs"].as_f64().unwrap_or_default()
            })
        })
    {
        return Err(bad("This script has no cut yet."));
    }
    let Some(video) = video else {
        return Ok(None);
    };
    let probe = edit_engine::media::probe(&proxy).map_err(bad)?;
    let (live, cut) = build(&key, &script, &proxy, probe)?;
    if stamp(&script_path) != Some(saved) || stamp(&proxy) != Some(video) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the script changed, ask for playback again",
        ));
    }
    remember(app, &key, &cut)?;
    app.playback.cuts.lock().insert(
        key.clone(),
        Prepared {
            live,
            stamp: (saved, video),
            cut,
        },
    );
    Ok(Some(key))
}

/// Every script request, even a chunk from a previously prepared render,
/// passes the script permission check before touching the playback cache.
pub(crate) async fn resolve(
    app: &Arc<App>,
    id: String,
    writer: bool,
    prepare_cut: bool,
) -> ApiResult<String> {
    if !writer {
        return (crate::store::valid_id(&id) && script_id(&id).is_none())
            .then_some(id)
            .ok_or_else(|| not_found("no such project"));
    }
    let check = || {
        let (app, id) = (Arc::clone(app), id.clone());
        crate::routes::blocking(move || prepare(&app, &id, prepare_cut))
    };
    if let Some(key) = check().await?? {
        return Ok(key);
    }
    restore(app, &id).await.map_err(bad)?;
    check()
        .await??
        .ok_or_else(|| not_found("That script's preview is missing."))
}

#[derive(Default)]
pub(super) struct Fetch {
    rev: u64,
    progress: f64,
    error: Option<String>,
    ask: Option<(Option<f64>, super::Viewer)>,
}
impl Fetch {
    pub(super) fn status(&self) -> super::Status {
        super::Status {
            state: if self.error.is_some() {
                "failed"
            } else {
                "waiting"
            },
            rev: Some(self.rev),
            project_rev: Some(self.rev),
            progress: if self.error.is_some() {
                0.
            } else {
                self.progress
            },
            error: self.error.clone(),
            stream: false,
            url: None,
            hls: None,
            hls_start_frame: None,
            note: self.error.is_none().then_some("preparing"),
        }
    }
}

pub(crate) fn progress(app: &App, id: &str, done: u64, total: u64) {
    let key = key(id);
    {
        let mut state = app.playback.state.lock();
        let Some(fetch) = state.fetching.get_mut(&key) else {
            return;
        };
        if total > 0 {
            fetch.progress = 0.1 * done.min(total) as f64 / total as f64;
        }
    }
    super::publish_soon(app, &key);
}

async fn restore(app: &Arc<App>, id: &str) -> Result<(), String> {
    let data = script::data_of(app);
    let dir = store::script_dir(&data, id).map_err(|e| e.message)?;
    // On the Mac working on the script, footage that's gone plays black rather than holding the rest up. One that only
    // looks makes the preview for itself, or waits for the other's.
    if script::locks::may_push(app, id, &script::cloud::lock_holder(app)).await {
        app.script
            .check_for(app, &data, id)
            .map_err(|e| e.message)?;
        return script::storage::preview_here(app, &data, id, None, false)
            .await
            .map(|_| ());
    }
    let _writer = app
        .ideas
        .downloads
        .gate(&store::proxy_path(&dir))
        .lock_owned()
        .await;
    app.script
        .check_for(app, &data, id)
        .map_err(|e| e.message)?;
    match script::cloud::fetch_checked(app, &data, id, "proxy.mp4").await {
        Ok(_) => Ok(()),
        Err(problem) if problem.gone => script::storage::remake_preview(app, &data, id).await,
        Err(problem) => Err(problem.message),
    }
}

/// GET observes a failed fetch until a new POST. Concurrent viewers share a
/// download, and the latest requested frame is used after rechecking access.
pub(crate) async fn waiting(
    app: &Arc<App>,
    id: &str,
    viewer: super::Viewer,
    ask: Option<Option<f64>>,
) -> ApiResult<Option<super::Status>> {
    let key = key(id);
    let rev = crate::routes::blocking({
        let id = id.to_owned();
        let app = app.clone();
        move || -> ApiResult<_> {
            if prepare(&app, &id, true)?.is_some() {
                return Ok(None);
            }
            let script = app.script.read_for(&app, &script::data_of(&app), &id)?;
            Ok(Some(
                script
                    .get("revision")
                    .and_then(Value::as_u64)
                    .unwrap_or_default(),
            ))
        }
    })
    .await??;
    let Some(rev) = rev else {
        app.playback
            .state
            .lock()
            .fetching
            .retain(|k, f| k != &key || f.error.is_none());
        return Ok(None);
    };
    watching(app, &key, viewer);
    let status = {
        let mut state = app.playback.state.lock();
        if let Some(fetch) = state.fetching.get_mut(&key) {
            let retry = fetch.error.is_some() && (ask.is_some() || fetch.rev != rev);
            if !retry {
                fetch.rev = rev;
                if let Some(frame) = ask {
                    fetch.ask = Some((frame, viewer));
                }
                return Ok(Some(fetch.status()));
            }
        }
        let fetch = Fetch {
            rev,
            ask: ask.map(|frame| (frame, viewer)),
            ..Default::default()
        };
        let status = fetch.status();
        state.fetching.insert(key.clone(), fetch);
        status
    };
    let app = app.clone();
    let id = id.to_owned();
    tokio::spawn(async move {
        let result = async {
            restore(&app, &id).await?;
            let app = app.clone();
            tokio::task::spawn_blocking(move || prepare(&app, &id, true))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.message)?
                .ok_or_else(|| "the preview is still missing".to_owned())
        }
        .await;
        let ask = {
            let mut state = app.playback.state.lock();
            match result {
                Ok(_) => state.fetching.remove(&key).and_then(|f| f.ask),
                Err(why) => {
                    if let Some(fetch) = state.fetching.get_mut(&key) {
                        fetch.error = Some(why);
                    }
                    None
                }
            }
        };
        let _ = tokio::task::spawn_blocking(move || {
            if let Some((frame, viewer)) = ask {
                super::request(&app, &key, frame, Some(viewer));
            }
            super::publish(&app, &key);
        })
        .await;
    });
    Ok(Some(status))
}

pub(crate) fn watching(app: &App, key: &str, viewer: super::Viewer) {
    if script_id(key).is_some() {
        app.playback
            .state
            .lock()
            .readers
            .entry(key.to_owned())
            .or_default()
            .insert(viewer, crate::files::now_ms());
    }
}

/// Script saves can be emitted from a worker without a Tokio context. Take
/// the runtime captured by playback::attach, and defer rendering while the
/// writer is active. Each subsequent save supersedes the previous timer.
fn saved(weak: &std::sync::Weak<App>, id: &str, settle: bool) {
    let Some(app) = weak.upgrade() else {
        return;
    };
    let key = key(id);
    let (viewer, generation) = {
        let mut state = app.playback.state.lock();
        let Some((&viewer, &at)) = state
            .readers
            .get(&key)
            .and_then(|viewers| viewers.iter().max_by_key(|(_, at)| **at))
        else {
            return;
        };
        if crate::files::now_ms().saturating_sub(at) >= 30 * 60_000 {
            return;
        }
        let generation = state.turns.entry(key.clone()).or_default();
        *generation = generation.wrapping_add(1);
        (viewer, *generation)
    };
    let Some(handle) = app.playback.runtime.get().cloned() else {
        return;
    };
    let id = id.to_owned();
    handle.spawn(async move {
        if let Err(error) = resolve(&app, id.clone(), true, true).await {
            crate::diag::info(
                "writer",
                &format!("script playback after save: {}", error.message),
            );
            return;
        }
        super::publish(&app, &key);
        if settle {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        }
        if app.playback.state.lock().turns.get(&key) != Some(&generation)
            || app.script.jobs.running(&id)
        {
            return;
        }
        let _ = tokio::task::spawn_blocking(move || super::request(&app, &key, None, Some(viewer)))
            .await;
    });
}
pub(super) fn attach(app: &Arc<App>) {
    let weak = Arc::downgrade(app);
    app.script.on_saved(move |id, _| saved(&weak, id, true));
    let weak = Arc::downgrade(app);
    app.script.jobs.on_ended(move |id| saved(&weak, id, false));
    let weak = Arc::downgrade(app);
    app.script
        .footage
        .on_ended(move |id| saved(&weak, id, false));
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    #[test]
    fn a_replacement_recording_changes_the_picture_even_at_the_same_revision() {
        let home = tempfile::tempdir().unwrap();
        let proxy = home.path().join("proxy.mp4");
        let script =
            json!({"revision":10,"clips":[{"id":"a","kind":"footage","startMs":0,"endMs":1000}]});
        let probe = Probe {
            kind: edit_core::MediaKind::Video,
            duration: 1.,
            width: 200,
            height: 100,
            fps: 30.,
            has_audio: true,
        };
        let picture = || {
            let (live, _) = build("cut", &script, &proxy, probe.clone()).unwrap();
            assert_eq!(live.project.clips.len(), 2);
            super::super::picture_hash(&live.project)
        };
        std::fs::write(&proxy, b"old").unwrap();
        let first = picture();
        assert_eq!(first, picture());
        let next = home.path().join("new.mp4");
        std::fs::write(&next, b"new").unwrap();
        std::fs::rename(next, proxy.clone()).unwrap();
        assert_ne!(first, picture());
    }
}
