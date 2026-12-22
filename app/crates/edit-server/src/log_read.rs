//! Reading this machine's log and timings, filtered as apps/server/src/log_read.ts does: by time (`since`), level,
//! area, a pattern, or one job (`job`: the lines about it while it ran, by its id, project, name or task). The routes
//! (routes/logs.rs) answer `edit logs`, `edit timeline` and `edit timings` with it. Remote reads use the same job and entry filters
//! on the chunks sent by the selected Mac.
//! Everything here reads files: callers run it off the async workers.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::{Regex, RegexBuilder};
use serde::Serialize;
use serde_json::{json, Value};

use crate::trace::{self, SpanRecord};
use crate::trace_read::{self, Timeline};

/// `30m`, `2h`, `1d`, `45s` (or seconds) in ms; `None` when it isn't one.
pub fn duration(text: &str) -> Option<u64> {
    static DURATION: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"^(\d+(?:\.\d+)?)(s|m|h|d|w)?$").ok());
    let found = DURATION.as_ref()?.captures(text.trim())?;
    let amount: f64 = found.get(1)?.as_str().parse().ok()?;
    let unit = match found.get(2).map_or("s", |unit| unit.as_str()) {
        "m" => 60_000.0,
        "h" => 3_600_000.0,
        "d" => 86_400_000.0,
        "w" => 604_800_000.0,
        _ => 1000.0,
    };
    Some((amount * unit) as u64)
}

/// Shown before listing any reports when Edit is signed out.
pub const NOT_SIGNED_IN: &str = "reading another computer's log needs Edit signed in (edit login)";

/// A machine name from the reports index becomes a directory on this computer.
pub(crate) fn report_machine(key: &str) -> Option<String> {
    let mac = key
        .strip_prefix("edit/reports/latest/")?
        .strip_suffix(".txt")?;
    (!mac.is_empty()
        && mac
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
    .then(|| mac.to_owned())
}

pub(crate) fn require_logs(paths: &[PathBuf], mac: &str, from: u64) -> Result<(), String> {
    if paths.is_empty() {
        return Err(format!(
            "{mac} sent no log since {}: Edit wasn't open there",
            crate::jobs::iso(from)
        ));
    }
    Ok(())
}

pub(crate) fn named_mac(name: &str, macs: &[String]) -> Result<String, String> {
    let wanted = crate::problem_reports::slug(name);
    if macs.contains(&wanted) {
        return Ok(wanted);
    }
    let found: Vec<_> = macs
        .iter()
        .filter(|mac| mac.contains(&wanted))
        .map(String::as_str)
        .collect();
    match found.as_slice() {
        [one] => Ok((*one).to_owned()),
        [] => {
            let names = if macs.is_empty() {
                "none have".to_owned()
            } else {
                macs.join(", ")
            };
            Err(format!(
                "no computer called {name} has sent a report: {names}"
            ))
        }
        _ => Err(format!("{name} could be {}", found.join(" or "))),
    }
}

/// A log's lines and their time zone (minutes east of UTC).
pub struct Chunk {
    pub tz: i64,
    pub lines: Vec<String>,
}

/// This machine's log files (edit.log and those set aside) last written at or after `from`, oldest first.
pub fn local_log(dir: &Path, from: u64) -> Vec<Chunk> {
    let tz = crate::diag::zone_minutes(crate::files::now_ms());
    let mut out = Vec::new();
    for n in (0..=crate::diag::ROTATE_KEPT).rev() {
        let path = if n == 0 {
            dir.join("edit.log")
        } else {
            dir.join(format!("edit.log.{n}"))
        };
        let written = std::fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|at| at.as_millis() as u64);
        if written.is_none_or(|written| written < from) {
            continue;
        }
        let bytes = std::fs::read(&path).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
        if lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        out.push(Chunk { tz, lines });
    }
    out
}

/// A log line's time (ms since the epoch) from its local stamp and the zone it was written in.
pub fn line_time(line: &str, tz: i64) -> Option<u64> {
    static STAMP: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"^(\d{4})-(\d\d)-(\d\d) (\d\d):(\d\d):(\d\d)\.(\d{3}) ").ok());
    let found = STAMP.as_ref()?.captures(line)?;
    let part = |at: usize| -> Option<i64> { found.get(at)?.as_str().parse().ok() };
    let days = days_from_civil(part(1)?, part(2)?, part(3)?);
    let ms = (((days * 24 + part(4)?) * 60 + part(5)?) * 60 + part(6)?) * 1000 + part(7)?;
    u64::try_from(ms - tz * 60_000).ok()
}

/// Days since 1970-01-01 of a civil date (Howard Hinnant's).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year - era * 400;
    let of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let of_cycle = of_era * 365 + of_era / 4 - of_era / 100 + of_year;
    era * 146_097 + of_cycle - 719_468
}

/// A test an entry (its lines and time) passes to be picked.
pub type EntryTest<'a> = &'a dyn Fn(&[String], u64) -> bool;

/// What `pick` keeps.
#[derive(Default)]
pub struct Pick<'a> {
    pub from: u64,
    pub to: Option<u64>,
    pub level: Option<String>,
    pub area: Option<String>,
    pub grep: Option<Regex>,
    pub limit: usize,
    pub test: Option<EntryTest<'a>>,
}

/// The lines of `chunks` from `from` on that match (level=warn|error, area=, grep=), each entry with its
/// continuation lines; the last `limit` entries, and how many matched.
pub fn pick(chunks: &[Chunk], options: &Pick) -> (usize, Vec<String>) {
    // Several areas at once: `export,agent`.
    let areas: Option<Vec<String>> = options.area.as_ref().map(|area| {
        area.split(',')
            .map(|one| one.trim().to_owned())
            .filter(|one| !one.is_empty())
            .collect()
    });
    let levels: Option<&[&str]> = match options.level.as_deref() {
        Some("error") => Some(&["ERROR"]),
        Some("warn") => Some(&["WARN", "ERROR"]),
        _ => None,
    };
    let limit = options.limit.max(1);
    let mut entries: std::collections::VecDeque<Vec<String>> = std::collections::VecDeque::new();
    let mut matched = 0;
    for chunk in chunks {
        let mut entry: Option<(Vec<String>, u64)> = None;
        let mut close = |entry: &mut Option<(Vec<String>, u64)>| {
            let Some((lines, at)) = entry.take() else {
                return;
            };
            let head = lines.first().map_or("", String::as_str);
            let keep = at >= options.from
                && options.to.is_none_or(|to| at <= to)
                && levels.is_none_or(|levels| {
                    levels.iter().any(|one| head.contains(&format!(" {one} [")))
                })
                && areas.as_ref().is_none_or(|areas| {
                    areas
                        .iter()
                        .any(|area| head.contains(&format!(" [{area}] ")))
                })
                && options
                    .grep
                    .as_ref()
                    .is_none_or(|grep| grep.is_match(&lines.join("\n")))
                && options.test.is_none_or(|test| test(&lines, at));
            if keep {
                matched += 1;
                entries.push_back(lines);
                if entries.len() > limit {
                    entries.pop_front();
                }
            }
        };
        for line in &chunk.lines {
            match line_time(line, chunk.tz) {
                Some(time) => {
                    close(&mut entry);
                    entry = Some((vec![line.clone()], time));
                }
                None => {
                    if let Some((lines, _)) = entry.as_mut() {
                        lines.push(line.clone());
                    }
                }
            }
        }
        close(&mut entry);
    }
    (matched, entries.into_iter().flatten().collect())
}

/// One log entry (a line and its continuation lines).
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Entry {
    pub at: String,
    pub level: String,
    pub area: String,
    pub message: String,
}

/// Lines as entries (time, level, area, words; a continuation joined to its line), for --json.
pub fn entries(lines: &[String]) -> Vec<Entry> {
    static LINE: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"^(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\.\d{3}) (INFO|WARN|ERROR) \[([^\]]*)\] (.*)$")
            .ok()
    });
    let mut out: Vec<Entry> = Vec::new();
    for line in lines {
        let found = LINE.as_ref().and_then(|re| re.captures(line));
        match found {
            Some(found) => out.push(Entry {
                at: found.get(1).map_or("", |m| m.as_str()).to_owned(),
                level: found.get(2).map_or("", |m| m.as_str()).to_lowercase(),
                area: found.get(3).map_or("", |m| m.as_str()).to_owned(),
                message: found.get(4).map_or("", |m| m.as_str()).to_owned(),
            }),
            None => {
                if let Some(last) = out.last_mut() {
                    last.message.push('\n');
                    last.message.push_str(line);
                }
            }
        }
    }
    out
}

/// The ids and names a job's lines say, and when it ran: from its timeline (the jobs it started too).
pub struct JobLines {
    pub from: u64,
    pub to: u64,
    pub words: Vec<String>,
}

impl JobLines {
    pub fn test(&self, entry: &[String], at: u64) -> bool {
        let head = entry.first().map_or("", String::as_str);
        at >= self.from
            && at <= self.to
            && self.words.iter().any(|word| head.contains(word.as_str()))
    }
}

pub fn job_lines(line: &Timeline) -> JobLines {
    let mut words: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for span in line.spans.iter().filter(|span| span.is_job()) {
        let attr = |name: &str| {
            span.attrs
                .as_ref()
                .and_then(|attrs| attrs.get(name))
                .and_then(Value::as_str)
        };
        for one in [
            Some(span.id.as_str()),
            span.key.as_deref(),
            span.subject.as_deref(),
            span.title.as_deref(),
            attr("task"),
            attr("short"),
        ]
        .into_iter()
        .flatten()
        {
            if one.chars().count() >= 4 && seen.insert(one.to_owned()) {
                words.push(one.to_owned());
            }
        }
    }
    let start = line.job.start.max(0.0) as u64;
    JobLines {
        from: start.saturating_sub(2000),
        to: start
            .saturating_add(line.job.ms.max(0.0) as u64)
            .saturating_add(2000),
        words,
    }
}

/// What `logs` reads.
#[derive(Clone, Debug, Default)]
pub struct LogQuery {
    /// ms since the epoch: lines from then on.
    pub from: u64,
    pub level: Option<String>,
    /// One area or several, comma-separated.
    pub area: Option<String>,
    pub grep: Option<String>,
    /// Only the lines about this job while it ran (its id, task, key, project or name).
    pub job: Option<String>,
    /// The last this many entries.
    pub limit: usize,
}

/// What `logs` found.
#[derive(Clone, Debug, Serialize)]
pub struct Picked {
    /// Entries matched (more than `lines` holds when cut to the limit).
    pub matched: usize,
    pub lines: Vec<String>,
    /// The job asked for, when there was one.
    pub job: Option<SpanRecord>,
    /// Said about what was read.
    pub notes: Vec<String>,
}

/// The log lines `query` picks on this machine; `Err` says why it can't (a job not in the timings, a bad pattern).
pub fn logs(home: &Path, query: &LogQuery) -> Result<Picked, String> {
    let job = match &query.job {
        Some(named) => Some(find_job(&spans(home, 0), named, None)?),
        None => None,
    };
    let from = job.as_ref().map_or(query.from, |job| job.1.from);
    filtered(query, job, local_log(&home.join("logs"), from), Vec::new())
}

pub(crate) type LogJob = (SpanRecord, JobLines);

pub(crate) fn find_job(
    all: &[SpanRecord],
    named: &str,
    mac: Option<&str>,
) -> Result<LogJob, String> {
    let line = trace_read::timeline(all, named).ok_or_else(|| {
        let place = mac.map_or_else(String::new, |mac| format!(" {mac} sent"));
        format!("no job {named} in the timings{place} (edit timings lists the kinds; edit timeline <project> finds a project's)")
    })?;
    let lines = job_lines(&line);
    Ok((line.job, lines))
}

pub(crate) fn sent_spans(paths: &[PathBuf]) -> Result<Vec<SpanRecord>, String> {
    let mut all = Vec::new();
    for path in paths {
        let (_, _, lines) = crate::log_ship::read_sent(path)?;
        all.extend(trace_read::parse(&lines.join("\n")));
    }
    Ok(all)
}

pub(crate) fn sent_logs(
    paths: &[PathBuf],
    query: &LogQuery,
    job: Option<LogJob>,
) -> Result<Picked, String> {
    let mut chunks = Vec::new();
    let mut notes = Vec::new();
    for path in paths {
        let (header, tz, lines) = crate::log_ship::read_sent(path)?;
        notes.extend(header.into_iter().skip(1));
        chunks.push(Chunk {
            tz: tz.unwrap_or(0),
            lines,
        });
    }
    if let Some(at) = paths
        .last()
        .and_then(|path| crate::log_ship::key_time(&path.to_string_lossy()))
    {
        let age = crate::diag::human(crate::files::now_ms().saturating_sub(at) as f64);
        notes.push(format!(
            "the latest of {} chunk(s) was sent {age} ago",
            chunks.len()
        ));
    }
    filtered(query, job, chunks, notes)
}

fn filtered(
    query: &LogQuery,
    job: Option<LogJob>,
    chunks: Vec<Chunk>,
    notes: Vec<String>,
) -> Result<Picked, String> {
    let (job, lines_of) = job.unzip();
    let from = lines_of.as_ref().map_or(query.from, |lines| lines.from);
    let grep = match &query.grep {
        None => None,
        Some(pattern) => Some(
            RegexBuilder::new(pattern)
                .case_insensitive(true)
                .build()
                .map_err(|_| format!("grep={pattern} isn't a pattern"))?,
        ),
    };
    let test =
        |entry: &[String], at: u64| lines_of.as_ref().is_none_or(|lines| lines.test(entry, at));
    let (matched, lines) = pick(
        &chunks,
        &Pick {
            from,
            to: lines_of.as_ref().map(|lines| lines.to),
            level: query.level.as_ref().map(|level| level.to_lowercase()),
            area: query.area.clone(),
            grep,
            limit: query.limit.max(1),
            test: Some(&test),
        },
    );
    Ok(Picked {
        matched,
        lines,
        job,
        notes,
    })
}

/// The spans since `from` on this machine: the files (what's held written first) and what's open now.
pub fn spans(home: &Path, from: u64) -> Vec<SpanRecord> {
    trace::flush();
    trace_read::with_open(
        trace_read::read(&home.join("logs"), from),
        trace::open_records(),
    )
}

/// Read only this home's recorded spans for the slim CLI. Do not open the
/// app or acquire the home lock when all the operator needs is diagnostics.
pub(crate) fn offline(args: &[String]) -> Result<Value, String> {
    let [home, route, options] = args else {
        return Err("read-trace needs a home, a route and its options".to_owned());
    };
    let home = Path::new(home);
    let options: std::collections::HashMap<String, String> =
        serde_json::from_str(options).map_err(|e| e.to_string())?;
    if options.contains_key("mac") {
        return Err(NOT_SIGNED_IN.to_owned());
    }
    let from = match options.get("since") {
        Some(text) => crate::files::now_ms().saturating_sub(
            duration(text).ok_or_else(|| format!("since={text} isn't a time: 30m, 2h, 1d, 1w"))?,
        ),
        None if route == "/api/trace/timings" => crate::files::now_ms().saturating_sub(86_400_000),
        None => 0,
    };
    let read = || trace_read::read(&home.join("logs"), from);
    match route.as_str() {
        "/api/trace/timeline" => {
            let id = options.get("id").ok_or("timeline needs an id")?;
            let width = options
                .get("width")
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|width| *width >= 40)
                .unwrap_or(100);
            Ok(trace_read::timeline(&read(), id).map_or_else(
                || json!({"job": null}),
                |line| timeline_answer(&line, width),
            ))
        }
        "/api/trace/timings" => Ok(json!(trace_read::stats(
            &read(),
            &trace_read::Filter {
                since: Some(from),
                category: options.get("category").cloned(),
                name: options.get("name").cloned(),
            }
        ))),
        "/api/host/logs" => {
            let query = LogQuery {
                from,
                level: options.get("level").cloned(),
                area: options.get("area").cloned(),
                grep: options.get("grep").cloned(),
                job: Some(options.get("job").ok_or("logs needs a job")?.clone()),
                limit: options
                    .get("lines")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(500),
            };
            Ok(json!(logs(home, &query)?))
        }
        _ => Err("unknown trace operation".to_owned()),
    }
}

/// A timeline's answer: the job, its rows, where the time went, and its text at `width`.
pub fn timeline_answer(line: &Timeline, width: usize) -> Value {
    json!({
        "job": line.job,
        "rows": trace_read::rows(line),
        "where": trace_read::where_went(line),
        "others": line.others.iter().map(|one| json!({
            "id": one.id,
            "start": trace_read::js_value(one.start),
            "outcome": one.outcome,
            "ms": trace_read::js_value(one.ms),
        })).collect::<Vec<_>>(),
        "spans": line.spans,
        "text": trace_read::timeline_text(line, width),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn stopped_edit_reads_job_timeline_stats_and_logs_without_opening_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        std::fs::create_dir(&logs).unwrap();
        let at = crate::files::now_ms().saturating_sub(5_000);
        let span = json!({"id":"export-1234","job":"export-1234","kind":"export","start":at,"ms":500,"outcome":"ok"});
        std::fs::write(logs.join("timings.jsonl"), format!("{span}\n")).unwrap();
        let stamp = crate::diag::stamp(at);
        std::fs::write(logs.join("edit.log"), format!("{stamp} WARN [export] export-1234 slow\n  detail\n{stamp} INFO [export] another job\n")).unwrap();
        let read = |route: &str, options: Value| {
            offline(&[
                dir.path().display().to_string(),
                route.into(),
                options.to_string(),
            ])
        };
        let timeline = read("/api/trace/timeline", json!({"id":"1234"})).unwrap();
        assert_eq!(timeline.pointer("/job/id").unwrap(), "export-1234");
        assert!(read("/api/trace/timeline", json!({"id":"unknown"})).unwrap()["job"].is_null());
        let stats = read(
            "/api/trace/timings",
            json!({"since":"1h","category":"export"}),
        )
        .unwrap();
        assert_eq!(stats["jobs"].as_array().unwrap().len(), 1);
        let lines = read("/api/host/logs", json!({"job":"1234"})).unwrap();
        assert_eq!(lines["matched"], 1);
        assert_eq!(
            lines["lines"].as_array().unwrap().last().unwrap(),
            "  detail"
        );
        assert_eq!(
            read("/api/host/logs", json!({"mac":"other","job":"1234"})).unwrap_err(),
            NOT_SIGNED_IN
        );
    }

    #[test]
    fn invalid_report_keys_missing_logs_and_bad_patterns_are_distinct() {
        assert_eq!(
            report_machine("edit/reports/latest/mac-1.txt").as_deref(),
            Some("mac-1")
        );
        for name in ["../outside", "/tmp", "a/b", "", "wrong.json", ".."] {
            assert!(report_machine(&format!("edit/reports/latest/{name}.txt")).is_none());
        }
        assert!(require_logs(&[], "studio", 0)
            .unwrap_err()
            .starts_with("studio sent no log since "));
        let query = LogQuery {
            grep: Some("[".to_owned()),
            ..LogQuery::default()
        };
        assert_eq!(
            sent_logs(&[], &query, None).unwrap_err(),
            "grep=[ isn't a pattern"
        );
        assert_eq!(
            sent_logs(&[], &LogQuery::default(), None).unwrap().matched,
            0
        );
    }

    #[test]
    fn shipped_job_uses_its_own_timings_time_zone_and_chunk_notes() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let write = |suffix: &str, text: &str| {
            let path = dir
                .path()
                .join(format!("2026-10-22T19-24-00.000Z.{suffix}.gz"));
            let file = std::fs::File::create(&path).unwrap();
            let mut gzip = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
            gzip.write_all(text.as_bytes()).unwrap();
            gzip.finish().unwrap();
            path
        };
        let timing = write(
            "timings",
            r#"{"id":"export-1234","job":"export-1234","kind":"export","start":1792696985123,"ms":500}"#,
        );
        let all = sent_spans(&[timing]).unwrap();
        let job = find_job(&all, "1234", Some("studio")).unwrap();
        let log = write("log", "# studio times UTC+02:00\n# missed lines\n2026-10-22 21:23:05.123 WARN [export] export-1234 slow\n  detail\n2026-10-22 21:23:05.200 WARN [export] unrelated\n2026-10-22 21:23:10.000 WARN [export] export-1234 late\n");
        let query = LogQuery {
            job: Some("1234".to_owned()),
            limit: 10,
            ..LogQuery::default()
        };
        let picked = sent_logs(&[log], &query, Some(job)).unwrap();
        assert_eq!(picked.job.unwrap().id, "export-1234");
        assert_eq!(picked.matched, 1);
        assert_eq!(picked.lines.last().unwrap(), "  detail");
        assert_eq!(picked.notes.first().unwrap(), "missed lines");
        assert!(picked
            .notes
            .last()
            .unwrap()
            .starts_with("the latest of 1 chunk(s)"));
    }

    #[test]
    fn durations_and_stamps_read_as_the_bun_server_reads_them() {
        assert_eq!(duration("30m"), Some(1_800_000));
        assert_eq!(duration("1.5h"), Some(5_400_000));
        assert_eq!(duration("45"), Some(45_000));
        assert_eq!(duration("soon"), None);
        // 2026-10-22 21:23:05.123 at UTC+2.
        assert_eq!(
            line_time("2026-10-22 21:23:05.123 INFO [edit] hi", 120),
            Some(1_792_696_985_123)
        );
        let chunks = [Chunk {
            tz: 0,
            lines: vec![
                "2026-10-22 21:23:05.123 INFO [edit] one".to_owned(),
                "2026-10-22 21:23:06.000 WARN [export] two".to_owned(),
                "  more of two".to_owned(),
                "2026-10-22 21:23:07.000 ERROR [agent] three".to_owned(),
            ],
        }];
        let (matched, lines) = pick(
            &chunks,
            &Pick {
                level: Some("warn".to_owned()),
                limit: 1,
                ..Pick::default()
            },
        );
        assert_eq!(matched, 2);
        assert_eq!(lines, vec!["2026-10-22 21:23:07.000 ERROR [agent] three"]);
        let (_, lines) = pick(
            &chunks,
            &Pick {
                area: Some("export, edit".to_owned()),
                limit: 10,
                ..Pick::default()
            },
        );
        let found = entries(&lines);
        assert_eq!(found.len(), 2);
        assert_eq!(found.get(1).unwrap().message, "two\n  more of two");
        assert_eq!(found.get(1).unwrap().level, "warn");
    }
}
