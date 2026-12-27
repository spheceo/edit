//! The person's Claude plan (plan_limit.ts, claude_usage.ts): once any Claude call hears the plan is used up, the
//! rest wait for its reset instead of asking into it ("You've hit your 5-hour limit · resets 11:50pm (Asia/Dubai)"),
//! then carry on by themselves; a reset more than six hours off isn't waited for. And what Edit asked of the plan, by
//! day, at API prices (`<home>/claude-usage.json`, each session's running total in `<home>/claude-sessions.json` so a
//! resumed session's carried-over total isn't counted twice).

use crate::fields::Fields as _;
use std::path::Path;

use regex::Regex;
use serde_json::{json, Map, Value};

use crate::diag;
use crate::files::now_ms;

/// Waited for at most this long; a later reset fails the work instead.
pub const MAX_WAIT_MS: u64 = 6 * 60 * 60_000;
/// A limit whose reset couldn't be read: asked again after this.
const UNKNOWN_WAIT_MS: u64 = 15 * 60_000;
/// After the reset, a moment for Anthropic's side to agree.
const AFTER_RESET_MS: u64 = 60_000;

/// Whether Claude Code said the plan is used up (not busy: a rate limit passes in a minute).
pub fn is_limit(said: &str) -> bool {
    static NOT: std::sync::LazyLock<Option<Regex>> = std::sync::LazyLock::new(|| {
        Regex::new(r"(?i)rate.?limit|output (token|limit)|max.?turns|maximum number of turns").ok()
    });
    static LIMIT: std::sync::LazyLock<Option<Regex>> = std::sync::LazyLock::new(|| {
        Regex::new(r"(?i)\bhit your\b[^.]*\blimit|usage limit|limit (?:will )?reset|limit reached|out of (?:extra )?usage").ok()
    });
    if NOT.as_ref().is_some_and(|not| not.is_match(said)) {
        return false;
    }
    LIMIT.as_ref().is_some_and(|limit| limit.is_match(said))
}

/// The zone a reset names ("Asia/Dubai"), when it names one.
pub fn zone_named(said: &str) -> Option<String> {
    reset_parts(said).and_then(|parts| parts.zone)
}

struct ResetParts {
    month: Option<String>,
    day: Option<u32>,
    hour: u32,
    minute: u32,
    pm: bool,
    zone: Option<String>,
}

fn reset_parts(said: &str) -> Option<ResetParts> {
    static PATTERN: std::sync::LazyLock<Option<Regex>> = std::sync::LazyLock::new(|| {
        Regex::new(r"(?i)resets?\s+(?:at\s+)?(?:([A-Za-z]{3})[a-z]*\.?\s+(\d{1,2})(?:st|nd|rd|th)?,?\s+(?:at\s+)?)?(\d{1,2})(?::(\d{2}))?\s*(am|pm)\b(?:\s*\(([^)]+)\))?").ok()
    });
    let found = PATTERN.as_ref()?.captures(said)?;
    Some(ResetParts {
        month: found.get(1).map(|one| one.as_str().to_lowercase()),
        day: found.get(2).and_then(|one| one.as_str().parse().ok()),
        hour: found.get(3)?.as_str().parse().ok()?,
        minute: found
            .get(4)
            .and_then(|one| one.as_str().parse().ok())
            .unwrap_or(0),
        pm: found.get(5)?.as_str().eq_ignore_ascii_case("pm"),
        zone: found
            .get(6)
            .map(|one| one.as_str().trim().to_owned())
            .filter(|zone| !zone.is_empty()),
    })
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

/// Days since 1970-01-01 of a civil date.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let month = i64::from(month);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The civil date (year, month 1–12, day) and weekday (0 Sunday) of days since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, u32, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let month = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    let year = yoe + era * 400 + i64::from(month <= 2);
    let weekday = u32::try_from((days + 4).rem_euclid(7)).unwrap_or(0);
    (year, month, day, weekday)
}

/// When the plan comes back, from "resets 11:50pm (Asia/Dubai)" or "resets Nov 7, 9am (…)", the named zone's offset
/// (minutes east of UTC, at `now`) given; `None` when it doesn't say.
pub fn reset_of(said: &str, now: u64, offset_minutes: i64) -> Option<u64> {
    let parts = reset_parts(said)?;
    let offset = offset_minutes * 60_000;
    let now_i = i64::try_from(now).ok()?;
    let wall_now = now_i + offset;
    let days_now = wall_now.div_euclid(86_400_000);
    let (year_now, month_now, day_now, _) = civil_from_days(days_now);
    let hour = parts.hour % 12 + if parts.pm { 12 } else { 0 };
    let minute = parts.minute;
    let at = |year: i64, month: u32, day: u32| {
        days_from_civil(year, month, day) * 86_400_000
            + i64::from(hour) * 3_600_000
            + i64::from(minute) * 60_000
    };
    let mut wall = match &parts.month {
        Some(month) => {
            let index = MONTHS.iter().position(|one| one == month)?;
            at(year_now, u32::try_from(index + 1).ok()?, parts.day?)
        }
        None => at(year_now, month_now, day_now),
    };
    // A time already past today is tomorrow's; a date already past is next year's.
    if wall <= wall_now {
        match &parts.month {
            None => wall += 86_400_000,
            Some(month) => {
                let index = MONTHS.iter().position(|one| one == month)?;
                wall = at(year_now + 1, u32::try_from(index + 1).ok()?, parts.day?);
            }
        }
    }
    u64::try_from(wall - offset).ok()
}

/// A named zone's offset now (minutes east of UTC), blocking (`date` with it as `TZ`); `None` for a zone this
/// computer doesn't know.
pub fn zone_offset(zone: &str) -> Option<i64> {
    if zone.contains("..") || zone.starts_with('/') {
        return None;
    }
    let known = ["/usr/share/zoneinfo", "/var/db/timezone/zoneinfo"]
        .iter()
        .any(|root| Path::new(root).join(zone).is_file());
    if !known {
        return None;
    }
    let output = std::process::Command::new("date")
        .env("TZ", zone)
        .arg("+%z")
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let text = text.trim();
    let sign = if text.starts_with('-') { -1 } else { 1 };
    let digits = text.trim_start_matches(['+', '-']);
    let hours: i64 = digits.get(..2)?.parse().ok()?;
    let minutes: i64 = digits.get(2..4)?.parse().ok()?;
    Some(sign * (hours * 60 + minutes))
}

/// The offset to read a reset in: its own zone's (looked up off the async workers), else this computer's.
pub async fn offset_for(said: &str) -> i64 {
    let now = now_ms();
    match zone_named(said) {
        Some(zone) => tokio::task::spawn_blocking(move || zone_offset(&zone))
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| diag::zone_minutes(now)),
        None => diag::zone_minutes(now),
    }
}

/// When the plan is back, as a person reads it: "11:51 PM" today, "Tue 9:01 AM" within the week, "Nov 23, 9:01 AM"
/// after (this computer's time).
pub fn when(at: u64, now: u64) -> String {
    let local = |ms: u64| {
        let offset = diag::zone_minutes(ms) * 60_000;
        let wall = i64::try_from(ms).unwrap_or(0) + offset;
        let days = wall.div_euclid(86_400_000);
        let rest = wall.rem_euclid(86_400_000);
        let (year, month, day, weekday) = civil_from_days(days);
        (
            year,
            month,
            day,
            weekday,
            rest / 3_600_000,
            (rest / 60_000) % 60,
        )
    };
    let (year, month, day, weekday, hour, minute) = local(at);
    let (year_now, month_now, day_now, ..) = local(now);
    let half = if hour < 12 { "AM" } else { "PM" };
    let shown = if hour % 12 == 0 { 12 } else { hour % 12 };
    let time = format!("{shown}:{minute:02} {half}");
    if (year, month, day) == (year_now, month_now, day_now) {
        return time;
    }
    if at.saturating_sub(now) < 6 * 24 * 60 * 60_000 {
        const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        return format!("{} {time}", DAYS.get(weekday as usize).unwrap_or(&"Sun"));
    }
    const NAMES: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{} {day}, {time}",
        NAMES
            .get(month.saturating_sub(1) as usize)
            .unwrap_or(&"Jan")
    )
}

/// What the person sees when the work won't wait (a reset too far off).
pub fn too_long(until: u64) -> String {
    format!(
        "Your Claude plan is used up until {}. Nothing was changed; start it again then.",
        when(until, now_ms())
    )
}

/// The family a limit names ("hit your Fable limit"), "" when it's the whole plan's.
fn limited_family(said: &str) -> &'static str {
    static NAMED: std::sync::LazyLock<Option<Regex>> =
        std::sync::LazyLock::new(|| Regex::new(r"(?i)\bhit your (\w+) (?:weekly )?limit").ok());
    NAMED
        .as_ref()
        .and_then(|named| named.captures(said))
        .and_then(|found| family_of(found.get(1)?.as_str()))
        .unwrap_or("")
}

/// The model family a limit or a model id names ("fable", "opus", …), or None: the whole plan, or a model Edit can't
/// place.
pub fn family_of(said: &str) -> Option<&'static str> {
    let lower = said.to_ascii_lowercase();
    ["fable", "mythos", "opus", "sonnet", "haiku"]
        .into_iter()
        .find(|family| lower.contains(family))
}

/// The plan's state on this computer: used up until when, and what Claude said, for the whole plan ("") or one model
/// family when Claude names it ("You've hit your Fable limit · … Switch to another model"). Dec 19: JJ's edit chat ran
/// out of Fable until Wednesday, and every Opus script on his Mac stopped with "Your Claude plan is used up", which
/// Opus never said.
#[derive(Default)]
pub struct Limit {
    limited: parking_lot::Mutex<std::collections::HashMap<&'static str, (u64, String)>>,
}

impl Limit {
    /// Notes what Claude Code said when the plan ran out (its reset read at `offset` minutes); the other calls wait
    /// from now. True when it's news.
    pub fn note(&self, said: &str, now: u64, offset: i64) -> bool {
        let until = reset_of(said, now, offset).unwrap_or(now + UNKNOWN_WAIT_MS) + AFTER_RESET_MS;
        let family = limited_family(said);
        let mut limited = self.limited.lock();
        if limited.get(family).is_some_and(|(at, _)| *at >= until) {
            return false;
        }
        limited.insert(family, (until, said.to_owned()));
        diag::warn(
            "claude",
            &format!(
                "the Claude plan is used up{} (\"{}\"): {} waits until {}, then carries on",
                if family.is_empty() {
                    String::new()
                } else {
                    format!(" for {family}")
                },
                said.chars().take(160).collect::<String>(),
                if family.is_empty() {
                    "Claude's work".to_owned()
                } else {
                    format!("{family}'s work")
                },
                diag::stamp(until)
            ),
        );
        true
    }

    /// When the plan comes back for `family` ("" the whole plan), forgetting a reset that's past.
    fn at(&self, family: &str, now: u64) -> Option<u64> {
        let mut limited = self.limited.lock();
        limited.retain(|_, (at, _)| *at > now);
        let whole = limited.get("").map(|(at, _)| *at);
        let own = (!family.is_empty())
            .then(|| limited.get(family).map(|(at, _)| *at))
            .flatten();
        whole.max(own)
    }

    /// Any of the plan is used up until this time (ms), or `None`: for a caller that can't say which model it asks.
    pub fn until(&self, now: u64) -> Option<u64> {
        let mut limited = self.limited.lock();
        limited.retain(|_, (at, _)| *at > now);
        limited.values().map(|(at, _)| *at).max()
    }

    /// The plan is used up for `model` until this time (ms), or `None`: the whole plan's limit, or its family's. A
    /// model Edit can't place waits for any limit, as `until`.
    pub fn until_for(&self, model: &str, now: u64) -> Option<u64> {
        match family_of(model) {
            Some(family) => self.at(family, now),
            None => self.until(now),
        }
    }

    /// Waits while the plan is used up for `model`; the words of `too_long` when the reset is too far off.
    pub async fn room(&self, model: &str) -> Result<(), String> {
        loop {
            let now = now_ms();
            let Some(at) = self.until_for(model, now) else {
                return Ok(());
            };
            if at - now > MAX_WAIT_MS {
                return Err(too_long(at));
            }
            tokio::time::sleep(std::time::Duration::from_millis((at - now).min(60_000))).await;
        }
    }

    /// Tests: clear.
    pub fn reset(&self) {
        self.limited.lock().clear();
    }
}

// --------------------------------------------------------------------------------------------- what was spent

/// Days kept.
const KEEP_DAYS: usize = 30;
/// Sessions' totals kept.
const SESSIONS_KEPT: usize = 500;

/// The local day, as the log writes it.
pub(super) fn day_of(at: u64) -> String {
    let offset = diag::zone_minutes(at) * 60_000;
    let wall = i64::try_from(at).unwrap_or(0) + offset;
    let (year, month, day, _) = civil_from_days(wall.div_euclid(86_400_000));
    format!("{year}-{month:02}-{day:02}")
}

/// One label for the same kind of call: no repair turns, no "section 3 of 5".
pub fn label_of(label: &str) -> String {
    static OF: std::sync::LazyLock<Option<Regex>> =
        std::sync::LazyLock::new(|| Regex::new(r"\b\d+ of \d+\b").ok());
    let label = label
        .replacen(" (repair turn)", "", 1)
        .replacen("(repair turn)", "", 1);
    let label = OF.as_ref().map_or(label.clone(), |of| {
        of.replacen(&label, 1, "N of N").into_owned()
    });
    label.trim().to_owned()
}

/// What a call in `session` spent, given its session's `total` so far (`sessions`: [id, total] oldest first).
pub fn spent_now(sessions: &mut Vec<(String, f64)>, session: Option<&str>, total: f64) -> f64 {
    if !total.is_finite() || total <= 0.0 {
        return 0.0;
    }
    let Some(session) = session.filter(|session| !session.is_empty()) else {
        return total;
    };
    let before = sessions
        .iter()
        .position(|(id, _)| id == session)
        .map(|at| sessions.remove(at).1)
        .unwrap_or(0.0);
    sessions.push((session.to_owned(), total));
    let skip = sessions.len().saturating_sub(SESSIONS_KEPT);
    sessions.drain(..skip);
    if total >= before {
        total - before
    } else {
        total
    }
}

// Different chats and script jobs finish on separate blocking threads. Atomic
// replacement alone doesn't protect a read-modify-write of either tally.
static USAGE: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

pub(super) fn read_usage(home: &Path) -> Map<String, Value> {
    std::fs::read_to_string(home.join("claude-usage.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Edit's API-price spend in (from, to]. A call straddling the interval
/// contributes only the share of its duration inside it.
pub fn spent_between(home: &Path, from: u64, to: u64) -> f64 {
    interval(&read_usage(home), from, to)
}

pub(super) fn interval(days: &Map<String, Value>, from: u64, to: u64) -> f64 {
    if to <= from {
        return 0.;
    }
    let mut total = 0.;
    for day in days.values() {
        for sample in day.items("times") {
            let (Some(end), Some(cost)) = (
                sample.get(0).and_then(Value::as_u64),
                sample.get(1).and_then(Value::as_f64),
            ) else {
                continue;
            };
            let ms = sample.get(2).and_then(Value::as_u64).unwrap_or_default();
            if ms == 0 {
                if end > from && end <= to {
                    total += cost;
                }
            } else {
                let overlap = end.min(to).saturating_sub(from.max(end.saturating_sub(ms)));
                total += cost * overlap as f64 / ms as f64;
            }
        }
    }
    total
}

/// Retained days, oldest first, with the most expensive labels first.
pub fn days_kept(home: &Path) -> Vec<Value> {
    let mut days: Vec<_> = read_usage(home).into_iter().collect();
    days.sort_by(|a, b| a.0.cmp(&b.0));
    days.into_iter()
        .map(|(day, data)| {
            let mut rows: Vec<_> = data
                .object("calls")
                .into_iter()
                .flatten()
                .filter_map(|(key, value)| {
                    Some((key, value.get(0)?.as_f64()?, value.get(1)?.as_u64()?))
                })
                .collect();
            rows.sort_by(|a, b| b.1.total_cmp(&a.1));
            json!({"day":day,"rows":rows,"limits":data.unsigned("limits").unwrap_or_default()})
        })
        .collect()
}

/// Records one Claude call's cost (dollars at API prices) under `label` (blocking: two small files in `home`).
/// Answers the dollars counted.
pub fn record(home: &Path, label: &str, usd: f64, now: u64, ms: u64, session: Option<&str>) -> f64 {
    let _held = USAGE.lock();
    let sessions_file = home.join("claude-sessions.json");
    let mut sessions: Vec<(String, f64)> = std::fs::read_to_string(&sessions_file)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|pair| Some((pair.get(0)?.as_str()?.to_owned(), pair.get(1)?.as_f64()?)))
        .collect();
    let spent = match session {
        Some(_) => {
            let spent = spent_now(&mut sessions, session, usd);
            let text: Vec<Value> = sessions
                .iter()
                .map(|(id, total)| json!([id, super::chat::js_number(*total)]))
                .collect();
            let _ = crate::files::write_atomic(
                &sessions_file,
                Value::Array(text).to_string().as_bytes(),
            );
            spent
        }
        None if usd.is_finite() => usd,
        None => 0.,
    };
    let usage_file = home.join("claude-usage.json");
    let mut days = read_usage(home);
    let key = day_of(now);
    let day = days
        .entry(key)
        .or_insert_with(|| json!({ "calls": {}, "limits": 0 }));
    if let Some(day) = day.as_object_mut() {
        let label = label_of(label);
        let calls = day.entry("calls".to_owned()).or_insert_with(|| json!({}));
        if let Some(calls) = calls.as_object_mut() {
            let was = calls
                .get(&label)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let dollars = was.first().and_then(Value::as_f64).unwrap_or(0.0) + spent;
            let count = was.get(1).and_then(Value::as_u64).unwrap_or(0) + 1;
            calls.insert(
                label,
                json!([super::chat::js_number((dollars * 1e6).round() / 1e6), count]),
            );
        }
        let times = day.entry("times".to_owned()).or_insert_with(|| json!([]));
        if let Some(times) = times.as_array_mut() {
            times.push(json!([
                now,
                super::chat::js_number((spent * 1e6).round() / 1e6),
                ms
            ]));
        }
    }
    keep_days(&mut days);
    let _ = crate::files::write_atomic(&usage_file, Value::Object(days).to_string().as_bytes());
    spent
}

/// Notes a time the plan was used up (blocking).
pub fn limit_hit(home: &Path, now: u64) {
    let _held = USAGE.lock();
    let usage_file = home.join("claude-usage.json");
    let mut days = read_usage(home);
    let day = days
        .entry(day_of(now))
        .or_insert_with(|| json!({ "calls": {}, "limits": 0 }));
    if let Some(day) = day.as_object_mut() {
        let limits = day.unsigned("limits").unwrap_or(0) + 1;
        day.insert("limits".to_owned(), json!(limits));
    }
    keep_days(&mut days);
    let _ = crate::files::write_atomic(&usage_file, Value::Object(days).to_string().as_bytes());
}

fn keep_days(days: &mut Map<String, Value>) {
    let mut keys: Vec<String> = days.keys().cloned().collect();
    keys.sort();
    let drop = keys.len().saturating_sub(KEEP_DAYS);
    for key in keys.into_iter().take(drop) {
        days.remove(&key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_used_up_plan_is_told_from_a_rate_limit() {
        assert!(is_limit(
            "You've hit your 5-hour limit · resets 11:50pm (Asia/Dubai)"
        ));
        assert!(is_limit("Claude AI usage limit reached|1762300000"));
        assert!(!is_limit("rate_limit_error: slow down"));
        assert!(!is_limit("Claude Code stopped: maximum number of turns"));
    }

    #[test]
    fn a_reset_is_read_in_its_zone() {
        // 2026-12-14 12:00 UTC; Dubai is +4, so 16:00 there.
        let now =
            u64::try_from(days_from_civil(2026, 12, 14) * 86_400_000 + 12 * 3_600_000).unwrap();
        let at = reset_of("resets 11:50pm (Asia/Dubai)", now, 240).unwrap();
        // 23:50 Dubai = 19:50 UTC the same day.
        assert_eq!(at, now + 7 * 3_600_000 + 50 * 60_000);
        // A time already past is tomorrow's.
        let morning = reset_of("resets 9am (Asia/Dubai)", now, 240).unwrap();
        assert_eq!(morning, now + 17 * 3_600_000);
        let dated = reset_of("resets Nov 7, 9am", now, 0).unwrap();
        assert_eq!(
            dated,
            u64::try_from(days_from_civil(2027, 11, 7) * 86_400_000 + 9 * 3_600_000).unwrap()
        );
        assert_eq!(reset_of("try later", now, 0), None);
        assert_eq!(
            zone_named("resets 9am (Europe/London)").as_deref(),
            Some("Europe/London")
        );
    }

    #[test]
    fn a_limit_holds_until_its_reset() {
        let limit = Limit::default();
        let now = 1_000_000;
        assert!(limit.note("You've hit your limit", now, 0));
        let until = limit.until(now).unwrap();
        assert_eq!(until, now + UNKNOWN_WAIT_MS + AFTER_RESET_MS);
        assert!(!limit.note("You've hit your limit", now, 0));
        assert_eq!(limit.until(until + 1), None);
    }

    #[test]
    fn a_models_own_limit_holds_only_that_model() {
        let limit = Limit::default();
        let now = 1_000_000;
        let said = "You've hit your Fable limit · resets Dec 23 at 8am (Europe/Copenhagen). Switch to another model, or manage usage credits";
        assert!(limit.note(said, now, 60));
        let fable = limit.until_for("claude-fable-5-2", now).unwrap();
        assert!(fable > now);
        assert_eq!(limit.until_for("claude-opus-5-6", now), None);
        assert_eq!(limit.until_for("sonnet", now), None);
        // A caller that can't say which model it asks waits for any.
        assert_eq!(limit.until(now), Some(fable));
        assert_eq!(limit.until_for("", now), Some(fable));
        // The whole plan's limit holds every model.
        assert!(limit.note("You've hit your limit · resets 9pm", now, 0));
        assert!(limit.until_for("claude-opus-5-6", now).is_some());
        assert_eq!(limited_family("You've hit your weekly limit"), "");
        assert_eq!(limited_family("You've hit your Opus weekly limit"), "opus");
    }

    #[test]
    fn a_resumed_session_counts_only_what_it_added() {
        let mut sessions = Vec::new();
        assert!((spent_now(&mut sessions, Some("s"), 15.85) - 15.85).abs() < 1e-9);
        assert!((spent_now(&mut sessions, Some("s"), 16.02) - 0.17).abs() < 1e-9);
        assert!((spent_now(&mut sessions, Some("s"), 0.5) - 0.5).abs() < 1e-9);
        assert!((spent_now(&mut sessions, None, 2.0) - 2.0).abs() < 1e-9);
        assert_eq!(
            label_of("Claude opus section 3 of 5 (repair turn)"),
            "Claude opus section N of N"
        );
    }

    #[test]
    fn calls_are_tallied_by_day() {
        let home = tempfile::tempdir().unwrap();
        let now = now_ms();
        assert!(
            (record(home.path(), "edit chat opus", 1.5, now, 10, Some("a")) - 1.5).abs() < 1e-9
        );
        assert!(
            (record(home.path(), "edit chat opus", 2.0, now, 10, Some("a")) - 0.5).abs() < 1e-9
        );
        limit_hit(home.path(), now);
        let days: Value = serde_json::from_str(
            &std::fs::read_to_string(home.path().join("claude-usage.json")).unwrap(),
        )
        .unwrap();
        let today = &days[day_of(now)];
        assert_eq!(today["calls"]["edit chat opus"], json!([2, 2]));
        assert_eq!(today["limits"], 1);
        assert_eq!(today["times"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn overlapping_calls_contribute_proportionally_and_no_tallies_are_lost() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let now = now_ms();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    record(root, "build", 1., now, 1000, None);
                });
            }
            scope.spawn(|| {
                limit_hit(root, now);
            });
            scope.spawn(|| {
                record(root, "chat", 3., now - 500, 0, None);
            });
        });
        assert_eq!(spent_between(root, now - 500, now), 4.);
        assert_eq!(spent_between(root, now - 1000, now - 500), 7.);
        let kept = days_kept(root);
        let latest = kept.last().unwrap();
        assert_eq!(latest["limits"], 1);
        assert_eq!(latest["rows"][0], json!(["build", 8., 8]));
    }

    #[test]
    fn days_and_weekdays_come_out_right() {
        assert_eq!(civil_from_days(0), (1970, 1, 1, 4));
        assert_eq!(
            civil_from_days(days_from_civil(2026, 12, 14)),
            (2026, 12, 14, 1)
        );
    }
}
