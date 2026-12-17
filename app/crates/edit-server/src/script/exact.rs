//! Re-hear only the selected stretches of a rough script in one Scribe
//! request. Clock conversion uses actual sample counts, not requested lengths.
//! Keep saved word and clip IDs so corrections and notes remain attached.
use super::tidy::num;
use super::{scripting, store, tidy, turns};
use crate::{transcribe, App};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;

fn stretches(script: &Value) -> Vec<[f64; 2]> {
    if !store::truthy(script.get("rough")) && !store::truthy(script.get("captions")) {
        return vec![];
    }
    let parts = store::parts(script);
    let mut ranges = Vec::new();
    for clip in store::clips(script).iter().filter(|c| !store::is_cut_in(c)) {
        let (a, b) = (num(clip, "startMs"), num(clip, "endMs"));
        let mut add = |lo: f64, hi: f64| {
            if a < hi && b > lo {
                ranges.push([(a - 3000.).max(lo), (b + 3000.).min(hi)]);
            }
        };
        if parts.is_empty() {
            add(0., num(script, "durationMs"));
        }
        for part in parts {
            let lo = num(part, "startMs");
            add(lo, lo + num(part, "durationMs"));
        }
    }
    ranges.sort_by(|[a, _], [b, _]| a.total_cmp(b));
    let mut joined: Vec<[f64; 2]> = vec![];
    for [a, b] in ranges {
        if let Some([_, to]) = joined.last_mut().filter(|[from, to]| {
            a <= *to + 1000. && tidy::part_at(parts, *from) == tidy::part_at(parts, a)
        }) {
            *to = to.max(b);
        } else {
            joined.push([a, b]);
        }
    }
    for span in script
        .get("exact")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let (Some(a), Some(b)) = (
            span.get(0).and_then(Value::as_f64),
            span.get(1).and_then(Value::as_f64),
        ) else {
            continue;
        };
        if a >= b {
            continue;
        }
        let mut rest = Vec::new();
        for [lo, hi] in joined {
            if lo < a {
                rest.push([lo, hi.min(a)]);
            }
            if hi > b {
                rest.push([lo.max(b), hi]);
            }
        }
        joined = rest;
    }
    joined
}

fn retime(
    rough: &[Value],
    heard: &[transcribe::Word],
    lo: f64,
    hi: f64,
) -> Result<Vec<Value>, String> {
    let own = rough
        .iter()
        .map(|w| transcribe::normal(store::text(w, "text")))
        .collect::<Vec<_>>();
    let new = heard
        .iter()
        .map(|w| transcribe::normal(&w.text))
        .collect::<Vec<_>>();
    let mut words = rough.to_vec();
    let mut extra = Vec::new();
    let mut anchors = Vec::new();
    let mut votes =
        std::collections::BTreeMap::<String, std::collections::BTreeMap<String, usize>>::new();
    let mut spoken = Vec::new();
    let mut previous: Option<(usize, usize)> = None;
    // Prevent an unusually sparse caption file from allocating a quadratic alignment matrix.
    if own
        .len()
        .saturating_mul(own.len().abs_diff(new.len()).max(400))
        > 64_000_000
    {
        return Err("The captions differ too much to align this recording safely.".into());
    }
    for (i, j) in transcribe::aligned(&own, &new) {
        let mut matched = vec![(i, j)];
        if let Some((x, y)) = previous {
            let run = i - x;
            let said = j - y;
            if (run <= 3 && said == run)
                || (run <= 6 && said > run && (run == 0 || said - run <= 3))
            {
                matched.extend((0..run).map(|k| (x + k, y + k)));
                for h in heard.get(y + run..j).unwrap_or_default() {
                    extra.push(json!({"id":format!("w-{}",transcribe::uuid()),"text":h.text,"startMs":(h.start*1000.).round().max(lo),"endMs":(h.end*1000.).round().min(hi),"speaker":rough.get(i.saturating_sub(1)).and_then(|w|w.get("speaker"))}));
                }
            }
        }
        for (a, b) in matched {
            let (Some(word), Some(h)) = (words.get_mut(a), heard.get(b)) else {
                continue;
            };
            let at = (h.start * 1000.).round().max(lo);
            anchors.push((a, num(word, "startMs"), at));
            if let Some(heard) = h.speaker.as_ref() {
                if let Some(voice) = word.get("speaker").and_then(Value::as_str) {
                    *votes
                        .entry(heard.clone())
                        .or_default()
                        .entry(voice.into())
                        .or_default() += 1;
                }
                spoken.push((a, heard));
            }
            let fields = store::object(word);
            fields.insert("text".into(), json!(h.text));
            fields.insert("startMs".into(), json!((h.start * 1000.).round().max(lo)));
            fields.insert("endMs".into(), json!((h.end * 1000.).round().min(hi)));
        }
        previous = Some((i + 1, j + 1));
    }
    for (index, heard) in spoken {
        let Some(counts) = votes.get(heard) else {
            continue;
        };
        let Some((voice, &count)) = counts.iter().max_by_key(|(_, n)| *n) else {
            continue;
        };
        if count >= 2 && count * 2 > counts.values().sum::<usize>() {
            if let Some(w) = words.get_mut(index) {
                store::object(w).insert("speaker".into(), json!(voice));
            }
        }
    }
    anchors.sort_by_key(|(i, _, _)| *i);
    for (i, word) in words.iter_mut().enumerate() {
        let j = anchors.partition_point(|(at, _, _)| *at < i);
        let next = anchors.get(j).copied();
        if next.is_some_and(|(at, _, _)| at == i) {
            continue;
        }
        let prior = j.checked_sub(1).and_then(|n| anchors.get(n).copied());
        let old = num(word, "startMs");
        let length = (num(word, "endMs") - old).max(1.);
        let at = match (prior, next) {
            (Some((_, a, x)), Some((_, b, y))) if b > a => {
                x + ((old - a).max(0.) / (b - a) * (y - x).max(0.)).floor()
            }
            (Some((_, a, x)), _) | (_, Some((_, a, x))) => x + old - a,
            _ => old,
        };
        let fields = store::object(word);
        fields.insert("startMs".into(), json!(at));
        fields.insert("endMs".into(), json!(at + length));
    }
    let mut start = lo;
    for word in &mut words {
        start = start.max(num(word, "startMs")).min(hi - 1.);
        store::object(word).insert("startMs".into(), json!(start));
    }
    words.extend(extra);
    words.sort_by(|a, b| num(a, "startMs").total_cmp(&num(b, "startMs")));
    let mut next = hi;
    for word in words.iter_mut().rev() {
        let at = num(word, "startMs");
        let end = num(word, "endMs").min(next).max(at + 1.);
        store::object(word).insert("endMs".into(), json!(end));
        next = at;
    }
    Ok(words)
}

fn apply(
    mut script: Value,
    spans: &[[f64; 2]],
    lengths: &[f64],
    heard: transcribe::Transcript,
) -> Result<Value, String> {
    let old = tidy::words_of(&script);
    let raw = store::words(&script);
    let mut updated = Vec::new();
    let mut previous = 0;
    let mut cursor = 0.;
    for (&[lo, hi], &length) in spans.iter().zip(lengths) {
        let end = cursor + length;
        let first = raw.partition_point(|w| num(w, "startMs") < lo);
        let last = raw.partition_point(|w| num(w, "startMs") < hi);
        updated.extend_from_slice(raw.get(previous..first).unwrap_or_default());
        let words = heard
            .words
            .iter()
            .filter(|w| w.start >= cursor && w.start < end)
            .cloned()
            .map(|mut w| {
                w.start += lo / 1000. - cursor;
                w.end += lo / 1000. - cursor;
                w
            })
            .collect::<Vec<_>>();
        updated.extend(retime(
            raw.get(first..last).unwrap_or_default(),
            &words,
            lo,
            hi,
        )?);
        previous = last;
        cursor = end + 1.;
    }
    updated.extend_from_slice(raw.get(previous..).unwrap_or_default());
    store::object(&mut script).insert("words".into(), Value::Array(updated));
    let words = tidy::words_of(&script);
    let by_id = words
        .iter()
        .enumerate()
        .map(|(i, w)| (w.id.as_str(), i))
        .collect::<std::collections::HashMap<_, _>>();
    let known = old
        .iter()
        .map(|w| w.id.as_str())
        .collect::<std::collections::HashSet<_>>();
    let parts = store::parts(&script);
    let mut clips = tidy::clips_of(store::clips(&script));
    for clip in clips.iter_mut().filter(|clip| !clip.cut_in) {
        if !spans
            .iter()
            .any(|[start, end]| clip.start < *end && clip.end > *start)
        {
            continue;
        }
        let original = clip.clone();
        let words_in = old
            .iter()
            .filter(|w| w.start >= clip.start && w.end <= clip.end)
            .collect::<Vec<_>>();
        let (Some(&mut_a), Some(&mut_b)) = (
            words_in.first().and_then(|w| by_id.get(w.id.as_str())),
            words_in.last().and_then(|w| by_id.get(w.id.as_str())),
        ) else {
            continue;
        };
        let (mut a, mut b) = (mut_a, mut_b);
        let joined = |x: &tidy::Word, y: &tidy::Word| {
            tidy::part_at(parts, x.start) == tidy::part_at(parts, y.start)
                && y.start - x.end <= 300.
                && !tidy::finished(&x.text)
        };
        while let (Some(x), Some(y)) = (a.checked_sub(1).and_then(|i| words.get(i)), words.get(a)) {
            if known.contains(x.id.as_str()) || tidy::hesitant(&x.text) || !joined(x, y) {
                break;
            }
            a -= 1;
        }
        while let (Some(x), Some(y)) = (words.get(b), words.get(b + 1)) {
            if known.contains(y.id.as_str()) || tidy::hesitant(&y.text) || !joined(x, y) {
                break;
            }
            b += 1;
        }
        if let (Some(x), Some(y)) = (words.get(a), words.get(b)) {
            (clip.start, clip.end) =
                tidy::breathe(&words, x.start, y.end, num(&script, "durationMs"));
            if let Some(first) = parts.get(tidy::part_at(parts, x.start)) {
                clip.start = clip.start.max(num(first, "startMs"));
            }
            if let Some(last) = parts.get(tidy::part_at(parts, y.start)) {
                clip.end = clip.end.min(num(last, "startMs") + num(last, "durationMs"));
            }
            tidy::retime_notes(&original, clip, &old, &words);
        }
    }
    store::object(&mut script).insert("clips".into(), json!(tidy::values_of(&clips)));
    Ok(script)
}

fn credit_key(id: &str) -> String {
    crate::jobs::key_of(super::imports::KIND, id, "exact")
}

pub(crate) fn waits(app: &App, id: &str) -> bool {
    app.jobs.get(&credit_key(id)).is_some()
}

pub(crate) async fn refine(app: &App, dir: &Path) -> Result<(), String> {
    let id = dir
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("Unknown script.")?;
    let gate = {
        let mut gates = app.script.exact.lock();
        gates.retain(|_, gate| gate.strong_count() > 0);
        let gate = gates
            .get(id)
            .and_then(std::sync::Weak::upgrade)
            .unwrap_or_default();
        gates.insert(id.to_owned(), std::sync::Arc::downgrade(&gate));
        gate
    };
    let _turn = gate.lock().await;
    let result = run(app, dir).await;
    if let Err(error) = &result {
        if crate::failure::kind_of(&crate::failure::Failure::new(error.as_str()))
            == crate::failure::Kind::Quota
        {
            let mut args = serde_json::Map::new();
            args.insert("waiting_on".into(), json!("exact"));
            let key = app.jobs.begin(
                super::imports::KIND,
                id,
                args,
                "exact",
                Some("waiting for transcription credit"),
            );
            app.jobs.settle_with(
                &key,
                crate::jobs::State::Waiting,
                crate::jobs::Settled {
                    retry_at: Some(
                        crate::files::now_ms()
                            + crate::failure::scaled(crate::failure::QUOTA_EVERY_MS),
                    ),
                    ..Default::default()
                },
            );
        }
    } else if waits(app, id) {
        app.jobs.end(&credit_key(id));
    }
    result
}

pub(super) fn after_revision(app: &std::sync::Arc<App>, id: &str, dir: &Path) {
    let (app, id, dir) = (std::sync::Arc::clone(app), id.to_owned(), dir.to_owned());
    tokio::spawn(async move {
        if tokio::time::timeout(
            std::time::Duration::from_secs(7200),
            app.script.jobs.finished(&id),
        )
        .await
        .is_err()
        {
            return;
        }
        if let Err(error) = refine(&app, &dir).await {
            crate::diag::warn("script", &format!("{id}: hearing revised footage: {error}"));
        }
    });
}

async fn run(app: &App, dir: &Path) -> Result<(), String> {
    let script = store::read(dir).map_err(|e| e.message)?;
    let spans = stretches(&script);
    if spans.is_empty() {
        return Ok(());
    }
    let source = scripting::footage_path(dir, &script);
    let source = if source.is_file() {
        source.to_string_lossy().into_owned()
    } else {
        super::cloud::preview_url(app, &super::data_of(app), store::text(&script, "id"))
            .await
            .ok_or("The preview is missing here and in the cloud.")?
    };
    let revision = script.get("revision").cloned();
    let terms = turns::names_of(app, dir, &script).await;
    let key = json!([
        script.get("sourceUrl"),
        script.get("parts"),
        script.get("durationMs"),
        spans,
        terms
    ]);
    let work = dir
        .join("exact")
        .join(format!("{:x}", Sha256::digest(key.to_string().as_bytes())));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let seconds = spans
        .iter()
        .map(|[a, b]| [a / 1000., b / 1000.])
        .collect::<Vec<_>>();
    let (heard, lengths) = transcribe::joined::hear(app, &source, &seconds, &work, &terms).await?;
    if heard.words.is_empty() || lengths.len() != spans.len() {
        return Err("The selected footage could not be heard.".into());
    }
    let ranges = spans.clone();
    let mut changed = tokio::task::spawn_blocking(move || apply(script, &ranges, &lengths, heard))
        .await
        .map_err(|e| e.to_string())??;
    turns::fix_spills(app, dir, &mut changed, Some(&spans)).await;
    let clips =
        super::edits::check_clips(store::clips(&changed).to_vec(), num(&changed, "durationMs"))
            .map_err(|e| e.message)?;
    let mut exact = changed
        .get("exact")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let kept = changed.get("exactKeyterms").and_then(Value::as_array);
    let shared = terms
        .iter()
        .filter(|name| {
            exact.is_empty()
                || kept.is_some_and(|v| {
                    v.iter()
                        .any(|k| k.as_str().is_some_and(|s| s.eq_ignore_ascii_case(name)))
                })
        })
        .collect::<Vec<_>>();
    exact.extend(spans.iter().map(|s| json!(s)));
    exact.sort_by(|a, b| {
        a.get(0)
            .and_then(Value::as_f64)
            .partial_cmp(&b.get(0).and_then(Value::as_f64))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    // Hold only for local persistence. Never block a correction on transcription.
    let gate = app.script.save_lock(dir);
    let _save = gate.lock();
    let fresh = store::read(dir).map_err(|e| e.message)?;
    if fresh.get("revision") != revision.as_ref() {
        return Err("The script changed while the selected lines were being heard.".into());
    }
    let saved = app
        .script
        .update(
            dir,
            |kept| {
                let fields = store::object(kept);
                fields.insert("exact".into(), Value::Array(exact));
                fields.insert("exactKeyterms".into(), json!(shared));
                fields.insert("words".into(), json!(store::words(&changed)));
                fields.insert("clips".into(), Value::Array(clips));
            },
            false,
        )
        .map_err(|e| e.message)?;
    super::versions::keep(dir, super::versions::Author::Claude, &fresh, &saved);
    Ok(())
}

#[test]
fn selected_stretches_respect_recording_boundaries_and_prior_hearings() {
    let script = json!({"rough":true,"parts":[{"startMs":0,"durationMs":5000},{"startMs":5000,"durationMs":8000}],"clips":[{"startMs":4000,"endMs":6500}],"exact":[[1200,3400]]});
    assert_eq!(
        stretches(&script),
        [[1000., 1200.], [3400., 5000.], [5000., 9500.]]
    );
}

#[test]
fn retime_keeps_ids_and_restores_a_dropped_word() {
    let rough = [
        json!({"id":"a","text":"I","startMs":200,"endMs":300}),
        json!({"id":"b","text":"there","startMs":800,"endMs":900}),
    ];
    let heard = ["I", "was", "there"]
        .into_iter()
        .zip([0.25, 0.5, 0.75])
        .map(|(text, start)| transcribe::Word {
            text: text.into(),
            start,
            end: start + 0.1,
            speaker: None,
            confidence: None,
        })
        .collect::<Vec<_>>();
    let fixed = retime(&rough, &heard, 0., 1000.).unwrap();
    assert_eq!(
        fixed
            .iter()
            .map(|w| store::text(w, "text"))
            .collect::<Vec<_>>(),
        ["I", "was", "there"]
    );
    assert_eq!(fixed.first().map(|w| store::text(w, "id")), Some("a"));
    assert_eq!(fixed.last().map(|w| store::text(w, "id")), Some("b"));
    assert_eq!(fixed.last().map(|w| num(w, "startMs")), Some(750.));
}

#[test]
fn refinement_follows_corrected_words_without_crossing_recordings() {
    let script = json!({"rough":true,"durationMs":2000,
        "parts":[{"startMs":0,"durationMs":1000},{"startMs":1000,"durationMs":1000}],
        "corrections":{"b":"Jane"},
        "words":[{"id":"a","text":"I","startMs":100,"endMs":200},{"id":"b","text":"Jean","startMs":800,"endMs":990},{"id":"c","text":"next","startMs":1300,"endMs":1500}],
        "clips":[{"id":"one","startMs":0,"endMs":1000,"notes":[
            {"id":"n","text":"check","anchor":{"start":2,"end":6,"quote":"Jane"}},
            {"id":"gap","text":"keep this"}]},
            {"id":"two","startMs":1200,"endMs":1600}]
    });
    let heard = transcribe::Transcript {
        words: vec![
            transcribe::Word::new("I", 0.1, 0.2),
            transcribe::Word::new("saw", 0.3, 0.4),
            transcribe::Word::new("Jean", 0.8, 0.99),
        ],
        ..Default::default()
    };
    let refined = apply(script, &[[0., 1000.]], &[1.], heard).unwrap();
    assert_eq!(refined.pointer("/clips/0/endMs"), Some(&json!(1000)));
    assert_eq!(
        refined.pointer("/clips/0/notes/0/anchor"),
        Some(&json!({"start":6,"end":10,"quote":"Jane"}))
    );
    assert_eq!(
        refined.pointer("/clips/0/notes/1/text"),
        Some(&json!("keep this"))
    );
    assert_eq!(refined.pointer("/clips/1/startMs"), Some(&json!(1200)));
    assert_eq!(refined.pointer("/words/2/id"), Some(&json!("b")));
}
