//! The small words every command says things in (cli_client.ts, cli_wait.ts, events.ts): how long ago, how big,
//! how long, this machine's name, a time of day.

use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::J;

/// Now, in milliseconds since 1970 (`Date.now()`).
pub fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |since| since.as_millis() as f64)
}

/// `Math.round`: halves up, toward +∞.
pub fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

/// `value.toFixed(digits)`.
pub fn to_fixed(value: f64, digits: usize) -> String {
    let scale = 10_f64.powi(i32::try_from(digits).unwrap_or(0));
    let rounded = js_round(value * scale) / scale;
    format!("{rounded:.digits$}")
}

/// How long ago `ms` was, in a word ("3m", "2h", "5d"); "" for none.
pub fn ago(ms: Option<f64>) -> String {
    ago_at(ms, now_ms())
}

pub fn ago_at(ms: Option<f64>, now: f64) -> String {
    let Some(ms) = ms.filter(|ms| *ms > 0.0) else {
        return String::new();
    };
    let seconds = js_round((now - ms) / 1000.0).max(0.0);
    if seconds < 60.0 {
        format!("{seconds}s")
    } else if seconds < 3600.0 {
        format!("{}m", js_round(seconds / 60.0))
    } else if seconds < 86_400.0 {
        format!("{}h", js_round(seconds / 3600.0))
    } else {
        format!("{}d", js_round(seconds / 86_400.0))
    }
}

/// `ago` of a JSON number (null, missing or 0: "").
pub fn ago_of(value: &J) -> String {
    ago(value.num())
}

/// `bytes` as people read it ("1.2 GB").
pub fn size(bytes: f64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    let number = if value >= 10.0 || unit == 0 {
        format!("{}", js_round(value))
    } else {
        to_fixed(value, 1)
    };
    format!("{number} {}", UNITS.get(unit).copied().unwrap_or("B"))
}

/// What a cancel or Stop kept and didn't, after its first words: ": 92 cleaned pieces kept; 15 pieces not done…".
pub fn cancel_words(done: &J) -> String {
    let said: Vec<&str> = [done.get("kept").text(), done.get("dropped").text()]
        .into_iter()
        .filter(|one| !one.is_empty())
        .collect();
    if said.is_empty() {
        String::new()
    } else {
        format!(": {}", said.join("; "))
    }
}

/// "opus · high · $0.84 of $5": a turn's model, effort and spend against its budget.
pub fn turn_words(turn: &J) -> String {
    let budget = turn.get("budget_usd").num();
    let spent = turn.get("spent_usd").num();
    let money = match (spent, budget) {
        (Some(spent), Some(budget)) => {
            format!("${} of ${}", to_fixed(spent, 2), J::number_text(budget))
        }
        (Some(spent), None) => format!("${}", to_fixed(spent, 2)),
        (None, Some(budget)) => format!("budget ${}", J::number_text(budget)),
        (None, None) => String::new(),
    };
    [
        turn.get("model").text().to_owned(),
        turn.get("effort").text().to_owned(),
        money,
    ]
    .into_iter()
    .filter(|one| !one.is_empty())
    .collect::<Vec<_>>()
    .join(" · ")
}

/// "2h", "90m", "1h30m", "45s", "1d", or seconds, as milliseconds; None when it isn't one (cli_wait.ts `duration`).
pub fn duration(text: &str) -> Option<f64> {
    if is_decimal(text) {
        return text.parse::<f64>().ok().map(|seconds| seconds * 1000.0);
    }
    let squeezed: String = text.chars().filter(|one| !one.is_whitespace()).collect();
    let mut total = 0.0;
    let mut parts = 0;
    let mut rest = squeezed.as_str();
    while !rest.is_empty() {
        let digits = rest
            .find(|one: char| !(one.is_ascii_digit() || one == '.'))
            .unwrap_or(rest.len());
        let (number, after) = rest.split_at(digits);
        if !is_decimal(number) {
            return None;
        }
        let mut unit_chars = after.chars();
        let unit = match unit_chars.next() {
            Some('d') => 86_400_000.0,
            Some('h') => 3_600_000.0,
            Some('m') => 60_000.0,
            Some('s') => 1000.0,
            _ => return None,
        };
        total += number.parse::<f64>().ok()? * unit;
        parts += 1;
        rest = unit_chars.as_str();
    }
    (parts > 0).then_some(total)
}

/// `^\d+(\.\d+)?$`.
pub fn is_decimal(text: &str) -> bool {
    let (whole, fraction) = match text.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (text, None),
    };
    !whole.is_empty()
        && whole.bytes().all(|one| one.is_ascii_digit())
        && fraction.is_none_or(|fraction| {
            !fraction.is_empty() && fraction.bytes().all(|one| one.is_ascii_digit())
        })
}

/// `Number(text)` for the plain decimals people type: trimmed, empty is 0, anything else not a number is NaN.
pub fn js_number(text: &str) -> f64 {
    let text = text.trim();
    if text.is_empty() {
        return 0.0;
    }
    let body = text.strip_prefix(['+', '-']).unwrap_or(text);
    let plain = !body.is_empty()
        && body
            .chars()
            .all(|one| one.is_ascii_digit() || matches!(one, '.' | 'e' | 'E' | '+' | '-'))
        && body
            .chars()
            .next()
            .is_some_and(|one| one.is_ascii_digit() || one == '.');
    if body == "Infinity" {
        return if text.starts_with('-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    if !plain {
        return f64::NAN;
    }
    text.parse::<f64>().unwrap_or(f64::NAN)
}

/// Seconds as people read a time left: "40 s", "17 min", "1.5 h".
pub fn lasting(seconds: f64) -> String {
    if seconds < 90.0 {
        format!("{} s", J::number_text(seconds))
    } else if seconds < 5400.0 {
        format!("{} min", js_round(seconds / 60.0))
    } else {
        format!("{} h", to_fixed(seconds / 3600.0, 1))
    }
}

/// This computer's own name ("Sphe's MacBook Pro"), else its host name (machine.ts `name`).
pub fn this_machine() -> String {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        if cfg!(target_os = "macos") {
            if let Ok(out) = std::process::Command::new("scutil")
                .args(["--get", "ComputerName"])
                .stderr(std::process::Stdio::null())
                .output()
            {
                let named = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                if out.status.success() && !named.is_empty() {
                    return named.chars().take(80).collect();
                }
            }
        }
        let host = host_name();
        if host.is_empty() {
            "this computer".to_owned()
        } else {
            host.chars().take(80).collect()
        }
    })
    .clone()
}

/// The host name, as `os.hostname()` says it.
pub fn host_name() -> String {
    let mut buffer = [0_u8; 256];
    // SAFETY: gethostname writes at most `buffer.len()` bytes into the buffer it's given.
    let done = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    if done != 0 {
        return String::new();
    }
    let end = buffer
        .iter()
        .position(|one| *one == 0)
        .unwrap_or(buffer.len());
    String::from_utf8_lossy(buffer.get(..end).unwrap_or(&[])).into_owned()
}

/// A server's "here" is this machine by its name; any other is as said.
pub fn machine_words(said: &J) -> String {
    match said.str() {
        Some("here") => this_machine(),
        Some(other) => other.to_owned(),
        None => String::new(),
    }
}

/// A channel's title and id together, `Female Felons (ch-7e708cb98b)`, or the id alone; "none" for none.
pub fn channel_words(key: &J, names: &[(String, String)]) -> String {
    let Some(key) = key.str() else {
        return "none".to_owned();
    };
    match names.iter().find(|(one, _)| one == key) {
        Some((_, title)) => format!("{title} ({key})"),
        None => key.to_owned(),
    }
}

/// The time of day of `ms`, local, as `22:27:58` (events.ts `clock`).
pub fn clock(ms: f64) -> String {
    let seconds = (ms / 1000.0).floor() as libc::time_t;
    // SAFETY: localtime_r fills the `tm` it's given from the time it's given; both live for the call.
    let parts = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&seconds, &mut tm).is_null() {
            return "00:00:00".to_owned();
        }
        (tm.tm_hour, tm.tm_min, tm.tm_sec)
    };
    format!("{:02}:{:02}:{:02}", parts.0, parts.1, parts.2)
}

/// "12.5", "1:02.5" or "1:02:03" as seconds (cli_tool.ts `seconds`); a trailing "s" is let go.
pub fn seconds_of(text: &str) -> Result<f64, String> {
    let body = text.strip_suffix('s').unwrap_or(text);
    let parts: Vec<&str> = body.split(':').collect();
    if parts.len() > 3 || !parts.iter().all(|part| is_decimal(part)) {
        return Err(format!(
            "\"{text}\" isn't a time: 12.5 (seconds), 1:02.5 or 1:02:03"
        ));
    }
    Ok(parts.iter().fold(0.0, |total, part| {
        total * 60.0 + part.parse::<f64>().unwrap_or(0.0)
    }))
}

/// A frame number written `300f` or `f300`.
pub fn frame_number(text: &str) -> Option<f64> {
    let lower = text.to_lowercase();
    let digits = lower
        .strip_suffix('f')
        .or_else(|| lower.strip_prefix('f'))?;
    (!digits.is_empty() && digits.bytes().all(|one| one.is_ascii_digit()))
        .then(|| digits.parse::<f64>().ok())
        .flatten()
}

/// `new Date(ms).toISOString()` without its milliseconds and zone: `2026-12-14T09:30:00`, UTC.
pub fn iso_utc(ms: f64) -> String {
    let seconds = (ms / 1000.0).floor() as i64;
    let days = seconds.div_euclid(86_400);
    let left = seconds.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
        left / 3600,
        left % 3600 / 60,
        left % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_utc_times() {
        assert_eq!(iso_utc(0.0), "1970-01-01T00:00:00");
        assert_eq!(iso_utc(1_796_000_000_000.0), "2026-11-30T00:53:20");
    }

    #[test]
    fn says_times_and_sizes_as_the_typescript_command_does() {
        assert_eq!(ago_at(Some(1000.0), 1000.0 + 59_000.0), "59s");
        assert_eq!(ago_at(Some(1000.0), 1000.0 + 150_000.0), "3m");
        assert_eq!(ago_at(None, 0.0), "");
        assert_eq!(size(999.0), "999 B");
        assert_eq!(size(1_234_000.0), "1.2 MB");
        assert_eq!(size(12_500_000_000.0), "13 GB");
        assert_eq!(duration("1h30m"), Some(5_400_000.0));
        assert_eq!(duration("45"), Some(45_000.0));
        assert_eq!(duration("2 h"), Some(7_200_000.0));
        assert_eq!(duration("soon"), None);
        assert_eq!(duration("5x"), None);
        assert_eq!(lasting(40.0), "40 s");
        assert_eq!(lasting(1020.0), "17 min");
        assert_eq!(lasting(5400.0), "1.5 h");
        assert_eq!(seconds_of("1:02.5").unwrap(), 62.5);
        assert_eq!(frame_number("300f"), Some(300.0));
        assert_eq!(js_number(""), 0.0);
        assert!(js_number("abc").is_nan());
    }

    #[test]
    fn says_a_turn() {
        let turn = crate::obj! { "model" => "opus", "effort" => "high", "budget_usd" => 5.0, "spent_usd" => 0.84 };
        assert_eq!(turn_words(&turn), "opus · high · $0.84 of $5");
    }
}
