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

async fn free(app: &App, source: &str, target: &Path) -> Option<Transcript> {
    let video = video(app, source);
    if video.is_none() && speech::helper().is_none() {
        return None;
    }
    let seconds = transcribe::seconds(Path::new(source)).await;
    if seconds <= 300. {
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
    let apple = target.with_file_name("first-apple.json");
    let heard = speech::hear(Path::new(source), &apple, seconds * 1000., None).await;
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

pub(super) async fn run(
    app: &App,
    source: &str,
    target: &Path,
    keyterms: &[String],
    again: bool,
    whole: bool,
) -> Result<(), AskError> {
    if !again && !whole {
        if let Some(words) = free(app, source, target).await {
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
    }
    transcribe::transcribe_file(app, source, target, keyterms, again).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcribe::Word;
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
