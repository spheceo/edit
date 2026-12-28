//! Formatting the same date in cloud records, cards and HTTP responses.
//! The CLI shares the calendar arithmetic and log timestamp reader.
#[path = "../../calendar.rs"]
mod calendar;
pub(crate) use calendar::{civil_from_days, days_from_civil, log_millis};

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
pub(crate) fn month_name(month: i64) -> &'static str {
    usize::try_from(month.saturating_sub(1))
        .ok()
        .and_then(|index| MONTHS.get(index))
        .copied()
        .unwrap_or("?")
}
pub(crate) fn month_number(name: &str) -> Option<i64> {
    let index = MONTHS.iter().position(|m| m.eq_ignore_ascii_case(name))?;
    i64::try_from(index + 1).ok()
}

/// A moment as an ISO 8601 UTC time, to the millisecond.
pub fn iso(ms: u64) -> String {
    let days = ms / 86_400_000;
    let rest = ms % 86_400_000;
    let (year, month, day) = civil_from_days(i64::try_from(days).unwrap_or(0));
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rest / 3_600_000,
        rest / 60_000 % 60,
        rest / 1000 % 60,
        rest % 1000
    )
}
