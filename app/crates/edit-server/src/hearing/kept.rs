//! All times here are seconds. One Scribe request covers all newly kept
//! ranges. The one-second silences between them belong to no source.
use super::*;
use sha2::{Digest, Sha256};

type Span = [f64; 2];

fn union(mut spans: Vec<Span>, gap: f64) -> Vec<Span> {
    spans.sort_by(|[a, _], [b, _]| a.total_cmp(b));
    let mut result: Vec<Span> = Vec::new();
    for [from, to] in spans {
        match result.last_mut() {
            Some([_, end]) if from <= *end + gap => *end = end.max(to),
            _ => result.push([from, to]),
        }
    }
    result
}

fn missing(kept: &[Span], heard: &[Span], length: f64) -> Vec<Span> {
    let padded = kept
        .iter()
        .filter(|[a, b]| a.is_finite() && b.is_finite() && b > a && *b > 0. && *a < length)
        .map(|[a, b]| [(a - 3.).max(0.), (b + 3.).min(length)])
        .collect();
    let mut spans = union(padded, 6.);
    for &[a, b] in heard {
        spans = spans
            .into_iter()
            .flat_map(|[x, y]| {
                if b <= x || a >= y {
                    return [Some([x, y]), None];
                }
                // A sliver under two seconds is inside the previous padding.
                [
                    (a - x >= 2.).then_some([x, a]),
                    (y - b >= 2.).then_some([b, y]),
                ]
            })
            .flatten()
            .collect();
    }
    spans
}

fn contains(spans: &[Span], at: f64) -> bool {
    spans
        .get(spans.partition_point(|[_, b]| *b <= at))
        .is_some_and(|[a, _]| *a <= at)
}

fn merge(
    mut old: Transcript,
    spans: &[Span],
    lengths: &[f64],
    source_length: f64,
    mut fresh: Transcript,
    names: &[String],
    again: bool,
) -> Transcript {
    let mut at = 0.;
    let starts: Vec<_> = lengths
        .iter()
        .map(|length| {
            let start = at;
            at += length + 1.;
            start
        })
        .collect();
    let restore = |start: &mut f64, end: &mut f64| {
        let mid = (*start + *end) / 2.;
        let i = starts.partition_point(|a| *a <= mid).checked_sub(1)?;
        let offset = *starts.get(i)?;
        let length = *lengths.get(i)?;
        if mid >= offset + length {
            return None;
        }
        let &[from, to] = spans.get(i)?;
        let on_source = |t: f64| (from + (t - offset).clamp(0., length)).min(to);
        *start = on_source(*start);
        *end = on_source(*end);
        Some(i)
    };
    let round = old
        .words
        .iter()
        .filter_map(|w| w.speaker.as_ref())
        .chain(old.speakers.keys())
        .chain(old.roles.keys())
        .chain(old.colors.keys())
        .chain(old.looks.keys())
        .chain(old.cameras.keys())
        .map(|s| {
            s.strip_prefix('h')
                .and_then(|s| s.split_once(':'))
                .and_then(|(n, _)| n.parse::<u64>().ok())
                .unwrap_or(1)
        })
        .max()
        .unwrap_or(0);
    let mut inner = spans.to_vec();
    fresh.words.retain_mut(|w| {
        let Some(i) = restore(&mut w.start, &mut w.end) else {
            return false;
        };
        let (Some(&[from, to]), Some([left, right])) = (spans.get(i), inner.get_mut(i)) else {
            return false;
        };
        // A cut can clip a syllable, the physical start and end of the
        // recording cannot. Dropping either there loses real words when
        // no rough transcript was available.
        let first = from > 0. && w.start <= from + 0.08;
        let last = to < source_length && w.end >= to - 0.08;
        if first {
            *left = left.max(w.end)
        }
        if last {
            *right = right.min(w.start)
        }
        if first || last {
            return false;
        }
        if round > 0 {
            if let Some(id) = &mut w.speaker {
                *id = format!("h{}:{id}", round.saturating_add(1))
            }
        }
        true
    });
    old.words
        .retain(|w| !contains(&inner, (w.start + w.end) / 2.));
    old.words.extend(fresh.words);
    old.words
        .sort_by(|a, b| a.start.total_cmp(&b.start).then(a.end.total_cmp(&b.end)));
    fresh
        .events
        .retain_mut(|e| restore(&mut e.start, &mut e.end).is_some());
    old.events
        .retain(|e| !contains(spans, (e.start + e.end) / 2.));
    old.events.extend(fresh.events);
    old.events
        .sort_by(|a, b| a.start.total_cmp(&b.start).then(a.end.total_cmp(&b.end)));
    let first = old.heard.as_ref().is_some_and(Vec::is_empty);
    if first && old.rough.is_none() && old.model != fresh.model {
        old.rough = Some(old.model.clone())
    }
    old.keyterms = names
        .iter()
        .filter(|name| {
            first
                || again
                || old
                    .keyterms
                    .iter()
                    .any(|had| had.to_lowercase() == name.to_lowercase())
        })
        .cloned()
        .collect();
    old.model = fresh.model;
    if let Some(mut heard) = old.heard.take() {
        heard.extend_from_slice(spans);
        old.heard = Some(union(heard, 0.));
    }
    old
}

pub(super) async fn refine(
    app: &Arc<App>,
    source: &str,
    target: &Path,
    before: Transcript,
    kept: &[Span],
    names: &[String],
    again: bool,
) -> Result<bool, String> {
    if kept.is_empty() || (!again && transcribe::hears_all(before.heard.as_deref(), kept)) {
        return Ok(false);
    }
    let mut length = transcribe::seconds(Path::new(source)).await;
    if length <= 0. {
        length = kept
            .iter()
            .map(|[_, to]| *to)
            .chain(before.words.iter().map(|w| w.end))
            .fold(0., f64::max)
    }
    let heard = before.heard.as_deref().unwrap_or_default();
    let spans = missing(kept, if again { &[] } else { heard }, length);
    if spans.is_empty() {
        return Ok(false);
    }
    let total = spans.iter().map(|[a, b]| b - a).sum::<f64>();
    let whole = before.heard.as_ref().is_some_and(Vec::is_empty) && total >= 0.85 * length;
    let key = Sha256::digest(
        serde_json::json!([spans, names, whole])
            .to_string()
            .as_bytes(),
    );
    let work = target.with_file_name("kept").join(format!("{key:x}"));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    log::line(&format!(
        "{}: Scribe hears {} of {}",
        log::label_of(source),
        log::clock(if whole { length } else { total }),
        log::clock(length)
    ));
    let result = if whole {
        let path = work.join("whole.json");
        if !path.is_file() {
            transcribe::transcribe_file(app, source, &path, names, false)
                .await
                .map_err(|e| e.to_string())?
        }
        (
            Transcript::read(&path).ok_or("the new words don't read")?,
            vec![],
        )
    } else {
        transcribe::joined::hear(app, source, &spans, &work, names).await?
    };
    // Naming and the watch may have updated the old speaker records. A
    // concurrent replacement or deletion takes precedence over this hearing.
    let Some(now) = Transcript::read(target) else {
        return Ok(false);
    };
    if now.heard != before.heard || now.model != before.model || now.words != before.words {
        return Ok(false);
    }
    let next = if whole {
        result.0
    } else {
        merge(now, &spans, &result.1, length, result.0, names, again)
    };
    crate::files::write_atomic(target, next.serialize().as_bytes()).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_dir_all(work);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcribe::{SoundEvent, Word};

    #[test]
    fn pads_joins_and_subtracts_earlier_hearings() {
        assert_eq!(
            missing(&[[100., 110.], [10., 20.], [24., 30.]], &[], 600.),
            [[7., 33.], [97., 113.]]
        );
        assert_eq!(missing(&[[10., 60.]], &[[7., 33.]], 600.), [[33., 63.]]);
        assert!(missing(&[[10., 31.]], &[[7., 33.]], 600.).is_empty());
        assert_eq!(
            missing(&[[0., 90.]], &[[7., 33.], [40., 60.]], 91.),
            [[0., 7.], [33., 40.], [60., 91.]]
        );
    }

    fn voice(text: &str, start: f64) -> Word {
        Word {
            speaker: Some("speaker_0".into()),
            confidence: Some(0.37),
            ..Word::new(text, start, start + 0.25)
        }
    }
    fn event(start: f64) -> SoundEvent {
        SoundEvent {
            start,
            end: start + 0.5,
            label: "music".into(),
        }
    }

    #[test]
    fn restores_sample_clock_and_keeps_names_on_their_own_voices() {
        let rough = Transcript {
            model: "apple-speech".into(),
            heard: Some(vec![]),
            words: vec![
                Word::new("edge", 7., 7.2),
                Word::new("rough", 12., 12.5),
                Word::new("later", 50., 50.5),
            ],
            ..Default::default()
        };
        let paid = Transcript {
            model: transcribe::MODEL.into(),
            words: vec![
                voice("fragment", 0.),
                voice("Where", 5.),
                voice("gap", 26.),
                voice("Now", 27.5),
            ],
            events: vec![event(1.), event(27.5)],
            ..Default::default()
        };
        let mut first = merge(
            rough,
            &[[7., 33.], [97., 113.]],
            &[25.5, 16.],
            120.,
            paid,
            &["Kim".into()],
            false,
        );
        assert_eq!(
            first
                .words
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>(),
            ["edge", "Where", "later", "Now"]
        );
        assert_eq!(first.words[3], voice("Now", 98.));
        assert_eq!(first.events, [event(8.), event(98.)]);
        first.speakers.insert("speaker_0".into(), "Kim".into());
        let next = Transcript {
            model: transcribe::MODEL.into(),
            words: vec![voice("Home", 17.)],
            ..Default::default()
        };
        let second = merge(
            first,
            &[[33., 63.]],
            &[30.],
            120.,
            next,
            &["Kim".into(), "Pat".into()],
            false,
        );
        assert_eq!(second.words[2].speaker.as_deref(), Some("h2:speaker_0"));
        assert!(!second.speakers.contains_key("h2:speaker_0"));
        assert_eq!(second.keyterms, ["Kim"]);
        assert_eq!(second.heard, Some(vec![[7., 63.], [97., 113.]]));
        assert_eq!(second.rough.as_deref(), Some("apple-speech"));
    }

    #[test]
    fn words_on_the_actual_recording_edges_are_not_cut_fragments() {
        let original = Transcript {
            heard: Some(vec![]),
            ..Default::default()
        };
        let paid = Transcript {
            words: vec![
                voice("first", 0.),
                voice("cut", 9.75),
                voice("cut", 11.),
                voice("last", 20.75),
            ],
            ..Default::default()
        };
        let edited = merge(
            original,
            &[[0., 10.], [90., 100.]],
            &[10., 10.],
            100.,
            paid,
            &[],
            false,
        );
        assert_eq!(edited.words, vec![voice("first", 0.), voice("last", 99.75)]);
    }

    #[test]
    fn repairing_a_whole_hearing_replaces_only_the_requested_events() {
        let old = Transcript {
            model: transcribe::MODEL.into(),
            events: vec![event(2.), event(35.)],
            ..Default::default()
        };
        let fresh = Transcript {
            model: transcribe::MODEL.into(),
            events: vec![event(4.)],
            ..Default::default()
        };
        let repaired = merge(
            old,
            &[[30., 40.]],
            &[10.],
            100.,
            fresh,
            &["Kim".into()],
            true,
        );
        assert_eq!(repaired.events, [event(2.), event(34.)]);
        assert_eq!(repaired.heard, None);
        assert_eq!(repaired.keyterms, ["Kim"]);
    }
}
