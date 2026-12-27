//! Hand a script's timings to Edit on each original's clock. Only a
//! verified full transcript may populate the full-hearing slot. Captions
//! and Apple transcripts go in the partial slot with exact speech spans.
use super::store;
use crate::fields::Fields as _;
use crate::{
    cloud_media,
    transcribe::{self, Transcript, Word},
    App,
};
use serde_json::Value;
use std::path::Path;

fn own(
    script: &Value,
    index: usize,
    offset: f64,
    length: f64,
    whole: Option<Transcript>,
) -> Transcript {
    let mut out = Transcript::default();
    let tag = format!("{}:", index + 1);
    let joined = !store::parts(script).is_empty();
    let strip = |s: &str| {
        if !joined || !s.contains(':') {
            Some(s.to_owned())
        } else {
            s.strip_prefix(&tag).map(str::to_owned)
        }
    };
    let exact = script
        .items("exact")
        .iter()
        .filter_map(|span| {
            let a = span.get(0)?.as_f64()?.max(offset);
            let b = span.get(1)?.as_f64()?.min(offset + length);
            (b > a).then_some([(a - offset) / 1000., (b - offset) / 1000.])
        })
        .collect::<Vec<_>>();
    let rough = whole.is_none();
    for word in store::words(script) {
        let start = (word.number_or_zero("startMs") - offset) / 1000.;
        let end = (word.number_or_zero("endMs") - offset).max(0.) / 1000.;
        if start < 0. || start >= length / 1000. {
            continue;
        }
        let mid = (start + end) / 2.;
        let speaker = if !rough || exact.iter().any(|[a, b]| mid >= *a && mid < *b) {
            word.string("speaker").and_then(strip)
        } else {
            None
        };
        out.words.push(Word {
            text: word.text("text").into(),
            start,
            end,
            speaker,
            confidence: None,
        });
    }
    if let Some(t) = whole {
        if !t
            .words
            .iter()
            .map(|w| &w.text)
            .eq(out.words.iter().map(|w| &w.text))
        {
            return t;
        }
        out = t;
    } else {
        let first = if store::truthy(script.get("captions")) {
            crate::ideas::youtube::MODEL
        } else {
            super::speech::MODEL
        };
        out.model = if exact.is_empty() {
            first
        } else {
            transcribe::MODEL
        }
        .into();
        if !exact.is_empty() {
            out.keyterms = script
                .items("exactKeyterms")
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
        }
        out.rough = Some(first.into());
        out.heard = Some(exact);
    }
    for (key, name) in script.object("speakers").into_iter().flatten() {
        if let Some(speaker) =
            strip(key).filter(|s| out.words.iter().any(|w| w.speaker.as_ref() == Some(s)))
        {
            if let Some(name) = name.as_str() {
                out.speakers.insert(speaker, name.into());
            }
        }
    }
    out
}

pub(crate) async fn share(app: &App, dir: &Path, script: &Value) {
    if !app.cloud.enabled() || store::words(script).is_empty() {
        return;
    }
    let parts = store::parts(script);
    for index in 0..parts.len().max(1) {
        let part = parts.get(index).unwrap_or(script);
        let url = part.text(if parts.is_empty() { "sourceUrl" } else { "url" });
        let source = part
            .owned_string("mediaSource")
            .or_else(|| super::sources::video_id(url).map(|id| format!("youtube:{id}")))
            .or_else(|| {
                super::imports::drive_of(url)
                    .ok()
                    .and_then(|(folder, id)| (!folder).then(|| format!("drive:{id}")))
            });
        let Some(source) = source else {
            continue;
        };
        let Some(prefix) = cloud_media::analysis_prefix(&source) else {
            continue;
        };
        let folder = dir.join("transcript").join(if parts.is_empty() {
            "whole".to_owned()
        } else {
            format!("part-{:02}", index + 1)
        });
        let whole = std::fs::read_to_string(folder.join("source.txt"))
            .ok()
            .filter(|s| *s == format!("{source}\ntranscript.json"))
            .and_then(|_| Transcript::read(&folder.join("transcript.json")))
            .filter(|t| t.model.starts_with("scribe") && t.heard.is_none() && !t.words.is_empty());
        let words = own(
            script,
            index,
            part.number_or_zero("startMs"),
            part.number_or_zero("durationMs"),
            whole,
        );
        if words.words.is_empty() {
            continue;
        }
        let prior = cloud_media::shared_words(app, &prefix, dir).await;
        if let Some((raw, _)) = &prior {
            if let Some(prior) = serde_json::from_str(raw)
                .ok()
                .as_ref()
                .and_then(Transcript::from_json)
            {
                if prior.heard.is_none()
                    || words
                        .heard
                        .as_ref()
                        .is_some_and(|spans| transcribe::hears_all(prior.heard.as_deref(), spans))
                {
                    continue;
                }
            }
        }
        let name = if words.heard.is_some() {
            "transcript-kept.json"
        } else {
            "transcript.json"
        };
        let key = format!("{prefix}{name}");
        // An unavailable cloud lookup must not overwrite an existing hearing.
        if prior.is_none() && !matches!(app.cloud.has(&key).await, Ok(false)) {
            continue;
        }
        if let Err(e) = app
            .cloud
            .upload_bytes(words.serialize().into_bytes(), &key)
            .await
        {
            crate::diag::warn!(
                "script",
                "Could not share words for {source}: {}",
                e.message()
            );
        }
    }
}

#[test]
fn handoff_offsets_spans_and_keeps_only_their_speakers() {
    let script = serde_json::json!({"parts":[{},{}],"captions":true,"exact":[[4000,6100]],"words":[{"text":"a","startMs":1000,"endMs":2000},{"text":"b","speaker":"2:s","startMs":5000,"endMs":5300},{"text":"c","speaker":"2:s","startMs":6800,"endMs":7000}],"speakers":{"2:s":"Amy"}});
    let out = own(&script, 1, 5000., 3000., None);
    assert_eq!(out.heard, Some(vec![[0., 1.1]]));
    assert_eq!(out.words.len(), 2);
    assert_eq!(
        out.words.first().and_then(|w| w.speaker.as_deref()),
        Some("s")
    );
    assert_eq!(out.words.last().and_then(|w| w.speaker.as_deref()), None);
    assert_eq!(out.speakers.get("s").map(String::as_str), Some("Amy"));
}
