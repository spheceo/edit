//! How long each stage of Edit's work took, exactly (apps/server/src/trace.ts). A piece of work is a JOB (an
//! export, an agent turn); its stages are SPANS nested under it. Every span is written when it ends, as one JSON
//! line in `<home>/logs/timings.jsonl` (set aside past 16 MB, five kept), and read back by `edit timeline <job>`,
//! `edit timings` and `edit logs --job` (trace_read.rs, log_read.rs). The human log keeps one line per job as it
//! ends (its id, outcome, time, what it waited on, where the time went), and a line for a stage that failed or took
//! 2 s or more.
//!
//! - `step(name, work)` / `wait(what, work)` time `work` under the CURRENT span (a task-local, or the thread's for
//!   sync code: `within`, `within_sync`); with no current span they just run it.
//! - A span marked waiting for part of its life: `span.waiting("the encoder")` … `span.working()`. Waiting rolls
//!   up: a job's wait is all its stages' waits (by what), and work is its time less that.
//! - A hot loop is never a span each: `span.tally("decode").add(ms, wait_ms)`, written as one span when its parent ends.
//! - Work timed somewhere else (the engine) is told after it ends: `span.record(name, ms, …)`. The engine's own
//!   timings of a project land under the span that claims that project now (`engine_into`).
//! - `quiet`: a job said in the log only when it fails or is slow; `silent`: never.
//!
//! Spans are written by a thread of their own, at most once a second (or at once past 2,000 waiting), so a span's
//! end never waits on the disk.

use crate::fields::{js_number, js_number_opt, json_number, Fields as _};
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, LazyLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::diag;

/// The timings file in `<home>/logs/`, and how it's set aside.
pub const FILE: &str = "timings.jsonl";
pub const ROTATE_BYTES: u64 = 16 << 20;
pub const ROTATE_KEPT: u32 = 5;
/// A request to this server carrying a span runs its route inside it.
pub const HEADER: &str = "x-edit-span";
/// A stage this long or longer is said in the human log.
const SLOW_MS: f64 = 2000.0;
/// How far a stage told after it ended may stray from the one holding it.
pub(crate) const TOLD_SLACK_MS: f64 = 50.0;

fn contained(start: f64, end: f64, outer_start: f64, outer_end: f64) -> bool {
    start >= outer_start - TOLD_SLACK_MS && end <= outer_end + TOLD_SLACK_MS
}

/// Spans written at most this often; more than this many waiting and they're written at once.
const FLUSH_MS: u64 = 1000;
const FLUSH_MOST: usize = 2000;
/// A claim on the engine's timings is kept this long after its render ends.
pub const ENGINE_GRACE_MS: u64 = 1000;

pub type Attrs = Map<String, Value>;

/// A number, whatever JSON wrote it as (a torn or odd line gives 0).
fn number<'de, D: Deserializer<'de>>(from: D) -> Result<f64, D::Error> {
    Ok(Value::deserialize(from)?.as_f64().unwrap_or(0.0))
}

/// One finished span: a line of timings.jsonl (trace.ts `SpanRecord`).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct SpanRecord {
    pub id: String,
    /// Its job's id (the job's own span has id == job).
    pub job: String,
    /// The span it's under, or for a job's own span the span of the job that started it.
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(deserialize_with = "number", serialize_with = "js_number")]
    pub start: f64,
    #[serde(deserialize_with = "number", serialize_with = "js_number")]
    pub ms: f64,
    #[serde(default, deserialize_with = "number", serialize_with = "js_number")]
    pub wait_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waits: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<bool>,
    #[serde(default = "ok")]
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attrs: Option<Attrs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "js_number_opt"
    )]
    pub max_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<bool>,
}

fn ok() -> String {
    "ok".to_owned()
}

impl SpanRecord {
    pub(crate) fn end(&self) -> f64 {
        self.start + self.ms
    }

    /// A job's own span.
    pub fn is_job(&self) -> bool {
        self.id == self.job
    }

    /// Its name as rows say it: a wait as "waiting for …".
    pub fn shown_name(&self) -> String {
        if self.wait == Some(true) {
            format!("waiting for {}", self.name)
        } else {
            self.name.clone()
        }
    }
}

/// What a job or stage is started with.
#[derive(Clone, Default)]
pub struct Options {
    /// A job's id; by default `<kind>-<6 letters>`.
    pub id: Option<String>,
    pub key: Option<String>,
    pub subject: Option<String>,
    pub title: Option<String>,
    pub attrs: Option<Attrs>,
    /// Its area in the human log (the job's kind by default).
    pub area: Option<String>,
    pub quiet: bool,
    pub silent: bool,
    /// A job's start (ms since the epoch) when it was known to be one only after it began; never later than now.
    pub started_at: Option<u64>,
    /// A job's parent span (the current span when none).
    pub parent: Option<Span>,
}

/// Whether words say a cancel or a stop, not a failure.
pub fn cancelled(words: &str) -> bool {
    let lower = words.trim().to_lowercase();
    [
        "canceled",
        "cancelled",
        "stopped",
        "the export was cancelled",
        "aborted",
    ]
    .iter()
    .any(|start| lower.starts_with(start))
}

fn round(ms: f64) -> f64 {
    (ms * 10.0).round() / 10.0
}

fn clip(text: &str) -> String {
    let scrubbed = diag::scrub(text);
    if scrubbed.chars().count() <= 300 {
        scrubbed
    } else {
        format!("{}…", scrubbed.chars().take(299).collect::<String>())
    }
}

fn random_letters(count: usize) -> String {
    const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut bytes = vec![0_u8; count];
    if getrandom::fill(&mut bytes).is_err() {
        let seed = crate::files::now_ms() ^ u64::from(std::process::id());
        for (at, byte) in bytes.iter_mut().enumerate() {
            *byte = (seed >> ((at % 8) * 8)) as u8;
        }
    }
    bytes
        .iter()
        .map(|byte| {
            char::from(
                ALPHABET
                    .get(usize::from(*byte) % ALPHABET.len())
                    .copied()
                    .unwrap_or(b'a'),
            )
        })
        .collect()
}

static PREFIX: LazyLock<String> = LazyLock::new(|| random_letters(3));
static COUNTER: AtomicU64 = AtomicU64::new(0);

fn span_id() -> String {
    let next = COUNTER.fetch_add(1, Ordering::Relaxed) + 1;
    format!("{}{}", *PREFIX, base36(next))
}

fn base36(value: u64) -> String {
    crate::wyhash::radix36(value)
}

// ---------------------------------------------------------------- spans

#[derive(Default)]
struct TallyNow {
    n: u64,
    ms: f64,
    max: f64,
    wait: f64,
    start: f64,
}

/// The engine reports completed stages, usually many chunks and then the
/// stage wrapping them. Count repeat names over the same bounded history.
#[derive(Default)]
struct Reported {
    // Name, start, end and the latest start up to and including this entry.
    recent: VecDeque<(Arc<str>, f64, f64, f64)>,
    counts: HashMap<Arc<str>, usize>,
}

impl Reported {
    fn record(&mut self, name: &str, start: f64, end: f64) -> f64 {
        // A long stage may be reported after a short one. Its start can go
        // backwards. The running maximum is ordered even when that happens.
        let first = self.recent.partition_point(|v| v.3 < start - TOLD_SLACK_MS);
        let held = self
            .recent
            .range(first..)
            .filter(|(one, from, to, _)| {
                one.as_ref() != name
                    && contained(*from, *to, start, end)
                    && self.counts.get(one).is_some_and(|n| *n >= 2)
            })
            .map(|(_, from, to, _)| to - from)
            .sum();
        let latest = self.recent.back().map_or(start, |v| v.3.max(start));
        let key = Arc::<str>::from(name);
        *self.counts.entry(Arc::clone(&key)).or_default() += 1;
        self.recent.push_back((key, start, end, latest));
        if self.recent.len() > 2000 {
            if let Some((old, _, _, _)) = self.recent.pop_front() {
                if let Some(count) = self.counts.get_mut(&old) {
                    *count -= 1;
                    if *count == 0 {
                        self.counts.remove(&old);
                    }
                }
            }
        }
        held
    }
}

#[derive(Default)]
struct NodeState {
    attrs: Option<Attrs>,
    /// Waits rolled up from what's under it, and its own marked ones, by what (in the order first seen).
    waits_by: Vec<(String, f64)>,
    waiting_for: Option<(String, Instant)>,
    tallies: Vec<(String, TallyNow)>,
    /// A job's: time by stage name, for its line.
    stages: Vec<(String, f64)>,
    child_ms: f64,
    told: Reported,
    done: bool,
}

impl NodeState {
    fn finish_wait(&mut self) {
        if let Some((was, since)) = self.waiting_for.take() {
            let ms = since.elapsed().as_secs_f64() * 1000.0;
            if ms > 0.0 {
                add_to(&mut self.waits_by, &was, ms);
            }
        }
    }
}

fn add_to(list: &mut Vec<(String, f64)>, what: &str, ms: f64) {
    match list.iter_mut().find(|(one, _)| one == what) {
        Some((_, total)) => *total += ms,
        None => list.push((what.to_owned(), ms)),
    }
}

struct Node {
    id: String,
    job: String,
    parent: Option<String>,
    kind: String,
    name: String,
    subject: Option<String>,
    key: Option<String>,
    title: Option<String>,
    start: u64,
    began: Instant,
    is_wait: bool,
    area: String,
    quiet: bool,
    silent: bool,
    /// The job it's in (`None`: it's the job).
    root: Option<Span>,
    /// The span it's a stage of.
    up: Option<Span>,
    state: Mutex<NodeState>,
}

/// A job or one of its stages, open until its `end`. Cheap to clone.
#[derive(Clone)]
pub struct Span(Arc<Node>);

/// One tally of a hot loop's steps (`Span::tally`).
pub struct Tally {
    span: Span,
    name: String,
}

impl Tally {
    pub fn add(&self, ms: f64, wait_ms: f64) {
        let mut state = self.span.0.state.lock();
        let at = match state.tallies.iter().position(|(one, _)| *one == self.name) {
            Some(at) => at,
            None => {
                state.tallies.push((
                    self.name.clone(),
                    TallyNow {
                        start: crate::files::now_ms() as f64 - ms,
                        ..TallyNow::default()
                    },
                ));
                state.tallies.len() - 1
            }
        };
        if let Some((_, one)) = state.tallies.get_mut(at) {
            one.n += 1;
            one.ms += ms;
            one.wait += wait_ms;
            one.max = one.max.max(ms);
        }
    }
}

impl Span {
    fn new(
        kind: &str,
        name: &str,
        up: Option<&Span>,
        options: Options,
        is_wait: bool,
        started_by: Option<&Span>,
    ) -> Self {
        let own_job = up.is_none();
        let id = if own_job {
            options
                .id
                .clone()
                .unwrap_or_else(|| format!("{kind}-{}", random_letters(6)))
        } else {
            span_id()
        };
        let root = up.map(|up| up.root());
        let job = root
            .as_ref()
            .map_or_else(|| id.clone(), |root| root.0.id.clone());
        let now = crate::files::now_ms();
        let start = if own_job {
            options.started_at.map_or(now, |at| at.min(now))
        } else {
            now
        };
        let began = Instant::now()
            .checked_sub(Duration::from_millis(now.saturating_sub(start)))
            .unwrap_or_else(Instant::now);
        let area = options
            .area
            .clone()
            .or_else(|| up.map(|up| up.0.area.clone()))
            .unwrap_or_else(|| kind.to_owned());
        let span = Self(Arc::new(Node {
            id: id.clone(),
            job,
            parent: up
                .map(|up| up.0.id.clone())
                .or_else(|| started_by.map(|by| by.0.id.clone())),
            kind: kind.to_owned(),
            name: name.to_owned(),
            subject: options.subject.clone(),
            key: if own_job { options.key.clone() } else { None },
            title: if own_job { options.title.clone() } else { None },
            start,
            began,
            is_wait,
            area,
            quiet: options.quiet,
            silent: options.silent,
            root,
            up: up.cloned(),
            state: Mutex::new(NodeState {
                attrs: options.attrs.clone(),
                ..NodeState::default()
            }),
        }));
        let mut registry = REGISTRY.lock();
        if own_job {
            registry.open.insert(id.clone(), span.clone());
            if let Some(subject) = &span.0.subject {
                let key = format!("{kind}\u{0}{subject}");
                registry.recent.retain(|(one, _)| *one != key);
                registry.recent.push_back((key, span.clone()));
                while registry.recent.len() > 500 {
                    registry.recent.pop_front();
                }
            }
        }
        registry.live.insert(id, span.clone());
        span
    }

    /// The job it's in (itself for a job).
    pub fn root(&self) -> Span {
        self.0.root.clone().unwrap_or_else(|| self.clone())
    }

    pub fn id(&self) -> &str {
        &self.0.id
    }

    pub fn job_id(&self) -> &str {
        &self.0.job
    }

    pub fn kind(&self) -> &str {
        &self.0.kind
    }

    pub fn subject(&self) -> Option<&str> {
        self.0.subject.as_deref()
    }

    pub fn start(&self) -> u64 {
        self.0.start
    }

    pub fn ended(&self) -> bool {
        self.0.state.lock().done
    }

    /// How long it has run, in ms.
    pub fn elapsed(&self) -> f64 {
        self.0.began.elapsed().as_secs_f64() * 1000.0
    }

    /// A stage under it, open until its `end`.
    pub fn child(&self, name: &str, mut options: Options) -> Span {
        options.subject = options.subject.or_else(|| self.0.subject.clone());
        Span::new(&self.0.kind, name, Some(self), options, false, None)
    }

    /// A wait under it for `what`, open until its `end`.
    pub fn wait_span(&self, what: &str, mut options: Options) -> Span {
        options.subject = options.subject.or_else(|| self.0.subject.clone());
        Span::new(&self.0.kind, what, Some(self), options, true, None)
    }

    /// Runs `work` as a stage under it; ends as `work` does.
    pub async fn step<T, E: std::fmt::Display>(
        &self,
        name: &str,
        work: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        run(self.child(name, Options::default()), work).await
    }

    /// Runs `work` as a wait under it for `what`; ends as `work` does.
    pub async fn wait<T, E: std::fmt::Display>(
        &self,
        what: &str,
        work: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        run(self.wait_span(what, Options::default()), work).await
    }

    /// From now it waits for `what` (until `working`, another `waiting`, or its end).
    pub fn waiting(&self, what: &str) {
        let mut state = self.0.state.lock();
        if state
            .waiting_for
            .as_ref()
            .is_some_and(|(one, _)| one == what)
        {
            return;
        }
        state.finish_wait();
        state.waiting_for = Some((what.to_owned(), Instant::now()));
    }

    /// It works again (a `waiting` ends).
    pub fn working(&self) {
        self.0.state.lock().finish_wait();
    }

    /// Small facts about it: frames, bytes, model, tokens, usd.
    pub fn set(&self, attrs: Attrs) -> &Self {
        let mut state = self.0.state.lock();
        state.attrs.get_or_insert_with(Map::new).extend(attrs);
        self
    }

    /// Adds `by` to a number fact.
    pub fn add(&self, name: &str, by: f64) -> &Self {
        let mut state = self.0.state.lock();
        let attrs = state.attrs.get_or_insert_with(Map::new);
        let was = attrs.number_or_zero(name);
        let now = was + by;
        attrs.insert(
            name.to_owned(),
            if now.fract() == 0.0 {
                Value::from(now as i64)
            } else {
                Value::from(now)
            },
        );
        self
    }

    /// A hot loop's steps, counted under it and written as one span when it ends.
    pub fn tally(&self, name: &str) -> Tally {
        Tally {
            span: self.clone(),
            name: name.to_owned(),
        }
    }

    fn note_stage(&self, name: &str, ms: f64) {
        let mut state = self.0.state.lock();
        add_to(&mut state.stages, name, ms);
    }

    fn add_wait(&self, what: &str, ms: f64) {
        if ms <= 0.0 {
            return;
        }
        add_to(&mut self.0.state.lock().waits_by, what, ms);
    }

    fn reported_stage(
        &self,
        name: &str,
        start: f64,
        ms: f64,
        wait_ms: f64,
        outcome: &str,
    ) -> SpanRecord {
        SpanRecord {
            id: span_id(),
            job: self.0.job.clone(),
            parent: Some(self.0.id.clone()),
            kind: self.0.kind.clone(),
            name: name.to_owned(),
            subject: self.0.subject.clone(),
            key: None,
            title: None,
            start: start.round(),
            ms: round(ms),
            wait_ms: round(wait_ms),
            waits: None,
            wait: None,
            outcome: outcome.to_owned(),
            reason: None,
            attrs: None,
            n: None,
            max_ms: None,
            after: None,
        }
    }

    fn write_stage(&self, stage: &SpanRecord, own: f64, wait_ms: f64) {
        write(stage);
        self.root().note_stage(&stage.name, own);
        let mut state = self.0.state.lock();
        state.child_ms += own;
        if wait_ms > 0.0 {
            add_to(&mut state.waits_by, &stage.name, wait_ms);
        }
    }

    /// A stage that ran elsewhere and has ended (the engine's): `ms` long, ending now.
    pub fn record(
        &self,
        name: &str,
        ms: f64,
        outcome: &str,
        reason: Option<&str>,
        attrs: Option<Attrs>,
        wait_ms: f64,
    ) {
        let end = crate::files::now_ms() as f64;
        let start = end - ms;
        let held = self.0.state.lock().told.record(name, start, end);
        let record = SpanRecord {
            reason: reason.map(clip),
            attrs: attrs.filter(|attrs| !attrs.is_empty()),
            after: Some(true),
            ..self.reported_stage(name, start, ms, wait_ms.min(ms), outcome)
        };
        self.write_stage(&record, (ms - held).max(0.0), wait_ms);
        self.said(&record);
    }

    /// Ends it, `ok` unless said. Once: a second end does nothing.
    pub fn end(&self, outcome: &str, reason: Option<&str>) {
        {
            let mut state = self.0.state.lock();
            if state.done {
                return;
            }
            state.done = true;
        }
        self.working();
        REGISTRY.lock().live.remove(&self.0.id);
        let ms = self.elapsed();
        let tallies = std::mem::take(&mut self.0.state.lock().tallies);
        for (name, one) in tallies {
            let record = SpanRecord {
                n: Some(one.n),
                max_ms: Some(round(one.max)),
                ..self.reported_stage(&name, one.start, one.ms, one.wait, "ok")
            };
            self.write_stage(&record, one.ms, one.wait);
        }
        let (waits_by, attrs, child_ms) = {
            let mut state = self.0.state.lock();
            self.count_own_wait(ms, &mut state.waits_by);
            (state.waits_by.clone(), state.attrs.clone(), state.child_ms)
        };
        let record = self.as_record(ms, &waits_by, attrs, Some((outcome, reason)));
        write(&record);
        match &self.0.root {
            None => {
                REGISTRY.lock().open.remove(&self.0.id);
                self.summary(&record);
            }
            Some(root) => {
                let (stage, own) = if self.0.is_wait {
                    (format!("waiting for {}", self.0.name), ms)
                } else {
                    (self.0.name.clone(), (ms - child_ms).max(0.0))
                };
                root.note_stage(&stage, own);
                if let Some(up) = &self.0.up {
                    up.0.state.lock().child_ms += ms;
                    // Its waits count in what it's under.
                    if !up.ended() {
                        for (what, took) in &waits_by {
                            up.add_wait(what, *took);
                        }
                    }
                }
                self.said(&record);
            }
        }
    }

    /// Ends it as `error` says: cancelled for a cancel or stop, else failed with its words.
    pub fn fail(&self, error: &str) {
        self.end(
            if cancelled(error) {
                "cancelled"
            } else {
                "failed"
            },
            Some(error),
        );
    }

    fn count_own_wait(&self, ms: f64, waits: &mut Vec<(String, f64)>) {
        if self.0.is_wait {
            match waits.iter_mut().find(|(one, _)| *one == self.0.name) {
                Some((_, total)) => *total = ms,
                None => waits.push((self.0.name.clone(), ms)),
            }
        }
    }

    fn as_record(
        &self,
        ms: f64,
        waits_by: &[(String, f64)],
        attrs: Option<Attrs>,
        ending: Option<(&str, Option<&str>)>,
    ) -> SpanRecord {
        let wait_ms = ms.min(waits_by.iter().map(|(_, ms)| ms).sum());
        let shown_waits =
            ending.is_some() && !(waits_by.is_empty() || (self.0.is_wait && waits_by.len() == 1));
        let (outcome, reason) = ending.unwrap_or(("running", None));
        SpanRecord {
            id: self.0.id.clone(),
            job: self.0.job.clone(),
            parent: self.0.parent.clone(),
            kind: self.0.kind.clone(),
            name: self.0.name.clone(),
            subject: self.0.subject.clone(),
            key: self.0.key.clone(),
            title: self.0.title.clone(),
            start: self.0.start as f64,
            ms: round(ms),
            wait_ms: round(wait_ms),
            waits: shown_waits.then(|| {
                waits_by
                    .iter()
                    .map(|(what, ms)| (what.clone(), json_number(round(*ms))))
                    .collect()
            }),
            wait: self.0.is_wait.then_some(true),
            outcome: outcome.to_owned(),
            reason: reason.map(clip),
            attrs,
            n: None,
            max_ms: None,
            after: None,
        }
    }

    /// The span as it stands, as a running one (`open_records`).
    pub fn snapshot(&self) -> SpanRecord {
        let ms = self.elapsed();
        let state = self.0.state.lock();
        let mut waits: Vec<(String, f64)> = state.waits_by.clone();
        if let Some((what, since)) = &state.waiting_for {
            add_to(&mut waits, what, since.elapsed().as_secs_f64() * 1000.0);
        }
        self.count_own_wait(ms, &mut waits);
        self.as_record(ms, &waits, state.attrs.clone(), None)
    }

    /// A stage's line in the human log: failed, or slow.
    fn said(&self, record: &SpanRecord) {
        if self.0.silent {
            return;
        }
        let root = self.root();
        let head = match &root.0.title {
            Some(title) => format!("{} ({title})", root.0.id),
            None => root.0.id.clone(),
        };
        if record.outcome == "failed" {
            diag::warn!(
                &self.0.area,
                "{head} · {} failed after {}: {}",
                record.name,
                diag::human(record.ms),
                record.reason.as_deref().unwrap_or("?")
            );
        } else if !self.0.quiet
            && record.outcome == "ok"
            && record.ms >= SLOW_MS
            && record.n.is_none()
            && record.after != Some(true)
        {
            let what = if record.wait == Some(true) {
                format!("waited {} for {}", diag::human(record.ms), record.name)
            } else {
                let waited = if record.wait_ms >= 1000.0 {
                    format!(" ({} of it waiting)", diag::human(record.wait_ms))
                } else {
                    String::new()
                };
                format!("{} took {}{waited}", record.name, diag::human(record.ms))
            };
            diag::info!(&self.0.area, "{head} · {what}");
        }
    }

    /// The job's line as it ends: its outcome, time, what it waited on and where the time went.
    fn summary(&self, record: &SpanRecord) {
        if self.0.silent || (self.0.quiet && record.outcome == "ok" && record.ms < SLOW_MS) {
            return;
        }
        let about = match (&self.0.title, &self.0.subject) {
            (Some(title), _) => format!(" ({title})"),
            (None, Some(subject)) => format!(" ({subject})"),
            (None, None) => String::new(),
        };
        let what = format!("{} {}{about}", self.0.name, self.0.id);
        let head = match record.outcome.as_str() {
            "ok" => format!("{what} done in {}", diag::human(record.ms)),
            "cancelled" => format!("{what} cancelled after {}", diag::human(record.ms)),
            _ => format!(
                "{what} failed after {}: {}",
                diag::human(record.ms),
                record.reason.as_deref().unwrap_or("?")
            ),
        };
        let (mut waits, mut stages) = {
            let state = self.0.state.lock();
            (state.waits_by.clone(), state.stages.clone())
        };
        waits.sort_by(|a, b| b.1.total_cmp(&a.1));
        let waits: Vec<String> = waits
            .iter()
            .take(3)
            .map(|(on, ms)| format!("{on} {}", diag::human(*ms)))
            .collect();
        let waited = if record.wait_ms >= 1000.0 {
            let on = edit_formats::list_note!(waits, ", ", " ({})").unwrap_or_default();
            format!("; waited {}{on}", diag::human(record.wait_ms))
        } else {
            String::new()
        };
        stages.retain(|(_, ms)| *ms >= 1.0);
        stages.sort_by(|a, b| b.1.total_cmp(&a.1));
        let top: Vec<String> = stages
            .iter()
            .take(3)
            .map(|(name, ms)| format!("{name} {}", diag::human(*ms)))
            .collect();
        let most = edit_formats::list_note!(top, ", ", "; most time: {}").unwrap_or_default();
        let line = format!("{head}{waited}{most}");
        if record.outcome == "failed" {
            diag::warn(&self.0.area, &line);
        } else {
            diag::info(&self.0.area, &line);
        }
    }
}

async fn run<T, E: std::fmt::Display>(
    span: Span,
    work: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    let result = within(Some(span.clone()), work).await;
    match &result {
        Ok(_) => span.end("ok", None),
        Err(error) => span.fail(&error.to_string()),
    }
    result
}

// ---------------------------------------------------------------- the current span

tokio::task_local! {
    static CURRENT: Option<Span>;
}

/// The current task’s span.
pub fn current() -> Option<Span> {
    CURRENT.try_with(Clone::clone).ok().flatten()
}

/// Runs `work` with `span` as the current span (`None`: none).
pub async fn within<F: Future>(span: Option<Span>, work: F) -> F::Output {
    CURRENT.scope(span, work).await
}

/// Starts a job: work with an id of its own. Under the current span (or `options.parent`), that span is its parent.
pub fn job(kind: &str, name: &str, options: Options) -> Span {
    let parent = options.parent.clone().or_else(current);
    Span::new(kind, name, None, options, false, parent.as_ref())
}

/// Runs `work` as a stage of the current span; with none, just runs it.
pub async fn step<T, E: std::fmt::Display>(
    name: &str,
    work: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    match current() {
        Some(under) => under.step(name, work).await,
        None => work.await,
    }
}

/// Runs `work` as a wait of the current span for `what`; with none, just runs it.
pub async fn wait<T, E: std::fmt::Display>(
    what: &str,
    work: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    match current() {
        Some(under) => under.wait(what, work).await,
        None => work.await,
    }
}

/// Facts onto the current span, if any.
pub fn attrs(given: Attrs) {
    if let Some(span) = current() {
        span.set(given);
    }
}

// ---------------------------------------------------------------- open spans

#[derive(Default)]
struct Registry {
    /// Jobs open now, by id.
    open: HashMap<String, Span>,
    /// Every span open now, by id.
    live: HashMap<String, Span>,
    /// The latest job of each kind on each subject, open or ended.
    recent: VecDeque<(String, Span)>,
    /// The spans that claim the engine's timings of a subject now.
    engine: HashMap<String, Vec<Span>>,
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(|| Mutex::new(Registry::default()));

/// The job of `kind` on `subject` open now (the latest started).
pub fn find(kind: &str, subject: &str) -> Option<Span> {
    REGISTRY
        .lock()
        .open
        .values()
        .filter(|span| span.0.kind == kind && span.0.subject.as_deref() == Some(subject))
        .max_by_key(|span| span.0.start)
        .cloned()
}

/// The latest job of `kind` on `subject`, open or ended.
pub fn latest(kind: &str, subject: &str) -> Option<Span> {
    let key = format!("{kind}\u{0}{subject}");
    REGISTRY
        .lock()
        .recent
        .iter()
        .find(|(one, _)| *one == key)
        .map(|(_, span)| span.clone())
}

/// An open span by its id (`x-edit-span`).
pub fn get(id: &str) -> Option<Span> {
    REGISTRY.lock().live.get(id).cloned()
}

/// Every span open now, as it stands (running).
pub fn open_records() -> Vec<SpanRecord> {
    let spans: Vec<Span> = REGISTRY.lock().live.values().cloned().collect();
    spans.iter().map(Span::snapshot).collect()
}

/// A claim on the engine's timings of a subject (`engine_into`): let go of with `release` (or when dropped).
pub struct EngineClaim {
    subject: String,
    span: Option<Span>,
}

impl EngineClaim {
    pub fn release(mut self) {
        self.let_go();
    }

    fn let_go(&mut self) {
        let Some(span) = self.span.take() else {
            return;
        };
        let subject = self.subject.clone();
        let drop_it = move || {
            let mut registry = REGISTRY.lock();
            let now: Vec<Span> = registry
                .engine
                .get(&subject)
                .map(|claims| {
                    claims
                        .iter()
                        .filter(|one| !Arc::ptr_eq(&one.0, &span.0))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            if now.is_empty() {
                registry.engine.remove(&subject);
            } else {
                registry.engine.insert(subject, now);
            }
        };
        // The engine's last timings (the join) may come after its wait does.
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(async move {
                    tokio::time::sleep(Duration::from_millis(ENGINE_GRACE_MS)).await;
                    drop_it();
                });
            }
            Err(_) => {
                let _ = edit_engine::util::spawn_named("trace grace", move || {
                    std::thread::sleep(Duration::from_millis(ENGINE_GRACE_MS));
                    drop_it();
                });
            }
        }
    }
}

impl Drop for EngineClaim {
    fn drop(&mut self) {
        self.let_go();
    }
}

/// The engine's timings of `subject` go under `span` until the claim is let go of (and a second after). Two claims
/// on one subject at once can't be told apart, so while both claim it its timings go to neither.
pub fn engine_into(subject: &str, span: &Span) -> EngineClaim {
    REGISTRY
        .lock()
        .engine
        .entry(subject.to_owned())
        .or_default()
        .push(span.clone());
    EngineClaim {
        subject: subject.to_owned(),
        span: Some(span.clone()),
    }
}

/// A stage the engine timed, its attrs as JSON: put under the one span that claims that project now, as one that
/// ended now; whether it was. Its wait among its attrs (`wait_ms`, or the chunk's plan, decode and encode waits).
pub fn from_engine_attrs(
    area: &str,
    name: &str,
    ms: f64,
    failure: Option<&str>,
    subject: &str,
    attrs: Option<&str>,
) -> bool {
    let mut given: Option<Attrs> = attrs.and_then(|text| serde_json::from_str(text).ok());
    let num = |given: &Option<Attrs>, key: &str| {
        given
            .as_ref()
            .and_then(|attrs| attrs.get(key))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
    };
    let wait_ms = match given.as_ref().and_then(|attrs| attrs.get("wait_ms")) {
        Some(Value::Number(wait)) => wait.as_f64().unwrap_or(0.0),
        _ => {
            num(&given, "plan_wait_ms")
                + num(&given, "decode_wait_ms")
                + num(&given, "encode_wait_ms")
        }
    };
    if let Some(attrs) = given.as_mut() {
        attrs.remove("wait_ms");
    }
    from_engine(area, name, ms, failure, subject, given, wait_ms)
}

/// A stage the engine timed on `subject`: under the one span that claims it now; whether it was.
pub fn from_engine(
    area: &str,
    name: &str,
    ms: f64,
    failure: Option<&str>,
    subject: &str,
    attrs: Option<Attrs>,
    wait_ms: f64,
) -> bool {
    if subject.is_empty() {
        return false;
    }
    let under = {
        let registry = REGISTRY.lock();
        match registry.engine.get(subject).map(Vec::as_slice) {
            Some([one]) => one.clone(),
            _ => return false,
        }
    };
    let prefix = format!("{area}: ");
    let stage = name.strip_prefix(&prefix).unwrap_or(name);
    let own = format!("{subject}: ");
    let why = failure.map(|failure| failure.strip_prefix(&own).unwrap_or(failure));
    let outcome = match why {
        None => "ok",
        Some(why) if cancelled(why) => "cancelled",
        Some(_) => "failed",
    };
    under.record(stage, ms, outcome, why, attrs, wait_ms);
    true
}

// ---------------------------------------------------------------- the file

enum Message {
    Line(String),
    Flush(mpsc::Sender<()>),
}

/// Where spans are written: a thread of its own appending to a timings file, set aside as it grows. It ends once
/// it's let go of (dropped), writing what it holds first.
pub struct Writer {
    sender: mpsc::Sender<Message>,
    path: PathBuf,
}

impl Writer {
    /// Starts writing to `path`, set aside past `bytes`, `kept` kept.
    pub fn start(path: &Path, bytes: u64, kept: u32) -> std::io::Result<Self> {
        let mut file = diag::Rotating::open(path, bytes, kept)?;
        let (sender, heard) = mpsc::channel::<Message>();
        edit_engine::util::spawn_named("timings", move || {
            let mut held: Vec<String> = Vec::new();
            let mut since: Option<Instant> = None;
            let put = |held: &mut Vec<String>, file: &mut diag::Rotating| {
                if held.is_empty() {
                    return;
                }
                let mut text = held.join("\n");
                text.push('\n');
                file.write(text.as_bytes());
                held.clear();
            };
            loop {
                let patience = since.map_or(Duration::from_secs(3600), |since| {
                    Duration::from_millis(FLUSH_MS).saturating_sub(since.elapsed())
                });
                // Ends when the Writer is dropped (the sender gone), after writing what it holds.
                match heard.recv_timeout(patience) {
                    Ok(Message::Line(line)) => {
                        held.push(line);
                        since.get_or_insert_with(Instant::now);
                        if held.len() >= FLUSH_MOST {
                            put(&mut held, &mut file);
                            since = None;
                        }
                    }
                    Ok(Message::Flush(done)) => {
                        put(&mut held, &mut file);
                        since = None;
                        let _ = done.send(());
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        put(&mut held, &mut file);
                        since = None;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        put(&mut held, &mut file);
                        return;
                    }
                }
            }
        })?;
        Ok(Self {
            sender,
            path: path.to_path_buf(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn write(&self, record: &SpanRecord) {
        if let Ok(line) = serde_json::to_string(record) {
            let _ = self.sender.send(Message::Line(line));
        }
    }

    /// Writes what's held; returns once it's on disk (a second at most).
    pub fn flush(&self) {
        let (done, heard) = mpsc::channel();
        if self.sender.send(Message::Flush(done)).is_ok() {
            let _ = heard.recv_timeout(Duration::from_secs(5));
        }
    }
}

static WRITER: Mutex<Option<Arc<Writer>>> = Mutex::new(None);

/// Starts writing spans to `<home>/logs/timings.jsonl` (the last home opened wins).
pub fn open_file(home: &Path) {
    let path = home.join("logs").join(FILE);
    match Writer::start(&path, ROTATE_BYTES, ROTATE_KEPT) {
        Ok(writer) => {
            let before = WRITER.lock().replace(Arc::new(writer));
            if let Some(before) = before {
                before.flush();
            }
        }
        Err(error) => diag::warn!("trace", "can't write {}: {error}", path.display()),
    }
}

fn write(record: &SpanRecord) {
    let writer = WRITER.lock().clone();
    if let Some(writer) = writer {
        writer.write(record);
    }
}

/// Writes what's held; returns once it's on disk. Blocks: from async code, call it off the workers.
pub fn flush() {
    let writer = WRITER.lock().clone();
    if let Some(writer) = writer {
        writer.flush();
    }
}

/// The timings file being written, once opened.
pub fn file_path() -> Option<PathBuf> {
    WRITER
        .lock()
        .as_ref()
        .map(|writer| writer.path().to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_time_counts_only_repeated_stages_and_expires_old_occurrences() {
        let mut history = Reported::default();
        assert_eq!(history.record("chunk", 100., 110.), 0.);
        assert_eq!(history.record("other", 100., 110.), 0.);
        assert_eq!(history.record("chunk", 200., 210.), 0.);
        // The containing stage can start earlier than the last report and
        // its clocks can disagree by up to 50 ms on either side.
        assert_eq!(history.record("render", 150., 160.), 20.);
        assert_eq!(history.record("begin", 150.01, 160.), 10.);
        assert_eq!(history.record("end", 150., 159.99), 10.);
        for _ in 0..1995 {
            history.record("tick", 1000., 1001.);
        }
        assert_eq!(history.record("late", 80., 240.), 0.);
        assert_eq!(history.recent.len(), 2000);
        assert_eq!(history.counts.get("chunk"), Some(&1));
        assert!(!history.counts.contains_key("other"));
    }

    #[test]
    fn active_and_completed_records_agree_on_waits_and_attributes() {
        let job = Span::new(
            "capture",
            "job",
            None,
            Options {
                quiet: true,
                ..Options::default()
            },
            false,
            None,
        );
        let span = job.wait_span("codec", Options::default());
        span.set(Map::from_iter([("size".to_owned(), Value::from(3))]));
        span.add_wait("disk", 4.2);
        let snapshot = span.snapshot();
        assert_eq!(snapshot.wait, Some(true));
        assert_eq!(snapshot.ms, snapshot.wait_ms);
        assert!(snapshot.waits.is_none());
        let mut waits = vec![("codec".to_owned(), 1.), ("disk".to_owned(), 4.2)];
        span.count_own_wait(8., &mut waits);
        let done = span.as_record(
            8.,
            &waits,
            snapshot.attrs.clone(),
            Some(("failed", Some("disconnected"))),
        );
        assert_eq!(done.wait_ms, 8.);
        assert_eq!(done.waits.unwrap()["codec"], 8);
        assert_eq!(done.attrs, snapshot.attrs);
        assert_eq!(done.reason.as_deref(), Some("disconnected"));
        span.end("ok", None);
        job.end("ok", None);
    }

    #[test]
    fn a_job_and_its_stages_are_written_as_they_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let writer = Writer::start(&path, ROTATE_BYTES, ROTATE_KEPT).unwrap();
        let job = Span::new(
            "export",
            "export",
            None,
            Options {
                id: Some("export-abc123".to_owned()),
                subject: Some("p1".to_owned()),
                quiet: true,
                ..Options::default()
            },
            false,
            None,
        );
        let stage = job.child("render", Options::default());
        let wait = stage.wait_span("the encoder", Options::default());
        std::thread::sleep(Duration::from_millis(5));
        wait.end("ok", None);
        stage.end("ok", None);
        job.end("ok", None);
        // Written through this writer (the global one is for a home).
        for record in [wait.snapshot(), stage.snapshot(), job.snapshot()] {
            writer.write(&record);
        }
        writer.flush();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 3);
        assert!(find("export", "p1").is_none());
        assert_eq!(latest("export", "p1").unwrap().id(), "export-abc123");
        assert!(cancelled("Cancelled by the person"));
        assert!(!cancelled("it failed"));
    }
}
