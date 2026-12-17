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
    voices: &mut turns::Voices,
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
                    let id = format!("w-{}", transcribe::uuid());
                    if let Some(voice) = &h.speaker {
                        voices.insert(id.clone(), voice.clone());
                    }
                    extra.push(json!({"id":id,"text":h.text,"startMs":(h.start*1000.).round().max(lo),"endMs":(h.end*1000.).round().min(hi),"speaker":rough.get(i.saturating_sub(1)).and_then(|w|w.get("speaker"))}));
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
                voices.insert(store::text(word, "id").to_owned(), heard.clone());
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

// The plan addresses positions ("w12"), the script saves persistent IDs. Resolve
// both ends against the old transcript before growing either end over insertions.
struct Mapping<'a> {
    old: &'a [tidy::Word],
    words: &'a [tidy::Word],
    parts: &'a [Value],
    by_id: std::collections::HashMap<&'a str, usize>,
    known: std::collections::HashSet<&'a str>,
}

impl<'a> Mapping<'a> {
    fn new(old: &'a [tidy::Word], words: &'a [tidy::Word], parts: &'a [Value]) -> Self {
        Self {
            old,
            words,
            parts,
            by_id: words
                .iter()
                .enumerate()
                .map(|(i, w)| (w.id.as_str(), i))
                .collect(),
            known: old.iter().map(|w| w.id.as_str()).collect(),
        }
    }

    fn grown(&self, first: usize, last: usize) -> Option<(usize, usize)> {
        let at = |i: usize| self.by_id.get(self.old.get(i)?.id.as_str()).copied();
        let (mut a, mut b) = (at(first)?, at(last)?);
        if b < a {
            return None;
        }
        let joined = |x: &tidy::Word, y: &tidy::Word| {
            tidy::part_at(self.parts, x.start) == tidy::part_at(self.parts, y.start)
                && y.start - x.end <= 300.
                && !tidy::finished(&x.text)
        };
        let added = |word: &tidy::Word| {
            !self.known.contains(word.id.as_str()) && !tidy::hesitant(&word.text)
        };
        while let (Some(x), Some(y)) = (
            a.checked_sub(1).and_then(|i| self.words.get(i)),
            self.words.get(a),
        ) {
            if !added(x) || !joined(x, y) {
                break;
            }
            a -= 1;
        }
        while let (Some(x), Some(y)) = (self.words.get(b), self.words.get(b + 1)) {
            if !added(y) || !joined(x, y) {
                break;
            }
            b += 1;
        }
        Some((a, b))
    }

    fn replan(&self, mut plan: Value) -> Option<Value> {
        for item in plan.get_mut("items")?.as_array_mut()? {
            if store::text(item, "kind") != "clip" {
                continue;
            }
            let pos = |key: &str| super::plan::word_at(self.old.len(), item.get(key)?.as_str());
            let (a, b) = self.grown(pos("firstWordId")?, pos("lastWordId")?)?;
            let fields = store::object(item);
            fields.insert("firstWordId".into(), json!(format!("w{a}")));
            fields.insert("lastWordId".into(), json!(format!("w{b}")));
        }
        Some(plan)
    }
}

fn touches(clip: &tidy::Clip, spans: &[[f64; 2]]) -> bool {
    !clip.cut_in
        && spans
            .iter()
            .any(|[start, end]| clip.start < *end && clip.end > *start)
}

// Relative to the locally spoken level (90th percentile over the surrounding
// minute). Never trim a partial or damaged waveform as though it were silence.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn silent(clip: &tidy::Clip, peaks: &[f32]) -> bool {
    let index = |at: f64| (at / tidy::PEAK_MS) as usize;
    let Some(inside) = peaks.get(index(clip.start)..index(clip.end)) else {
        return false;
    };
    if clip.cut_in || inside.is_empty() {
        return false;
    }
    let mut around = peaks
        .get(index(clip.start - 30_000.)..index(clip.end + 30_000.).min(peaks.len()))
        .unwrap_or_default()
        .to_vec();
    if around.is_empty() || around.iter().any(|v| !v.is_finite() || *v < 0.) {
        return false;
    }
    let rank = around.len() * 9 / 10;
    let (_, level, _) = around.select_nth_unstable_by(rank, f32::total_cmp);
    inside.iter().all(|peak| *peak <= *level * 0.2)
}

fn apply(
    mut script: Value,
    spans: &[[f64; 2]],
    lengths: &[f64],
    heard: transcribe::Transcript,
    plan: Option<Value>,
    peaks: &[f32],
    voices: &mut turns::Voices,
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
            voices,
        )?);
        previous = last;
        cursor = end + 1.;
    }
    updated.extend_from_slice(raw.get(previous..).unwrap_or_default());
    store::object(&mut script).insert("words".into(), Value::Array(updated));
    let words = tidy::words_of(&script);
    let parts = store::parts(&script);
    let map = Mapping::new(&old, &words, parts);
    // Only a fresh build may be recompiled. A revision can contain intentional
    // hand trims or silent shots. If the accepted plan no longer compiles,
    // keep the accepted clips and move them by word ID as for a revision.
    let recut = plan
        .and_then(|plan| map.replan(plan))
        .and_then(|plan| super::plan::compile(&script, &plan, peaks, false).ok());
    let mut clips = tidy::clips_of(store::clips(&script));
    let mut drop = Vec::new();
    if let Some(done) = recut {
        clips = tidy::clips_of(&done.clips);
        drop.extend(clips.iter().map(|clip| silent(clip, peaks)));
    } else {
        for clip in &mut clips {
            if !touches(clip, spans) {
                drop.push(false);
                continue;
            }
            let original = clip.clone();
            let first = old.partition_point(|w| w.start < clip.start);
            let last = old.partition_point(|w| w.start <= clip.end);
            let Some((a, b)) = old
                .get(first..last)
                .and_then(|range| range.iter().rposition(|w| w.end <= clip.end))
                .and_then(|i| map.grown(first, first + i))
            else {
                drop.push(silent(clip, peaks));
                continue;
            };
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
            drop.push(silent(clip, peaks));
        }
    }
    // A broken, all-zero waveform must never erase the whole cut.
    if clips
        .iter()
        .zip(&drop)
        .any(|(clip, dropped)| !clip.cut_in && !dropped)
    {
        clips = clips
            .into_iter()
            .zip(drop)
            .filter_map(|(clip, dropped)| (!dropped).then_some(clip))
            .collect();
    }
    store::object(&mut script).insert("clips".into(), json!(tidy::values_of(&clips)));
    Ok(script)
}

fn credit_key(id: &str) -> String {
    crate::jobs::key_of(super::imports::KIND, id, "exact")
}

pub(crate) fn waits(app: &App, id: &str) -> bool {
    app.jobs
        .get(&credit_key(id))
        .is_some_and(|job| job.state == crate::jobs::State::Waiting)
}

pub(crate) async fn refine(app: &App, dir: &Path) -> Result<(), String> {
    refine_with(app, dir, None).await
}

pub(super) struct Build {
    pub plan: Value,
    pub revision: Value,
    pub peaks: Vec<f32>,
}

pub(super) async fn refine_with(app: &App, dir: &Path, build: Option<Build>) -> Result<(), String> {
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
    let script = store::read(dir).map_err(|e| e.message)?;
    if build
        .as_ref()
        .is_some_and(|b| script.get("revision") != Some(&b.revision))
    {
        return Err(CHANGED.into());
    }
    let spans = stretches(&script);
    if spans.is_empty() {
        if waits(app, id) {
            app.jobs.end(&credit_key(id));
        }
        return Ok(());
    }
    // Like a credit wait, a pass interrupted by an update must resume.
    let mut args = serde_json::Map::new();
    args.insert("waiting_on".into(), json!("exact"));
    let key = app
        .jobs
        .begin(super::imports::KIND, id, args, "exact", Some("hearing"));
    let result = run(app, dir, script, spans, build)
        .await
        .map_err(|error| unsigned(&error));
    if let Err(error) = &result {
        if crate::failure::kind_of(&crate::failure::Failure::new(error.as_str()))
            == crate::failure::Kind::Quota
        {
            app.jobs.settle_with(
                &key,
                crate::jobs::State::Waiting,
                crate::jobs::Settled {
                    step: Some("waiting for transcription credit".to_owned()),
                    retry_at: Some(
                        crate::files::now_ms()
                            + crate::failure::scaled(crate::failure::QUOTA_EVERY_MS),
                    ),
                    ..Default::default()
                },
            );
            return result;
        }
    }
    app.jobs.end(&key);
    result
}

pub(super) fn after_revision(app: &std::sync::Arc<App>, id: &str, dir: &Path) {
    let (app, id, dir) = (std::sync::Arc::clone(app), id.to_owned(), dir.to_owned());
    tokio::spawn(async move {
        let until = tokio::time::Instant::now() + std::time::Duration::from_secs(7200);
        loop {
            if tokio::time::timeout_at(until, app.script.jobs.finished(&id))
                .await
                .is_err()
            {
                return;
            }
            if app.script.importing(&id) {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                if tokio::time::Instant::now() >= until {
                    return;
                }
                continue;
            }
            match refine(&app, &dir).await {
                Err(error) if error == CHANGED && tokio::time::Instant::now() < until => continue,
                Err(error) => {
                    crate::diag::warn("script", &format!("{id}: hearing revised footage: {error}"))
                }
                Ok(()) => {}
            }
            return;
        }
    });
}

const CHANGED: &str = "The script changed while the selected lines were being heard.";
fn unsigned(error: &str) -> String {
    static URL: std::sync::OnceLock<Option<regex::Regex>> = std::sync::OnceLock::new();
    match URL.get_or_init(|| regex::Regex::new(r"(?i)https?://\S+").ok()) {
        Some(url) => url.replace_all(error, "the cloud preview").into_owned(),
        None => "The cloud preview could not be heard.".into(),
    }
}
// A cloud pull can replace words or clips without moving the local
// revision number. Never apply a cached alignment to a different input.
fn stamp(script: &Value) -> [u8; 32] {
    let mut hash = Sha256::new();
    for key in [
        "words",
        "clips",
        "corrections",
        "parts",
        "sourceUrl",
        "durationMs",
        "exact",
    ] {
        if let Some(v) = script.get(key) {
            hash.update(key);
            hash.update(v.to_string());
        }
    }
    hash.finalize().into()
}

async fn run(
    app: &App,
    dir: &Path,
    script: Value,
    spans: Vec<[f64; 2]>,
    build: Option<Build>,
) -> Result<(), String> {
    let source = scripting::footage_path(dir, &script);
    let source = if source.is_file() {
        source.to_string_lossy().into_owned()
    } else {
        super::cloud::preview_url(app, &super::data_of(app), store::text(&script, "id"))
            .await
            .ok_or("The preview is missing here and in the cloud.")?
    };
    let revision = script.get("revision").cloned();
    let signature = stamp(&script);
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
    let is_build = build.is_some();
    let folder = dir.to_owned();
    let (mut changed, voices) = tokio::task::spawn_blocking(move || {
        let (plan, peaks) = match build {
            Some(b) => (Some(b.plan), b.peaks),
            None => (None, tidy::read_peaks(&folder).unwrap_or_default()),
        };
        let mut voices = turns::Voices::new();
        apply(script, &ranges, &lengths, heard, plan, &peaks, &mut voices)
            .map(|changed| (changed, voices))
    })
    .await
    .map_err(|e| e.to_string())??;
    if let Err(error) = turns::exact_cast(app, dir, &mut changed, &spans, &voices, &terms).await {
        crate::diag::warn(
            "script",
            &format!(
                "Keeping the existing speakers for unread lines: {}",
                unsigned(&error)
            ),
        );
    }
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
    if fresh.get("revision") != revision.as_ref() || stamp(&fresh) != signature {
        return Err(CHANGED.into());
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
                if let Some(labels) = changed.get("speakers").and_then(Value::as_object) {
                    let saved = fields.entry("speakers").or_insert_with(|| json!({}));
                    for (id, label) in labels {
                        store::object(saved)
                            .entry(id.clone())
                            .or_insert_with(|| label.clone());
                    }
                }
                if is_build {
                    super::audit::with_mute_notes(kept);
                }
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
    let fixed = retime(&rough, &heard, 0., 1000., &mut Default::default()).unwrap();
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
    let refined = apply(
        script,
        &[[0., 1000.]],
        &[1.],
        heard,
        None,
        &[],
        &mut Default::default(),
    )
    .unwrap();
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

#[test]
fn plan_positions_follow_ids_and_grow_only_over_the_new_line() {
    let old = tidy::words_of(&json!({"words":[
        {"id":"w-31","text":"Okay.","startMs":100,"endMs":150},
        {"id":"caption-b","text":"were","startMs":500,"endMs":620},
        {"id":"caption-c","text":"out.","startMs":700,"endMs":750}
    ]}));
    let after = tidy::words_of(&json!({"words":[
        {"id":"w-31","text":"Okay.","startMs":100,"endMs":150},
        {"id":"new-a","text":"um","startMs":200,"endMs":250},
        {"id":"new-b","text":"We","startMs":300,"endMs":430},
        {"id":"caption-b","text":"were","startMs":500,"endMs":620},
        {"id":"caption-c","text":"out.","startMs":700,"endMs":750},
        {"id":"new-c","text":"Next","startMs":800,"endMs":960}
    ]}));
    let map = Mapping::new(&old, &after, &[]);
    let plan = json!({"items":[
        {"kind":"clip","firstWordId":"w1","lastWordId":"w2"},
        {"kind":"cut-in","narration":"The end.","notes":[{"text":"credit"}]}
    ]});
    let moved = map.replan(plan.clone()).unwrap();
    assert_eq!(moved.pointer("/items/0/firstWordId"), Some(&json!("w2")));
    assert_eq!(moved.pointer("/items/0/lastWordId"), Some(&json!("w4")));
    assert_eq!(moved.pointer("/items/1"), plan.pointer("/items/1"));
}

#[test]
fn silent_pieces_are_checked_only_on_the_new_footage() {
    let peaks = (0..500)
        .map(|i| {
            if (100..150).contains(&i) || (300..350).contains(&i) {
                0.01
            } else {
                0.5
            }
        })
        .collect::<Vec<_>>();
    let script = json!({"words":[],"clips":[
        {"id":"silent","startMs":2100,"endMs":2900},
        {"id":"loud","startMs":3000,"endMs":4000},
        {"id":"card","kind":"cut-in","startMs":2100,"endMs":2900,"narration":"Hello."},
        {"id":"untouched","startMs":6100,"endMs":6900}
    ]});
    let changed = apply(
        script,
        &[[0., 5000.]],
        &[5.],
        Default::default(),
        None,
        &peaks,
        &mut Default::default(),
    )
    .unwrap();
    assert_eq!(
        store::clips(&changed)
            .iter()
            .map(|clip| store::text(clip, "id"))
            .collect::<Vec<_>>(),
        ["loud", "card", "untouched"]
    );
    assert!(!silent(&tidy::Clip::footage(6100., 12000.), &peaks));
}

#[test]
fn hearing_errors_hide_signed_urls() {
    assert_eq!(
        unsigned("ffmpeg: https://example.invalid/a?key=secret timed out\nHTTP://host/other"),
        "ffmpeg: the cloud preview timed out\nthe cloud preview"
    );
}

#[test]
fn joined_stretches_use_their_measured_lengths_and_discard_separator_words() {
    let script = json!({"durationMs":44000,"words":[
        {"id":"a","text":"first","startMs":10100,"endMs":11000},
        {"id":"b","text":"edge","startMs":11400,"endMs":11700},
        {"id":"c","text":"second","startMs":40200,"endMs":40600},
        {"id":"d","text":"last","startMs":42000,"endMs":42400}
    ]});
    let heard = transcribe::Transcript {
        words: vec![
            transcribe::Word::new("first", 0.2, 0.6),
            transcribe::Word::new("edge", 2.3, 2.7),
            transcribe::Word::new("skip", 2.7, 3.2),
            transcribe::Word::new("second", 3.6, 4.),
            transcribe::Word::new("last", 7.2, 7.6),
        ],
        ..Default::default()
    };
    let changed = apply(
        script,
        &[[10000., 12500.], [40000., 44000.]],
        &[2.5, 4.],
        heard,
        None,
        &[],
        &mut Default::default(),
    )
    .unwrap();
    assert_eq!(
        store::words(&changed)
            .iter()
            .map(|w| [num(w, "startMs"), num(w, "endMs")])
            .collect::<Vec<_>>(),
        [
            [10200., 10600.],
            [12300., 12500.],
            [40100., 40500.],
            [43700., 44000.]
        ]
    );
}
