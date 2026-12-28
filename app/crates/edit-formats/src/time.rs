//! Playback positions and elapsed job times are shown in the CLI and in Edit.
//! Floor positions to the second on the timeline. Logs can name the nearest second.

pub fn hms(seconds: u64) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub fn clock(seconds: f64) -> String {
    hms(seconds.max(0.0).floor() as u64)
}
pub fn clock_ms(ms: f64) -> String {
    clock(ms / 1000.0)
}
pub fn rounded_clock(seconds: f64) -> String {
    hms(seconds.max(0.0).round() as u64)
}

/// Trace tables need a compact spelling. Reports use the long units.
pub fn short(ms: f64) -> String {
    trace(ms, ["ms", "s", "m", "h"], "")
}
pub fn said(ms: f64) -> String {
    trace(ms, [" ms", " s", " min", " h"], " ")
}

fn trace(ms: f64, [millis, secs, mins, hours]: [&str; 4], gap: &str) -> String {
    if ms < 1000.0 {
        return format!("{}{millis}", ms.round());
    }
    let seconds = ms / 1000.0;
    if seconds < 60.0 {
        return format!("{seconds:.1}{secs}");
    }
    let whole = seconds.round() as u64;
    if whole < 3600 {
        return format!("{}{mins}{gap}{:02}{secs}", whole / 60, whole % 60);
    }
    format!("{}{hours}{gap}{:02}{mins}", whole / 3600, whole / 60 % 60)
}

/// Diagnostic logs keep long durations in minutes and seconds.
pub fn elapsed(seconds: f64) -> String {
    if seconds < 1.0 {
        format!("{:.0} ms", seconds * 1000.0)
    } else if seconds < 60.0 {
        format!("{seconds:.1} s")
    } else {
        let whole = seconds.round() as u64;
        format!("{} min {:02} s", whole / 60, whole % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn playback_and_log_positions_can_straddle_an_hour() {
        assert_eq!(clock_ms(3_599_999.0), "59:59");
        assert_eq!(clock(3599.999), "59:59");
        assert_eq!(rounded_clock(3599.999), "1:00:00");
        assert_eq!(clock(-0.9), "0:00");
        assert_eq!(clock_ms(3_661_000.0), "1:01:01");
        assert_eq!(elapsed(3661.), "61 min 01 s");
        assert_eq!(short(3_661_000.), "1h01m");
        assert_eq!(said(3_661_000.), "1 h 01 min");
        assert_eq!(short(65000.), "1m05s");
        assert_eq!(said(65000.), "1 min 05 s");
        assert_eq!(short(850.), "850ms");
        assert_eq!(said(1550.), "1.6 s");
    }
}
