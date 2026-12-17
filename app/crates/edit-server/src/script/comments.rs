//! Where a producer's note belongs in the editing agent's timeline. Use
//! already cached words only. A silent card has no word times, so its text
//! supplies the fraction through the clip instead.
use crate::{
    transcribe::{Transcript, Word},
    App,
};
use edit_core::{Clip, ClipContent, Project};
use std::collections::HashMap;

fn normal(word: &str) -> String {
    icu_normalizer::DecomposingNormalizer::new_nfkd()
        .normalize_iter(word.to_lowercase().chars())
        .filter(|c| c.is_alphanumeric())
        .collect()
}

fn quote_start(words: &[&Word], quote: &str) -> Option<usize> {
    let wanted = quote
        .split_whitespace()
        .map(normal)
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>();
    if wanted.is_empty() {
        return None;
    }
    let said = words.iter().map(|w| normal(&w.text)).collect::<Vec<_>>();
    let mut best = (0, 0);
    for (index, word) in said.iter().enumerate() {
        if wanted.first() != Some(word) {
            continue;
        }
        let matched = said
            .iter()
            .skip(index)
            .filter(|s| !s.is_empty())
            .zip(&wanted)
            .take_while(|(a, b)| a == b)
            .count();
        if matched > best.1 {
            best = (index, matched);
        }
        if matched == wanted.len() {
            break;
        }
    }
    (best.1 >= wanted.len().min(3)).then_some(best.0)
}

fn heard_at(clip: &Clip, fps: f64, words: &[Word], on: &str) -> Option<i64> {
    let (from, speed) = match clip.content {
        ClipContent::Video {
            source_in, speed, ..
        }
        | ClipContent::Audio {
            source_in, speed, ..
        } if speed > 0. && fps > 0. => (source_in, speed),
        _ => return None,
    };
    let to = from + clip.duration as f64 * speed / fps;
    let playing = words
        .iter()
        .filter(|w| w.end > from && w.start < to)
        .collect::<Vec<_>>();
    let at = playing.get(quote_start(&playing, on)?)?.start;
    let delta = ((at - from) / speed * fps).round() as i64;
    Some(
        clip.start
            .saturating_add(delta.clamp(0, (clip.duration - 1).max(0))),
    )
}

fn through(text: &str, on: &str) -> Option<f64> {
    if text.is_empty() {
        return None;
    }
    let lower = text.to_lowercase();
    let start = lower.find(&on.trim().to_lowercase())?;
    Some(lower.get(..start)?.encode_utf16().count() as f64 / text.encode_utf16().count() as f64)
}

#[derive(Default)]
pub(crate) struct Cached(HashMap<String, Option<Transcript>>);

impl Cached {
    pub(crate) fn at(
        &mut self,
        app: Option<&App>,
        project: &Project,
        clip: &Clip,
        words: Option<&str>,
        on: Option<&str>,
    ) -> i64 {
        let Some(on) = on.filter(|q| !q.trim().is_empty()) else {
            return clip.start;
        };
        if let Some(app) = app {
            let audio = clip.link.as_ref().and_then(|link| {
                project.clips.iter().find(|c| {
                    c.link.as_ref() == Some(link) && matches!(c.content, ClipContent::Audio { .. })
                })
            });
            for played in [Some(clip), audio].into_iter().flatten() {
                let Some(id) = played.media_id() else {
                    continue;
                };
                let id = crate::captions_core::sound_source_id(project, id);
                let Some(heard) = self.0.entry(id.clone()).or_insert_with(|| {
                    crate::captions_core::cached_transcript(app, project.media(&id)?)
                }) else {
                    continue;
                };
                if let Some(frame) = heard_at(played, project.fps(), &heard.words, on) {
                    return frame;
                }
            }
        }
        let delta = (words.and_then(|t| through(t, on)).unwrap_or_default() * clip.duration as f64)
            .round() as i64;
        clip.start
            .saturating_add(delta.clamp(0, (clip.duration - 1).max(0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn comments_follow_the_longest_phrase_and_recording_speed() {
        let words = [
            "A",
            "grandmother",
            "keeps",
            "other",
            "people's",
            "children,",
            "for",
            "the",
            "weekend.",
        ]
        .into_iter()
        .map(|word| Word::new(word, 0., 1.))
        .collect::<Vec<_>>();
        let refs = words.iter().collect::<Vec<_>>();
        assert_eq!(quote_start(&refs, "other people's children for"), Some(3));
        assert_eq!(quote_start(&refs, "Children for the weekend"), Some(5));
        assert_eq!(quote_start(&refs, "keeps other people's kids"), Some(2));
        assert_eq!(quote_start(&refs, "nothing like this was said"), None);
        assert_eq!(quote_start(&refs, "weekend"), Some(8));
        let words = ["Then", "the", "call", "came", "in"]
            .into_iter()
            .enumerate()
            .map(|(n, s)| Word::new(s, 10. + 0.5 * n as f64, 10.4 + 0.5 * n as f64))
            .collect::<Vec<_>>();
        for (speed, on) in [(1., "the call came"), (2., "call came in")] {
            let c=crate::script_layout::clip(json!({"id":"v","track":"v1","type":"video","media":"m","start":300,"duration":90,"source_in":10.,"speed":speed,"color":"blue"})).unwrap();
            assert_eq!(heard_at(&c, 30., &words, on), Some(315));
            assert_eq!(heard_at(&c, 30., &words, "a different line entirely"), None);
        }
        assert_eq!(
            through("Then the call came in.", "call came"),
            Some(9. / 22.)
        );
        assert_eq!(through("Then the call came in.", "never"), None);
    }
}

#[test]
fn compatibility_characters_and_accents_match_the_transcript() {
    assert_eq!(normal("ÉLÈVE"), "eleve");
    assert_eq!(normal("Oﬃce-１２"), "office12");
}
