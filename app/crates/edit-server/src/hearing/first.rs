//! Only timed YouTube captions are precise enough for a cut. Modern media
//! origins use seconds, legacy cloud excerpt keys use milliseconds.
use super::*;
use crate::{ideas::youtube, refetch, script::speech};

fn video(app: &App, source: &str) -> Option<(String, (f64, f64))> {
    app.store.list().into_iter().find_map(|summary| {
        let live = app.store.cached(&summary.id)?;
        let media = live.project.media.iter().find(|m| m.path == source)?;
        let (origin, scale) = match media.origin.as_deref().and_then(refetch::parse) {
            Some(origin) => (origin, 1.0),
            None => (refetch::parse(&media.cloud.as_ref()?.source)?, 1000.0),
        };
        let refetch::Place::YouTube(id) = origin.place else {
            return None;
        };
        let (from, to) = origin.cut.unwrap_or((0., f64::INFINITY));
        Some((id, (from / scale, to / scale)))
    })
}

fn excerpt(mut transcript: Transcript, (from, to): (f64, f64)) -> Option<Transcript> {
    transcript.words.retain_mut(|word| {
        if word.end <= from || word.start >= to {
            return false;
        }
        word.start = ((word.start - from).max(0.) * 1000.).round() / 1000.;
        word.end = ((word.end.min(to) - from) * 1000.).round() / 1000.;
        true
    });
    (!transcript.words.is_empty()).then_some(transcript)
}

// A local-first project keeps the whole original even if its edit uses
// only seconds of it. Never bill for the entire source as a side effect.
fn whole_source(key: &str) -> bool {
    match key.split_once(':') {
        Some(("youtube" | "drive", id)) => crate::cloud_media::drive_id_ok(id),
        Some(("sha256", hex)) => hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
        _ => false,
    }
}

fn local_source(app: &App, source: &str) -> Option<String> {
    app.store.list().into_iter().find_map(|summary| {
        let live = app.store.cached(&summary.id)?;
        if !live.project.local_media {
            return None;
        }
        let media = live.project.media.iter().find(|m| m.path == source)?;
        let key = &media.cloud.as_ref()?.source;
        whole_source(key).then(|| key.clone())
    })
}

/// Old proxies name a recording or one excerpt, in milliseconds.
fn proxy_source(cache: &Path, source: &str) -> Option<String> {
    let key = crate::media::playback_key(source);
    let proxy = if let Some(key) = key.as_deref() {
        key.strip_prefix("edit/proxies/")?
    } else {
        Path::new(source)
            .strip_prefix(cache.join("cloud/proxies"))
            .ok()?
            .to_str()?
    };
    let (kind, rest) = proxy.strip_suffix(".mp4")?.split_once('/')?;
    let (id, range) = rest
        .split_once('/')
        .map_or((rest, None), |(id, r)| (id, Some(r)));
    let base = format!("{kind}:{id}");
    if !whole_source(&base) {
        return None;
    }
    match range {
        Some(r) if kind != "sha256" => Some(format!("{base}#{r}")),
        Some(_) => None,
        None => Some(base),
    }
}

fn shared_excerpt(mut words: Transcript, range: Option<&str>, whole: bool) -> Option<Transcript> {
    if !words.model.starts_with("scribe") {
        return None;
    }
    if let Some(range) = range {
        let (from, to) = range.split_once('-')?;
        let start = from.parse::<u64>().ok()? as f64 / 1000.;
        let end = to.parse::<u64>().ok()? as f64 / 1000.;
        if end <= start {
            return None;
        }
        if let Some(spans) = &mut words.heard {
            spans.retain_mut(|[a, b]| {
                *a = (*a - start).max(0.);
                *b = (*b).min(end) - start;
                *b > *a
            });
            // Partial hearing of the parent can cover this entire excerpt.
            if crate::transcribe::hears_all(Some(spans), &[[0., end - start]])
                && spans.iter().any(|[a, b]| *a == 0. && *b >= end - start)
            {
                words.heard = None;
                words.rough = None;
            }
        } else if words.words.last().map_or(0., |w| w.end) < end.min(start + 30.) {
            return None;
        }
        let trim = |a: &mut f64, b: &mut f64| {
            *a = (*a - start).max(0.);
            *b = (*b).min(end) - start;
            *b > *a
        };
        words.words.retain_mut(|w| trim(&mut w.start, &mut w.end));
        words.events.retain_mut(|e| trim(&mut e.start, &mut e.end));
    }
    (!whole || words.heard.is_none()).then_some(words)
}

async fn shared(
    app: &App,
    source: &str,
    local: Option<&str>,
    target: &Path,
    whole: bool,
) -> Option<Transcript> {
    if !app.cloud.enabled() {
        return None;
    }
    let proxy = proxy_source(&app.store.cache_dir(), source);
    let key = proxy.as_deref().or(local)?;
    let (base, range) = key
        .split_once('#')
        .map_or((key, None), |(key, r)| (key, Some(r)));
    let prefix = crate::cloud_media::analysis_prefix(base)?;
    let (text, _) = crate::cloud_media::shared_words(app, &prefix, target.parent()?).await?;
    let transcript = Transcript::from_json(&serde_json::from_str(&text).ok()?)?;
    shared_excerpt(transcript, range, whole)
}

// Dec 18: Apple Speech opened cloud URLs as local paths and fell back to paid hearing.
async fn apple_audio(source: &Path, output: &Path) -> Result<(), String> {
    let status = tokio::process::Command::from(edit_engine::util::ffmpeg_command())
        .kill_on_drop(true)
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-protocol_whitelist",
        ])
        .arg(edit_engine::util::protocols(source))
        .args(edit_engine::util::url_args(source))
        .arg("-i")
        .arg(source)
        .args(["-map", "0:a:0", "-vn", "-c:a", "aac", "-b:a", "96k"])
        .arg(output)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
        .map_err(|error| error.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "could not extract audio from the footage ({status})"
        ))
    }
}

async fn free(app: &App, source: &str, target: &Path, local: bool) -> Option<Transcript> {
    let video = video(app, source);
    if video.is_none() && speech::helper().is_none() {
        return None;
    }
    let seconds = transcribe::seconds(Path::new(source)).await;
    if !local && seconds <= 300. {
        return None;
    }
    if let Some((id, range)) = video {
        if let Some(words) = youtube::timed_words(app, &id)
            .await
            .and_then(|t| excerpt(t, range))
        {
            return Some(words);
        }
    }
    speech::helper()?;
    let apple = target.with_file_name(format!("first-apple-{}.json", crate::files::next_file_id()));
    let limit = std::time::Duration::from_secs_f64((seconds / 8.).clamp(600., 86_400.));
    let heard = tokio::time::timeout(limit, async {
        let source = Path::new(source);
        if edit_engine::util::is_url(source) {
            let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
            let audio = temp.path().join("speech.m4a");
            apple_audio(source, &audio).await?;
            speech::hear(&audio, &apple, seconds * 1000., None).await
        } else {
            speech::hear(source, &apple, seconds * 1000., None).await
        }
    })
    .await
    .unwrap_or_else(|_| Err("on-device recognition timed out".into()));
    let _ = std::fs::remove_file(apple);
    match heard {
        Ok(words) => (!words.words.is_empty()).then_some(words),
        Err(error) => {
            diag::warn(
                "speech",
                &format!("Apple couldn't hear it ({error}), so Scribe does"),
            );
            None
        }
    }
}

/// During an import without research only free words are allowed. Don't
/// mark the file working: a foreground whole request must not wait on the
/// free pass or have its paid answer replaced when the free pass returns.
pub(super) async fn free_only(app: &App, source: &str) -> Result<(), String> {
    let target = app.media.paths(source).transcript;
    if target.exists() || app.media.status(source).transcript != Stage::Pending {
        return Ok(());
    }
    let local = local_source(app, source);
    let cached = shared(app, source, local.as_deref(), &target, false).await;
    let words = match cached {
        Some(words) => words,
        None => {
            let Some(words) = free(app, source, &target, local.is_some()).await else {
                return Ok(());
            };
            words.into_rough()
        }
    };
    let serialized = words.serialize();
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let _claim = app.hearing.starting.lock();
    if !target.exists() && app.media.status(source).transcript == Stage::Pending {
        crate::files::write_atomic(&target, serialized.as_bytes()).map_err(|e| e.to_string())?;
        app.media.set(source, |s| s.transcript = Stage::Ready);
    }
    Ok(())
}

pub(super) async fn run(
    app: &App,
    source: &str,
    target: &Path,
    keyterms: &[String],
    again: bool,
    whole: bool,
) -> Result<(), AskError> {
    let local = (!again).then(|| local_source(app, source)).flatten();
    if !again {
        if let Some(words) = shared(app, source, local.as_deref(), target, whole).await {
            return crate::files::write_atomic(target, words.serialize().as_bytes())
                .map_err(|e| AskError::Unwritable(e.to_string()));
        }
    }
    if !again && !whole {
        if let Some(words) = free(app, source, target, local.is_some()).await {
            let rough = words.into_rough();
            if let Some(folder) = target.parent() {
                std::fs::create_dir_all(folder).map_err(|e| AskError::Unwritable(e.to_string()))?;
            }
            crate::files::write_atomic(target, rough.serialize().as_bytes())
                .map_err(|e| AskError::Unwritable(e.to_string()))?;
            log::line(&format!(
                "{} gave {} its first {} words for free. Scribe hears only what the edit keeps",
                log::said(Some(&rough.model)),
                log::label_of(source),
                rough.words.len()
            ));
            return Ok(());
        }
        if local.is_some() {
            let empty = Transcript {
                model: log::NO_WORDS.to_owned(),
                ..Default::default()
            }
            .into_rough();
            if let Some(folder) = target.parent() {
                std::fs::create_dir_all(folder).map_err(|e| AskError::Unwritable(e.to_string()))?;
            }
            return crate::files::write_atomic(target, empty.serialize().as_bytes())
                .map_err(|e| AskError::Unwritable(e.to_string()));
        }
    }
    transcribe::transcribe_file(app, source, target, keyterms, again).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcribe::Word;
    #[test]
    fn local_whole_sources_exclude_excerpts_and_invalid_ids() {
        assert!(whole_source("drive:lecture_55"));
        assert!(whole_source("youtube:abcdefghijk"));
        assert!(whole_source(&format!("sha256:{}", "a".repeat(64))));
        assert!(!whole_source("drive:lecture_55#1-2"));
        assert!(!whole_source("youtube:abcdefghijk#12-23"));
        assert!(!whole_source("sha256:bad"));
    }

    #[test]
    fn shared_excerpts_rebase_words_events_and_hearing_coverage() {
        let key = proxy_source(
            Path::new("/cache"),
            "/cache/cloud/proxies/drive/file/2000-4000.mp4",
        );
        assert_eq!(key.as_deref(), Some("drive:file#2000-4000"));
        let mut parent = Transcript {
            model: transcribe::MODEL.to_owned(),
            words: vec![Word::new("word", 1., 3.)],
            events: vec![transcribe::SoundEvent {
                label: "music".into(),
                start: 3.,
                end: 5.,
            }],
            heard: Some(vec![[1., 3.]]),
            ..Default::default()
        };
        let range = Some("2000-4000");
        assert!(shared_excerpt(parent.clone(), range, true).is_none());
        let part = shared_excerpt(parent.clone(), range, false).unwrap();
        assert_eq!(part.words, vec![Word::new("word", 0., 1.)]);
        assert_eq!(part.heard, Some(vec![[0., 1.]]));
        assert_eq!(part.events[0].start, 1.);
        assert_eq!(part.events[0].end, 2.);
        parent.heard = Some(vec![[1., 5.]]);
        assert!(shared_excerpt(parent.clone(), range, true)
            .unwrap()
            .heard
            .is_none());
        parent.heard = None;
        assert!(shared_excerpt(parent, range, true).is_none());
    }

    #[tokio::test]
    async fn apple_audio_extracts_a_local_file_from_a_cloud_url(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use axum::{routing::get, Router};
        let mut wave = b"RIFF".to_vec();
        wave.extend_from_slice(&16_036u32.to_le_bytes());
        wave.extend_from_slice(b"WAVEfmt ");
        wave.extend_from_slice(&16u32.to_le_bytes());
        for value in [1u16, 1, 8000, 0, 16000, 0, 2, 16] {
            wave.extend_from_slice(&value.to_le_bytes());
        }
        wave.extend_from_slice(b"data");
        wave.extend_from_slice(&16_000u32.to_le_bytes());
        wave.resize(16_044, 0);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/preview", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let route = Router::new().route("/preview", get(move || async move { wave }));
            axum::serve(listener, route).await
        });
        let temp = tempfile::tempdir()?;
        let audio = temp.path().join("speech.m4a");
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            apple_audio(Path::new(&url), &audio),
        )
        .await;
        server.abort();
        result??;
        assert!(transcribe::seconds(&audio).await > 0.9);
        Ok(())
    }

    #[test]
    fn legacy_free_words_are_unheard_in_edit() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("transcript.json");
        std::fs::write(&file,r#"{"model":"apple-speech","words":[{"text":"Hi","start":1,"end":2,"speaker":"guess"}]}"#).unwrap();
        let read = Transcript::read(&file).unwrap();
        assert_eq!(read.heard, Some(vec![]));
        assert_eq!(read.rough.as_deref(), Some("apple-speech"));
        assert_eq!(read.voice_count(), 0);
    }

    #[test]
    fn excerpt_clips_words_and_drops_guessed_voices() {
        let mut words = Transcript {
            model: youtube::MODEL.into(),
            words: vec![
                Word::new("out", 1., 2.),
                Word::new("in", 2., 4.),
                Word::new("out", 4., 5.),
            ],
            ..Default::default()
        };
        words.words[1].speaker = Some("guess".into());
        let rough = excerpt(words, (2.5, 3.8)).unwrap().into_rough();
        assert_eq!(rough.words, vec![Word::new("in", 0., 1.3)]);
        assert_eq!(rough.heard, Some(vec![]));
    }
}
