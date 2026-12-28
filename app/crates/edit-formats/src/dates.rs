//! The server and the standalone CLI read the same local log stamps. Use
//! Howard Hinnant's Gregorian calendar algorithms for signed days from the Unix epoch.
//! Date components are one-based. Callers validate dates before accepting outside input.

pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// A local stamp begins with 2026-10-22 21:23:05.123 and a space.
/// The log supplies its own offset, in minutes east of UTC.
pub fn log_millis(line: &str, tz: i64) -> Option<i64> {
    let stamp = line.get(..24)?;
    let bytes = stamp.as_bytes();
    let shape = "dddd-dd-dd dd:dd:dd.ddd ";
    if !shape.bytes().zip(bytes).all(|(want, got)| {
        if want == b'd' {
            got.is_ascii_digit()
        } else {
            want == *got
        }
    }) {
        return None;
    }
    let part = |from: usize, to: usize| {
        stamp
            .get(from..to)
            .and_then(|text| text.parse::<i64>().ok())
    };
    let days = days_from_civil(part(0, 4)?, part(5, 7)?, part(8, 10)?);
    let ms = (((days * 24 + part(11, 13)?) * 60 + part(14, 16)?) * 60 + part(17, 19)?) * 1000
        + part(20, 23)?;
    ms.checked_sub(tz.checked_mul(60_000)?)
}
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
pub fn month_name(month: i64) -> &'static str {
    usize::try_from(month.saturating_sub(1))
        .ok()
        .and_then(|index| MONTHS.get(index))
        .copied()
        .unwrap_or("?")
}
pub fn month_number(name: &str) -> Option<i64> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_gregorian_cycle_straddling_the_epoch_round_trips() {
        let mut days = days_from_civil(1800, 1, 1);
        for y in 1800..2200 {
            let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
            for month in 1..=12 {
                let end = match month {
                    2 if leap => 29,
                    2 => 28,
                    4 | 6 | 9 | 11 => 30,
                    _ => 31,
                };
                for day in 1..=end {
                    assert_eq!(civil_from_days(days), (y, month, day));
                    assert_eq!(days_from_civil(y, month, day), days);
                    days += 1;
                }
            }
        }
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
    }
    #[test]
    fn logs_use_the_writing_machines_offset_on_either_side_of_midnight() {
        assert_eq!(log_millis("1970-01-01 01:00:00.001 hi", 60), Some(1));
        assert_eq!(log_millis("1969-12-31 22:59:59.999 hi", -60), Some(-1));
        assert_eq!(log_millis("1970-01-01 01:00:00.000 hi", i64::MAX), None);
        assert_eq!(log_millis("1970-01-01 01:00:00.0000", 0), None);
        assert_eq!(log_millis("1970-01-01 01:00:00.00é", 0), None);
    }
}
