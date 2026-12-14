//! Reading the timings trace.rs writes (`<home>/logs/timings.jsonl` and its set-aside copies), as
//! apps/server/src/trace_read.ts does: one job as a waterfall (`edit timeline`, GET /api/trace/timeline), each kind
//! of stage's count, median, p90, worst, total and how much of it was waiting (`edit timings`, GET
//! /api/trace/timings), and the text both print. Callers run it off the async workers (`routes::blocking`): up to
//! 96 MB of timings is read and walked in one go there.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use regex::RegexBuilder;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::trace::{self, SpanRecord};

/// The timings files in `dir` (a home's logs folder), oldest first.
pub fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = (1..=trace::ROTATE_KEPT)
        .rev()
        .map(|n| dir.join(format!("{}.{n}", trace::FILE)))
        .collect();
    out.push(dir.join(trace::FILE));
    out.retain(|path| path.is_file());
    out
}

/// The spans in a timings file's text: one JSON line each; `#` notes and torn lines skipped.
pub fn parse(text: &str) -> Vec<SpanRecord> {
    text.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| {
            let value: Value = serde_json::from_str(line).ok()?;
            let good = value.get("id").is_some_and(Value::is_string)
                && value.get("job").is_some_and(Value::is_string)
                && value.get("start").is_some_and(Value::is_number)
                && value.get("ms").is_some_and(Value::is_number);
            good.then(|| serde_json::from_value(value).ok()).flatten()
        })
        .collect()
}

/// The spans of `dir`'s timings files that ended at or after `since` (ms; files last written before it aren't read).
pub fn read(dir: &Path, since: u64) -> Vec<SpanRecord> {
    let mut out = Vec::new();
    for path in files(dir) {
        let written = std::fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |at| at.as_millis() as u64);
        if written < since {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        out.extend(
            parse(&text)
                .into_iter()
                .filter(|span| span.start + span.ms >= since as f64),
        );
    }
    out
}

/// `spans` with the open ones added (running), the finished record of one kept over its open one.
pub fn with_open(mut spans: Vec<SpanRecord>, open: Vec<SpanRecord>) -> Vec<SpanRecord> {
    let ended: HashSet<String> = spans.iter().map(|span| span.id.clone()).collect();
    spans.extend(open.into_iter().filter(|span| !ended.contains(&span.id)));
    spans
}

// ---------------------------------------------------------------- one job

fn attr<'a>(span: &'a SpanRecord, name: &str) -> Option<&'a str> {
    span.attrs.as_ref()?.get(name)?.as_str()
}

/// The jobs `query` names, newest first: by its id (or the id's last part), its key, a task id in its attrs, or a
/// unique start of those (4+ letters); else the jobs on that project (its id, name or short id).
pub fn jobs_named<'a>(spans: &'a [SpanRecord], query: &str) -> Vec<&'a SpanRecord> {
    let q = query.trim();
    let mut jobs: Vec<&SpanRecord> = spans.iter().filter(|span| span.is_job()).collect();
    jobs.sort_by(|a, b| b.start.total_cmp(&a.start));
    let ids = |span: &'a SpanRecord| -> Vec<&'a str> {
        [
            Some(span.id.as_str()),
            span.key.as_deref(),
            attr(span, "task"),
            attr(span, "short"),
        ]
        .into_iter()
        .flatten()
        .collect()
    };
    let tail = format!("-{q}");
    let exact: Vec<&SpanRecord> = jobs
        .iter()
        .copied()
        .filter(|span| ids(span).iter().any(|id| *id == q || id.ends_with(&tail)))
        .collect();
    if !exact.is_empty() {
        return exact;
    }
    if q.chars().count() >= 4 {
        let started: Vec<&SpanRecord> = jobs
            .iter()
            .copied()
            .filter(|span| ids(span).iter().any(|id| id.starts_with(q)))
            .collect();
        if !started.is_empty() {
            return started;
        }
    }
    let lower = q.to_lowercase();
    let short = lower.len() == 5 && lower.chars().all(|c| matches!(c, 'a'..='z' | '2'..='7'));
    let on_it: Vec<&SpanRecord> = jobs
        .iter()
        .copied()
        .filter(|span| {
            span.subject.as_deref().is_some_and(|subject| {
                subject == q
                    || span
                        .title
                        .as_ref()
                        .is_some_and(|title| title.to_lowercase() == lower)
                    || (short && crate::routes::short_id(subject) == lower)
            })
        })
        .collect();
    // A project's jobs, the outermost: one another of them started is in that one's timeline.
    let job_of: HashMap<&str, &str> = spans
        .iter()
        .map(|span| (span.id.as_str(), span.job.as_str()))
        .collect();
    let named: HashSet<&str> = on_it.iter().map(|span| span.id.as_str()).collect();
    on_it
        .into_iter()
        .filter(|span| match &span.parent {
            None => true,
            Some(parent) => !named.contains(job_of.get(parent.as_str()).copied().unwrap_or("")),
        })
        .collect()
}

#[derive(Clone, Debug, Serialize)]
pub struct Timeline {
    /// The job's own span.
    pub job: SpanRecord,
    /// Its spans and those of the jobs it started, any depth (the job's own first).
    pub spans: Vec<SpanRecord>,
    /// Other jobs the query named, newest first.
    pub others: Vec<SpanRecord>,
}

/// The job `query` names (the newest of several), with every span under it, or `None`.
pub fn timeline(spans: &[SpanRecord], query: &str) -> Option<Timeline> {
    let named = jobs_named(spans, query);
    let job = (*named.first()?).clone();
    let mut by_job: HashMap<&str, Vec<&SpanRecord>> = HashMap::new();
    let mut started: Vec<&SpanRecord> = Vec::new();
    for span in spans {
        by_job.entry(span.job.as_str()).or_default().push(span);
        if span.is_job() && span.parent.is_some() {
            started.push(span);
        }
    }
    let mut taken: HashSet<&str> = HashSet::from([job.job.as_str()]);
    let mut out: Vec<&SpanRecord> = by_job.get(job.job.as_str()).cloned().unwrap_or_default();
    let mut ids: HashSet<&str> = out.iter().map(|span| span.id.as_str()).collect();
    // Jobs it started: their own span's parent is one of its spans.
    let mut grew = true;
    while grew {
        grew = false;
        for other in &started {
            let Some(parent) = other.parent.as_deref() else {
                continue;
            };
            if taken.contains(other.job.as_str()) || !ids.contains(parent) {
                continue;
            }
            taken.insert(other.job.as_str());
            for span in by_job.get(other.job.as_str()).into_iter().flatten() {
                out.push(span);
                ids.insert(span.id.as_str());
            }
            grew = true;
        }
    }
    let mut rest: Vec<SpanRecord> = out
        .into_iter()
        .filter(|span| span.id != job.id)
        .cloned()
        .collect();
    rest.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut all = vec![job.clone()];
    all.extend(rest);
    Some(Timeline {
        spans: nest_told(all),
        others: named.iter().skip(1).map(|span| (*span).clone()).collect(),
        job,
    })
}

/// Stages told after they ended (the engine's, `after`) under the one of them that holds them: only units told
/// again and again (two or more of a name) move; within 50 ms, the smallest that holds it.
fn nest_told(mut spans: Vec<SpanRecord>) -> Vec<SpanRecord> {
    let told: Vec<&SpanRecord> = spans
        .iter()
        .filter(|span| span.after == Some(true))
        .collect();
    if told.len() < 2 {
        return spans;
    }
    let unit = |span: &SpanRecord| {
        format!(
            "{}\u{0}{}",
            span.parent.as_deref().unwrap_or("null"),
            span.name
        )
    };
    let mut units: HashMap<String, usize> = HashMap::new();
    for one in &told {
        *units.entry(unit(one)).or_default() += 1;
    }
    let mut moved: HashMap<String, String> = HashMap::new();
    for (at, one) in told.iter().enumerate() {
        if units.get(&unit(one)).copied().unwrap_or(0) < 2 {
            continue;
        }
        let mut best: Option<&SpanRecord> = None;
        for (other_at, other) in told.iter().enumerate() {
            if other_at == at
                || other.parent != one.parent
                || other.name == one.name
                || other.ms <= one.ms
            {
                continue;
            }
            if one.start < other.start - 50.0 || one.start + one.ms > other.start + other.ms + 50.0
            {
                continue;
            }
            if best.is_none_or(|best| other.ms < best.ms) {
                best = Some(other);
            }
        }
        if let Some(best) = best {
            moved.insert(one.id.clone(), best.id.clone());
        }
    }
    for span in &mut spans {
        if let Some(parent) = moved.get(&span.id) {
            span.parent = Some(parent.clone());
        }
    }
    spans
}

/// One row of a waterfall: a span or several of one name folded into one.
#[derive(Clone, Debug, Serialize)]
pub struct Row {
    pub depth: usize,
    /// ms after the job began.
    #[serde(serialize_with = "js")]
    pub offset: f64,
    #[serde(serialize_with = "js")]
    pub ms: f64,
    #[serde(serialize_with = "js")]
    pub wait_ms: f64,
    pub name: String,
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Spans this row stands for (folded ones, a tally's count).
    pub n: u64,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "js_opt")]
    pub max_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait: Option<bool>,
    /// Another job's own span (started by this one).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attrs: Option<Map<String, Value>>,
}

fn js<S: serde::Serializer>(value: &f64, to: S) -> Result<S::Ok, S::Error> {
    js_value(*value).serialize(to)
}

fn js_opt<S: serde::Serializer>(value: &Option<f64>, to: S) -> Result<S::Ok, S::Error> {
    value.map(js_value).serialize(to)
}

/// A number as JavaScript writes it: whole ones without a fraction.
pub fn js_value(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

/// Siblings of one name past this many are folded into one row (a 700-chunk export reads in a screen).
const FOLD_AFTER: usize = 3;

fn children_of(line: &Timeline) -> HashMap<&str, Vec<&SpanRecord>> {
    let mut children: HashMap<&str, Vec<&SpanRecord>> = HashMap::new();
    for span in line.spans.iter().skip(1) {
        if let Some(parent) = span.parent.as_deref() {
            children.entry(parent).or_default().push(span);
        }
    }
    children
}

/// The waterfall's rows: each span under its parent, in the order they began; many of one name folded.
pub fn rows(line: &Timeline) -> Vec<Row> {
    let mut children = children_of(line);
    for list in children.values_mut() {
        list.sort_by(|a, b| a.start.total_cmp(&b.start));
    }
    let origin = line.job.start;
    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();
    visit_row(
        line,
        &children,
        &line.job,
        0,
        origin,
        &mut out,
        &mut seen_ids,
    );
    out
}

fn row(line: &Timeline, span: &SpanRecord, depth: usize, origin: f64) -> Row {
    let other_job = span.is_job() && span.id != line.job.id;
    Row {
        depth,
        offset: span.start - origin,
        ms: span.ms,
        wait_ms: span.wait_ms,
        name: if span.wait == Some(true) {
            format!("waiting for {}", span.name)
        } else if other_job {
            format!("{} {}", span.name, span.id)
        } else {
            span.name.clone()
        },
        outcome: span.outcome.clone(),
        reason: span.reason.clone(),
        n: span.n.unwrap_or(1),
        max_ms: span.max_ms,
        wait: (span.wait == Some(true)).then_some(true),
        job: other_job.then(|| span.id.clone()),
        attrs: span.attrs.clone(),
    }
}

fn visit_row(
    line: &Timeline,
    children: &HashMap<&str, Vec<&SpanRecord>>,
    span: &SpanRecord,
    depth: usize,
    origin: f64,
    out: &mut Vec<Row>,
    seen_ids: &mut HashSet<String>,
) {
    // A span under itself (a torn file) is shown once.
    if !seen_ids.insert(span.id.clone()) {
        return;
    }
    out.push(row(line, span, depth, origin));
    let under: &[&SpanRecord] = children.get(span.id.as_str()).map_or(&[], Vec::as_slice);
    let name_of = |one: &SpanRecord| {
        if one.wait == Some(true) {
            format!("waiting for {}", one.name)
        } else {
            one.name.clone()
        }
    };
    let mut counts: HashMap<String, usize> = HashMap::new();
    for child in under {
        *counts.entry(name_of(child)).or_default() += 1;
    }
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut folded: HashMap<String, usize> = HashMap::new();
    for child in under {
        let name = name_of(child);
        let count = {
            let count = seen.entry(name.clone()).or_default();
            *count += 1;
            *count
        };
        let many = counts.get(&name).copied().unwrap_or(1);
        // The first few as they are, the rest (and what's under them) as one row.
        if many > FOLD_AFTER + 1 && count > FOLD_AFTER {
            let at = match folded.get(&name) {
                Some(at) => *at,
                None => {
                    let mut fold = row(line, child, depth + 1, origin);
                    fold.name = format!("{name} ({} more)", many - FOLD_AFTER);
                    fold.n = 0;
                    fold.ms = 0.0;
                    fold.wait_ms = 0.0;
                    fold.max_ms = Some(0.0);
                    fold.outcome = "ok".to_owned();
                    fold.reason = None;
                    fold.attrs = None;
                    out.push(fold);
                    folded.insert(name.clone(), out.len() - 1);
                    out.len() - 1
                }
            };
            if let Some(fold) = out.get_mut(at) {
                fold.n += child.n.unwrap_or(1);
                fold.ms += child.ms;
                fold.wait_ms += child.wait_ms;
                fold.max_ms = Some(
                    fold.max_ms
                        .unwrap_or(0.0)
                        .max(child.max_ms.unwrap_or(child.ms)),
                );
                if child.outcome != "ok" && fold.outcome == "ok" {
                    fold.outcome = child.outcome.clone();
                    if child.reason.is_some() {
                        fold.reason = child.reason.clone();
                    }
                }
            }
            continue;
        }
        visit_row(line, children, child, depth + 1, origin, out, seen_ids);
    }
}

/// Where the time went: one name's share of the job.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Went {
    pub name: String,
    #[serde(serialize_with = "js")]
    pub ms: f64,
    pub share: f64,
}

/// Where a job's time went, the shares adding up to its time: each moment of it counted once, for the deepest stage
/// running then (the latest begun of two as deep), a moment nothing under it ran being the job's own. A stage counts
/// only within the one it's under, so a stage is never more than its share of the job.
pub fn where_went(line: &Timeline) -> Vec<Went> {
    let root = &line.job;
    let children = children_of(line);
    struct Kept {
        name: String,
        from: f64,
        to: f64,
        depth: usize,
        start: f64,
    }
    let mut kept: Vec<Kept> = Vec::new();
    let name_of = |span: &SpanRecord| {
        if span.wait == Some(true) {
            format!("waiting for {}", span.name)
        } else {
            span.name.clone()
        }
    };
    let mut seen: HashSet<&str> = HashSet::new();
    // Each span as far as it lies within what it's under, and how deep (walked without recursion).
    let mut stack: Vec<(&SpanRecord, f64, f64, usize)> =
        vec![(root, root.start, root.start + root.ms, 0)];
    while let Some((span, from, to, depth)) = stack.pop() {
        if !seen.insert(span.id.as_str()) {
            continue;
        }
        kept.push(Kept {
            name: name_of(span),
            from,
            to,
            depth,
            start: span.start,
        });
        for child in children.get(span.id.as_str()).into_iter().flatten().rev() {
            let a = from.max(child.start);
            let b = to.min(child.start + child.ms);
            if b > a {
                stack.push((child, a, b, depth + 1));
            }
        }
    }
    let mut edges: Vec<f64> = kept.iter().flat_map(|one| [one.from, one.to]).collect();
    edges.sort_by(f64::total_cmp);
    edges.dedup();
    let pieces = edges.len().saturating_sub(1);
    let mut owner: Vec<Option<usize>> = vec![None; pieces];
    // A moment taken is skipped over after (`next`), so each is looked at about once.
    let mut next: Vec<usize> = (0..=pieces).collect();
    fn free(next: &mut [usize], at: usize) -> usize {
        let mut found = at;
        while let Some(&step) = next.get(found) {
            if step == found {
                break;
            }
            found = step;
        }
        let mut step = at;
        while let Some(&after) = next.get(step) {
            if after == found {
                break;
            }
            if let Some(slot) = next.get_mut(step) {
                *slot = found;
            }
            step = after;
        }
        found
    }
    let index = |time: f64| edges.partition_point(|edge| *edge < time);
    let mut order: Vec<usize> = (0..kept.len()).collect();
    order.sort_by(|a, b| {
        let (a, b) = (kept.get(*a), kept.get(*b));
        match (a, b) {
            (Some(a), Some(b)) => b.depth.cmp(&a.depth).then(b.start.total_cmp(&a.start)),
            _ => std::cmp::Ordering::Equal,
        }
    });
    for at in order {
        let Some(one) = kept.get(at) else {
            continue;
        };
        let last = index(one.to);
        let mut piece = free(&mut next, index(one.from));
        while piece < last {
            if let Some(slot) = owner.get_mut(piece) {
                *slot = Some(at);
            }
            if let Some(slot) = next.get_mut(piece) {
                *slot = piece + 1;
            }
            piece = free(&mut next, piece + 1);
        }
    }
    let mut by: Vec<(String, f64)> = Vec::new();
    for (piece, at) in owner.iter().enumerate() {
        let Some(one) = at.and_then(|at| kept.get(at)) else {
            continue;
        };
        let span =
            edges.get(piece + 1).copied().unwrap_or(0.0) - edges.get(piece).copied().unwrap_or(0.0);
        match by.iter_mut().find(|(name, _)| *name == one.name) {
            Some((_, total)) => *total += span,
            None => by.push((one.name.clone(), span)),
        }
    }
    let total = root.ms.max(1.0);
    by.retain(|(_, ms)| *ms >= 1.0);
    by.sort_by(|a, b| b.1.total_cmp(&a.1));
    by.into_iter()
        .map(|(name, ms)| Went {
            name,
            ms,
            share: ms / total,
        })
        .collect()
}

// ---------------------------------------------------------------- per stage

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Stat {
    pub kind: String,
    pub name: String,
    pub count: u64,
    pub failed: u64,
    pub cancelled: u64,
    #[serde(serialize_with = "js")]
    pub median_ms: f64,
    #[serde(serialize_with = "js")]
    pub p90_ms: f64,
    #[serde(serialize_with = "js")]
    pub max_ms: f64,
    #[serde(serialize_with = "js")]
    pub total_ms: f64,
    #[serde(serialize_with = "js")]
    pub wait_ms: f64,
    /// Of its time, the share spent waiting (0–1).
    pub wait_share: f64,
    /// Its waits' main cause, when it waited.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waits_on: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Stats {
    pub jobs: Vec<Stat>,
    pub stages: Vec<Stat>,
}

#[derive(Clone, Debug, Default)]
pub struct Filter {
    /// Only spans of these kinds (comma-separated).
    pub category: Option<String>,
    /// Spans that ended at or after this (ms).
    pub since: Option<u64>,
    /// A stage name pattern (a regular expression, case-blind; plain words as words).
    pub name: Option<String>,
}

fn matcher(pattern: Option<&str>) -> Box<dyn Fn(&str) -> bool> {
    match pattern {
        None | Some("") => Box::new(|_| true),
        Some(pattern) => match RegexBuilder::new(pattern).case_insensitive(true).build() {
            Ok(re) => Box::new(move |text| re.is_match(text)),
            Err(_) => {
                let lower = pattern.to_lowercase();
                Box::new(move |text| text.to_lowercase().contains(&lower))
            }
        },
    }
}

/// Spans by kind and name, in the order first seen.
type Group<'a> = (
    Vec<(String, String)>,
    HashMap<(String, String), Vec<&'a SpanRecord>>,
);

/// Jobs by kind and name, and stages by kind and name: count, failed, median, p90, worst, total, waiting's share.
pub fn stats(spans: &[SpanRecord], filter: &Filter) -> Stats {
    let named = matcher(filter.name.as_deref());
    let kinds: Vec<String> = filter
        .category
        .as_deref()
        .unwrap_or("")
        .split(',')
        .map(|one| one.trim().to_lowercase())
        .filter(|one| !one.is_empty())
        .collect();
    let mut groups: [Group; 2] = [Group::default(), Group::default()];
    for span in spans {
        if span.outcome == "running" {
            continue;
        }
        if filter
            .since
            .is_some_and(|since| span.start + span.ms < since as f64)
        {
            continue;
        }
        if !kinds.is_empty() && !kinds.contains(&span.kind.to_lowercase()) {
            continue;
        }
        let name = span.shown_name();
        if !named(&name) {
            continue;
        }
        let Some((order, into)) = groups.get_mut(usize::from(!span.is_job())) else {
            continue;
        };
        let key = (span.kind.clone(), name);
        match into.get_mut(&key) {
            Some(list) => list.push(span),
            None => {
                order.push(key.clone());
                into.insert(key, vec![span]);
            }
        }
    }
    let stat = |(kind, name): &(String, String), list: &[&SpanRecord]| -> Stat {
        // A tally stands for its n steps, each its average: one value weighed n times.
        let mut each: Vec<(f64, u64)> = Vec::new();
        let mut count = 0;
        let mut max: f64 = 0.0;
        for span in list {
            let n = span.n.unwrap_or(1).max(1);
            count += n;
            max = max.max(span.max_ms.unwrap_or(span.ms));
            each.push((span.ms / n as f64, n));
        }
        each.sort_by(|a, b| a.0.total_cmp(&b.0));
        let total: f64 = list.iter().map(|span| span.ms).sum();
        let wait: f64 = list.iter().map(|span| span.wait_ms).sum();
        let mut on: Vec<(String, f64)> = Vec::new();
        for span in list {
            for (what, ms) in span.waits.iter().flatten() {
                let ms = ms.as_f64().unwrap_or(0.0);
                match on.iter_mut().find(|(one, _)| one == what) {
                    Some((_, total)) => *total += ms,
                    None => on.push((what.clone(), ms)),
                }
            }
        }
        on.sort_by(|a, b| b.1.total_cmp(&a.1));
        let main = on.into_iter().next().map(|(what, _)| what);
        Stat {
            kind: kind.clone(),
            name: name.clone(),
            count,
            failed: list.iter().filter(|span| span.outcome == "failed").count() as u64,
            cancelled: list
                .iter()
                .filter(|span| span.outcome == "cancelled")
                .count() as u64,
            median_ms: quantile(&each, count, 0.5),
            p90_ms: quantile(&each, count, 0.9),
            max_ms: max,
            total_ms: total,
            wait_ms: wait,
            wait_share: if total > 0.0 {
                (wait / total).min(1.0)
            } else {
                0.0
            },
            waits_on: main.filter(|_| wait >= 1.0),
        }
    };
    let [jobs, stages] = groups.map(|(order, into)| {
        let mut out: Vec<Stat> = order
            .iter()
            .filter_map(|key| into.get(key).map(|list| stat(key, list)))
            .collect();
        out.sort_by(|a, b| b.total_ms.total_cmp(&a.total_ms));
        out
    });
    Stats { jobs, stages }
}

/// The `q` quantile of `sorted` values each weighed (their count): the value at the `floor(q × count)`th of them.
pub fn quantile(sorted: &[(f64, u64)], count: u64, q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let wanted = (count.saturating_sub(1)).min((q * count as f64).floor() as u64);
    let mut seen = 0;
    for (value, weight) in sorted {
        seen += weight;
        if seen > wanted {
            return *value;
        }
    }
    sorted.last().map_or(0.0, |last| last.0)
}

// ---------------------------------------------------------------- as text

/// A time short enough for a column: 850ms, 12.4s, 3m05s, 2h04m.
pub fn short(ms: f64) -> String {
    if ms < 1000.0 {
        return format!("{}ms", ms.round());
    }
    let seconds = ms / 1000.0;
    if seconds < 60.0 {
        return format!("{seconds:.1}s");
    }
    let whole = seconds.round() as u64;
    if whole < 3600 {
        return format!("{}m{:02}s", whole / 60, whole % 60);
    }
    format!("{}h{:02}m", whole / 3600, (whole % 3600) / 60)
}

/// As people say it: 850 ms, 12.4 s, 3 min 05 s, 2 h 04 min.
pub fn said(ms: f64) -> String {
    if ms < 1000.0 {
        return format!("{} ms", ms.round());
    }
    let seconds = ms / 1000.0;
    if seconds < 60.0 {
        return format!("{seconds:.1} s");
    }
    let whole = seconds.round() as u64;
    if whole < 3600 {
        return format!("{} min {:02} s", whole / 60, whole % 60);
    }
    format!("{} h {:02} min", whole / 3600, (whole % 3600) / 60)
}

fn offset(ms: f64) -> String {
    let whole = ms.max(0.0) / 1000.0;
    if whole < 60.0 {
        return format!("+{whole:.1}s");
    }
    let seconds = whole.floor() as u64;
    if seconds < 3600 {
        return format!("+{}:{:02}", seconds / 60, seconds % 60);
    }
    format!(
        "+{}:{:02}:{:02}",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}

fn clip(text: &str, most: usize) -> String {
    let count = text.chars().count();
    if count <= most {
        text.to_owned()
    } else if most <= 1 {
        text.chars().take(most).collect()
    } else {
        format!("{}…", text.chars().take(most - 1).collect::<String>())
    }
}

/// `head` then `items`, comma-separated, over as many lines as `width` needs (later lines indented).
fn wrap(head: &str, items: &[String], width: usize) -> Vec<String> {
    let room = width.max(40);
    let mut out = Vec::new();
    let mut line = head.to_owned();
    for (at, item) in items.iter().enumerate() {
        let piece = format!("{item}{}", if at + 1 < items.len() { "," } else { "" });
        if !line.trim().is_empty()
            && line != head
            && line.chars().count() + 1 + piece.chars().count() > room
        {
            out.push(std::mem::replace(&mut line, format!("  {piece}")));
        } else if line == head {
            line = format!("{head}{piece}");
        } else {
            line = format!("{line} {piece}");
        }
    }
    out.push(line);
    out.iter().map(|one| clip(one, room)).collect()
}

/// A moment as local time to the second.
fn stamp(at: f64) -> String {
    let full = crate::diag::stamp(at.max(0.0) as u64);
    full.rsplit_once('.')
        .map_or(full.clone(), |(head, _)| head.to_owned())
}

fn outcome_word(outcome: &str) -> &str {
    match outcome {
        "ok" => "done",
        other => other,
    }
}

/// A number as JavaScript says it.
fn number_text(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e21 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

/// Small facts worth a glance in a row: frames first, sizes in MB, times as times, dollars as dollars.
fn facts(attrs: Option<&Map<String, Value>>) -> String {
    let Some(attrs) = attrs else {
        return String::new();
    };
    let mut entries: Vec<(&String, &Value)> = attrs.iter().collect();
    entries.sort_by_key(|(name, _)| *name != "frames");
    let mut out = Vec::new();
    for (name, value) in entries {
        if ["task", "short", "project"].contains(&name.as_str()) {
            continue;
        }
        let base = name
            .strip_suffix("_ms")
            .or_else(|| name.strip_suffix("_usd"))
            .unwrap_or(name);
        let words = base.split('_').collect::<Vec<_>>().join(" ");
        let Some(value) = value.as_f64() else {
            let text = match value {
                Value::String(text) => text.clone(),
                Value::Object(_) => "[object Object]".to_owned(),
                other => other.to_string(),
            };
            out.push(format!("{words} {text}"));
            continue;
        };
        if name == "frames" {
            out.push(format!("{} frames", number_text(value)));
        } else if name.contains("bytes") {
            let lead = if words == "bytes" {
                String::new()
            } else {
                format!("{words} ")
            };
            let mb = value / 1e6;
            out.push(if value >= 1e8 {
                format!("{lead}{mb:.0} MB")
            } else {
                format!("{lead}{mb:.1} MB")
            });
        } else if name.ends_with("_ms") {
            out.push(format!("{words} {}", short(value)));
        } else if name == "usd" || name.ends_with("_usd") {
            let lead = if words == "usd" {
                String::new()
            } else {
                format!("{words} ")
            };
            out.push(format!("{lead}${value:.2}"));
        } else if value.fract() == 0.0 {
            out.push(format!("{words} {}", number_text(value)));
        } else {
            out.push(format!("{words} {value:.1}"));
        }
    }
    out.join(", ")
}

fn pad(text: &str, width: usize) -> String {
    format!("{text:>width$}")
}

/// A job as a waterfall in `width` columns: each stage under its parent with its start, time, wait and work.
pub fn timeline_text(line: &Timeline, width: usize) -> String {
    let job = &line.job;
    let total = job.ms.max(1.0);
    let waited = if job.wait_ms >= 1.0 {
        format!(
            " · waited {} ({}%)",
            said(job.wait_ms),
            (job.wait_ms / total * 100.0).round()
        )
    } else {
        String::new()
    };
    let room = width.max(40);
    let mut head = vec![
        format!(
            "{} {}{}{}",
            job.name,
            job.id,
            job.title
                .as_ref()
                .map_or(String::new(), |title| format!(" · {title}")),
            job.subject
                .as_ref()
                .map_or(String::new(), |subject| format!(" ({subject})"))
        ),
        format!(
            "{}{} {}{waited} · began {}{}",
            outcome_word(&job.outcome),
            match job.outcome.as_str() {
                "running" => " for",
                "ok" => " in",
                _ => " after",
            },
            said(job.ms),
            stamp(job.start),
            job.key
                .as_ref()
                .map_or(String::new(), |key| format!(" · {key}"))
        ),
    ];
    if let Some(reason) = &job.reason {
        head.push(format!("why: {reason}"));
    }
    let mut head: Vec<String> = head.iter().map(|one| clip(one, room)).collect();
    head.push(String::new());
    // A wait that took no time is kept (--json has it) but not shown.
    let cells: Vec<[String; 5]> = rows(line)
        .into_iter()
        .filter(|row| !(row.wait == Some(true) && row.ms < 1.0 && row.outcome == "ok"))
        .map(|row| {
            let times = if row.n > 1 {
                format!(
                    " ×{}{}",
                    row.n,
                    row.max_ms
                        .map_or(String::new(), |max| format!(", worst {}", short(max)))
                )
            } else {
                String::new()
            };
            let label = format!("{}{}{times}", "  ".repeat(row.depth), row.name);
            let state = match row.outcome.as_str() {
                "ok" => String::new(),
                "running" => "running".to_owned(),
                other => format!(
                    "{}{}",
                    other.to_uppercase(),
                    row.reason
                        .as_ref()
                        .map_or(String::new(), |why| format!(": {why}"))
                ),
            };
            let note: Vec<String> = [state, facts(row.attrs.as_ref())]
                .into_iter()
                .filter(|one| !one.is_empty())
                .collect();
            [
                offset(row.offset),
                short(row.ms),
                if row.wait_ms >= 1.0 {
                    short(row.wait_ms)
                } else {
                    String::new()
                },
                if row.wait == Some(true) {
                    String::new()
                } else {
                    short((row.ms - row.wait_ms).max(0.0))
                },
                if note.is_empty() {
                    label
                } else {
                    format!("{label}  {}", note.join(" · "))
                },
            ]
        })
        .collect();
    let columns = ["start", "took", "wait", "work"];
    let widths: Vec<usize> = columns
        .iter()
        .enumerate()
        .map(|(at, column)| {
            cells
                .iter()
                .filter_map(|cell| cell.get(at).map(|text| text.chars().count()))
                .chain([column.len()])
                .max()
                .unwrap_or(0)
        })
        .collect();
    let left: usize = widths.iter().map(|one| one + 2).sum();
    let label_room = width.saturating_sub(left).max(20);
    let join = |values: [&str; 4]| -> String {
        values
            .iter()
            .zip(&widths)
            .map(|(value, width)| pad(value, *width))
            .collect::<Vec<_>>()
            .join("  ")
    };
    let mut lines = vec![format!("{}  stage", join(columns))];
    for [start, took, wait, work, label] in &cells {
        lines.push(format!(
            "{}  {}",
            join([start, took, wait, work]),
            clip(label, label_room)
        ));
    }
    let went: Vec<String> = where_went(line)
        .iter()
        .take(5)
        .map(|one| {
            format!(
                "{} {} ({}%)",
                one.name,
                said(one.ms),
                (one.share * 100.0).round()
            )
        })
        .collect();
    let mut tail = vec![String::new()];
    if !went.is_empty() {
        tail.extend(wrap("Where the time went: ", &went, width));
    }
    if !line.others.is_empty() {
        let earlier: Vec<String> = line
            .others
            .iter()
            .take(5)
            .map(|one| {
                format!(
                    "{} ({}, {})",
                    one.id,
                    stamp(one.start),
                    outcome_word(&one.outcome)
                )
            })
            .collect();
        tail.extend(wrap("Earlier: ", &earlier, width));
    }
    head.into_iter()
        .chain(lines)
        .chain(tail)
        .collect::<Vec<_>>()
        .join("\n")
        .trim_end()
        .to_owned()
}

/// `edit timings`: each kind of job in a line, then the stages as a table, in `width` columns.
pub fn stats_text(found: &Stats, width: usize, limit: usize) -> String {
    if found.jobs.is_empty() && found.stages.is_empty() {
        return "No timings in that range".to_owned();
    }
    let job_lines: Vec<String> = found
        .jobs
        .iter()
        .map(|one| {
            let on = |lead: &str| {
                one.waits_on
                    .as_ref()
                    .map_or(String::new(), |what| format!(" ({lead}{what})"))
            };
            let mostly = if one.wait_share >= 0.5 {
                format!("mostly waiting{}", on("on "))
            } else if one.wait_share >= 0.05 {
                format!(
                    "{}% waiting{}",
                    (one.wait_share * 100.0).round(),
                    on("mostly on ")
                )
            } else {
                "working, hardly waiting".to_owned()
            };
            let bad: Vec<String> = [
                (one.failed > 0).then(|| format!("{} failed", one.failed)),
                (one.cancelled > 0).then(|| format!("{} cancelled", one.cancelled)),
            ]
            .into_iter()
            .flatten()
            .collect();
            let what = if one.kind == one.name {
                one.kind.clone()
            } else {
                format!("{} · {}", one.kind, one.name)
            };
            clip(
                &format!(
                    "{what}: {} · typical {} · worst {} · {mostly}{}",
                    one.count,
                    said(one.median_ms),
                    said(one.max_ms),
                    if bad.is_empty() {
                        String::new()
                    } else {
                        format!(" · {}", bad.join(", "))
                    }
                ),
                width.saturating_sub(2),
            )
        })
        .collect();
    let columns = ["count", "failed", "median", "p90", "worst", "total", "wait"];
    let cells: Vec<([String; 7], String)> = found
        .stages
        .iter()
        .take(limit)
        .map(|one| {
            (
                [
                    one.count.to_string(),
                    if one.failed > 0 {
                        one.failed.to_string()
                    } else {
                        String::new()
                    },
                    short(one.median_ms),
                    short(one.p90_ms),
                    short(one.max_ms),
                    short(one.total_ms),
                    if one.wait_ms >= 1.0 {
                        format!("{}%", (one.wait_share * 100.0).round())
                    } else {
                        String::new()
                    },
                ],
                format!("{}: {}", one.kind, one.name),
            )
        })
        .collect();
    let widths: Vec<usize> = columns
        .iter()
        .enumerate()
        .map(|(at, column)| {
            cells
                .iter()
                .filter_map(|(cell, _)| cell.get(at).map(|text| text.chars().count()))
                .chain([column.len()])
                .max()
                .unwrap_or(0)
        })
        .collect();
    let room = width
        .saturating_sub(widths.iter().map(|one| one + 2).sum())
        .max(20);
    let join = |values: Vec<&str>| -> String {
        values
            .iter()
            .zip(&widths)
            .map(|(value, width)| pad(value, *width))
            .collect::<Vec<_>>()
            .join("  ")
    };
    let mut out: Vec<String> = Vec::new();
    if !job_lines.is_empty() {
        out.push("Jobs:".to_owned());
        out.extend(job_lines.iter().map(|line| format!("  {line}")));
        out.push(String::new());
    }
    if !cells.is_empty() {
        out.push("Stages, the most time first:".to_owned());
        out.push(format!("{}  stage", join(columns.to_vec())));
        for (cell, stage) in &cells {
            out.push(format!(
                "{}  {}",
                join(cell.iter().map(String::as_str).collect()),
                clip(stage, room)
            ));
        }
        if found.stages.len() > limit {
            out.push(format!(
                "({} more stages: --name or --category narrows it, --json has them all)",
                found.stages.len() - limit
            ));
        }
    }
    out.join("\n").trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(
        id: &str,
        job: &str,
        parent: Option<&str>,
        name: &str,
        start: f64,
        ms: f64,
    ) -> SpanRecord {
        SpanRecord {
            id: id.to_owned(),
            job: job.to_owned(),
            parent: parent.map(str::to_owned),
            kind: "export".to_owned(),
            name: name.to_owned(),
            subject: Some("p1".to_owned()),
            key: None,
            title: None,
            start,
            ms,
            wait_ms: 0.0,
            waits: None,
            wait: None,
            outcome: "ok".to_owned(),
            reason: None,
            attrs: None,
            n: None,
            max_ms: None,
            after: None,
        }
    }

    #[test]
    fn a_timeline_folds_many_and_says_where_the_time_went() {
        let mut spans = vec![span(
            "export-abc123",
            "export-abc123",
            None,
            "export",
            1000.0,
            10_000.0,
        )];
        spans.push(span(
            "s1",
            "export-abc123",
            Some("export-abc123"),
            "render",
            1000.0,
            8000.0,
        ));
        for at in 0..6 {
            spans.push(span(
                &format!("c{at}"),
                "export-abc123",
                Some("s1"),
                "chunk",
                1000.0 + f64::from(at) * 1000.0,
                1000.0,
            ));
        }
        let line = timeline(&spans, "abc123").unwrap();
        assert_eq!(line.job.id, "export-abc123");
        let rows = rows(&line);
        // job, render, 3 chunks, then one row for the other 3.
        assert_eq!(rows.len(), 6);
        assert_eq!(rows.last().unwrap().name, "chunk (3 more)");
        assert_eq!(rows.last().unwrap().n, 3);
        let went = where_went(&line);
        assert_eq!(went.first().unwrap().name, "chunk");
        assert!((went.iter().map(|one| one.ms).sum::<f64>() - 10_000.0).abs() < 1e-6);
        let text = timeline_text(&line, 100);
        assert!(text.starts_with("export export-abc123 (p1)"), "{text}");
        assert!(
            text.contains("Where the time went: chunk 6.0 s (60%)"),
            "{text}"
        );
        let found = stats(&spans, &Filter::default());
        assert_eq!(found.jobs.len(), 1);
        assert_eq!(found.stages.first().unwrap().name, "render");
        assert!(stats_text(&found, 100, 40).contains("Stages, the most time first:"));
        assert_eq!(short(65_000.0), "1m05s");
        assert_eq!(said(7_380_000.0), "2 h 03 min");
        assert_eq!(parse("{\"id\":1}\n#note\n{torn").len(), 0);
    }
}
