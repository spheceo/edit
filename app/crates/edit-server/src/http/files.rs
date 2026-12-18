//! A file from disk as the Bun server's `http/files.ts` answers it (tower-http's
//! ServeFile before it): its type by extension, its length, Last-Modified (a
//! matching If-Modified-Since is a 304), one byte range (206; one past the end
//! is a 416, as are several ranges, which would be a multipart answer), and
//! HEAD. The browser's video element seeks with these ranges.
//!
//! Beyond files.ts: a weak ETag from the file's size and time, and a matching
//! If-None-Match is a 304 too (it wins over If-Modified-Since, as RFC 9110
//! says). The body is read a piece at a time on the blocking pool, never the
//! whole file at once: a 20 GB original streams in 256 KiB reads.

use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use axum::body::{Body, Bytes};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::http::assets::mime_of;

/// How much of the file one read takes.
const PIECE: u64 = 256 * 1024;

/// Types the UI's own files don't have but media do (mime_guess's first guesses, files.ts `MEDIA_TYPES`).
fn media_type(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "m4a" => "audio/m4a",
        "mov" => "video/quicktime",
        "m4v" => "video/x-m4v",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "mts" => "model/vnd.mts",
        "mxf" => "application/mxf",
        "aac" => "audio/aac",
        "flac" => "audio/flac",
        "aif" | "aiff" => "audio/aiff",
        "ogg" => "audio/ogg",
        "opus" => "audio/opus",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "bin" => "application/octet-stream",
        _ => return None,
    })
}

/// A file's content type by its extension.
pub fn type_of(path: &str) -> &'static str {
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    media_type(&ext).unwrap_or_else(|| mime_of(path))
}

/// What a `Range` header asks of a file of `size` bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Range {
    /// Not a byte range: the whole file.
    Whole,
    /// Bytes `start..=end`.
    Part(u64, u64),
    Unsatisfiable,
}

/// One `bytes=` range within `size`, inclusive (files.ts `parseRange`).
pub fn parse_range(value: &str, size: u64) -> Range {
    let trimmed = value.trim_start();
    let Some(unit) = trimmed
        .get(..5)
        .filter(|unit| unit.eq_ignore_ascii_case("bytes"))
    else {
        return Range::Whole;
    };
    let rest = trimmed.get(unit.len()..).unwrap_or("").trim_start();
    let Some(spec) = rest.strip_prefix('=') else {
        return Range::Whole;
    };
    let spec = spec.trim();
    if spec.is_empty() {
        return Range::Whole;
    }
    let parts: Vec<&str> = spec.split(',').map(str::trim).collect();
    let [one] = parts.as_slice() else {
        return Range::Unsatisfiable;
    };
    let Some((first, last)) = one.split_once('-') else {
        return Range::Unsatisfiable;
    };
    let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(first) || !digits(last) || (first.is_empty() && last.is_empty()) {
        return Range::Unsatisfiable;
    }
    // Digits too many for a u64 are past any file's end.
    let number = |text: &str| text.parse::<u64>().unwrap_or(u64::MAX);
    let (start, end) = if first.is_empty() {
        let suffix = number(last);
        if suffix == 0 {
            return Range::Unsatisfiable;
        }
        (size.saturating_sub(suffix), size.saturating_sub(1))
    } else {
        let start = number(first);
        let end = if last.is_empty() {
            size.saturating_sub(1)
        } else {
            number(last).min(size.saturating_sub(1))
        };
        (start, end)
    };
    if size == 0 || start >= size || start > end {
        return Range::Unsatisfiable;
    }
    Range::Part(start, end)
}

/// An HTTP date (IMF-fixdate): `Sun, 06 Nov 1994 08:49:37 GMT`.
pub fn http_date(secs: u64) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let days = secs / 86_400;
    let rest = secs % 86_400;
    let (year, month, day) = civil(i64::try_from(days).unwrap_or(0));
    let weekday = DAYS
        .get(usize::try_from(days % 7).unwrap_or(0))
        .copied()
        .unwrap_or("Thu");
    let month = MONTHS
        .get(usize::try_from(month - 1).unwrap_or(0))
        .copied()
        .unwrap_or("Jan");
    format!(
        "{weekday}, {day:02} {month} {year} {:02}:{:02}:{:02} GMT",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// Days since 1970 as (year, month 1–12, day 1–31) (Howard Hinnant's `civil_from_days`).
pub fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// A moment (ms since 1970) as JavaScript's `toISOString` writes it: `2026-12-14T09:05:03.120Z`.
pub fn iso_time(ms: u64) -> String {
    let secs = ms / 1000;
    let (year, month, day) = civil(i64::try_from(secs / 86_400).unwrap_or(0));
    let rest = secs % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60,
        ms % 1000
    )
}

/// Days since 1970 of a civil date (`days_from_civil`).
fn days_from(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// An HTTP date's seconds since 1970 (IMF-fixdate, as browsers send it); `None` for anything else.
pub fn parse_http_date(text: &str) -> Option<u64> {
    let mut words = text.split_whitespace();
    let _weekday = words.next()?;
    let day: i64 = words.next()?.parse().ok()?;
    let month = words.next()?;
    let year: i64 = words.next()?.parse().ok()?;
    let time = words.next()?;
    if words.next()? != "GMT" {
        return None;
    }
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|name| name.eq_ignore_ascii_case(month))?;
    let mut clock = time.split(':').map(str::parse::<i64>);
    let (hour, minute, second) = (
        clock.next()?.ok()?,
        clock.next()?.ok()?,
        clock.next()?.ok()?,
    );
    if !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let days = days_from(year, i64::try_from(month).ok()? + 1, day);
    u64::try_from(days * 86_400 + hour * 3600 + minute * 60 + second).ok()
}

/// What a file is now, for its answer.
struct Found {
    size: u64,
    /// Whole seconds (Last-Modified's precision).
    modified: u64,
}

fn header_str(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// The weak validator a file's answer carries: its size and time.
fn etag_of(found: &Found) -> String {
    format!("W/\"{:x}-{:x}\"", found.size, found.modified)
}

/// Whether an If-None-Match names `etag` (weakly: `W/` doesn't matter) or is `*`.
fn none_match(given: &str, etag: &str) -> bool {
    let bare = |tag: &str| tag.trim().trim_start_matches("W/").to_owned();
    given.trim() == "*" || given.split(',').any(|tag| bare(tag) == bare(etag))
}

/// Serves `path` for a request of `method` with `headers` (files.ts `serveFile`): 404 when it isn't a file.
pub async fn serve_file(method: &Method, headers: &HeaderMap, path: PathBuf) -> Response {
    let meta = match crate::drives::metadata(&path).await {
        Ok(meta) if meta.is_file() => meta,
        Err(why) if why.kind() == std::io::ErrorKind::TimedOut => {
            return (StatusCode::SERVICE_UNAVAILABLE, why.to_string()).into_response();
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let found = Found {
        size: meta.len(),
        modified: meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_secs()),
    };
    let last_modified = http_date(found.modified);
    let etag = etag_of(&found);
    let mut out = HeaderMap::new();
    let mut set = |name: header::HeaderName, value: &str| {
        if let Ok(value) = HeaderValue::from_str(value) {
            out.insert(name, value);
        }
    };
    set(header::LAST_MODIFIED, &last_modified);
    set(header::ETAG, &etag);
    // A validator the page holds that's still this file's: nothing to send again.
    let unchanged = match header_str(headers, header::IF_NONE_MATCH) {
        Some(given) => none_match(given, &etag),
        None => header_str(headers, header::IF_MODIFIED_SINCE)
            .and_then(parse_http_date)
            .is_some_and(|since| found.modified <= since),
    };
    if unchanged {
        let mut response = StatusCode::NOT_MODIFIED.into_response();
        *response.headers_mut() = out;
        return response;
    }
    set(header::CONTENT_TYPE, type_of(&path.to_string_lossy()));
    set(header::ACCEPT_RANGES, "bytes");
    let head = method == Method::HEAD;
    let range = header_str(headers, header::RANGE)
        .map_or(Range::Whole, |value| parse_range(value, found.size));
    let (status, start, length) = match range {
        Range::Unsatisfiable => {
            set(header::CONTENT_RANGE, &format!("bytes */{}", found.size));
            let mut response = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            *response.headers_mut() = out;
            return response;
        }
        Range::Part(start, end) => {
            set(
                header::CONTENT_RANGE,
                &format!("bytes {start}-{end}/{}", found.size),
            );
            (StatusCode::PARTIAL_CONTENT, start, end - start + 1)
        }
        Range::Whole => (StatusCode::OK, 0, found.size),
    };
    set(header::CONTENT_LENGTH, &length.to_string());
    let body = if head || length == 0 {
        Body::empty()
    } else {
        // Open external files before sending headers so a silent drive can
        // answer this request with a retryable status.
        let opened = if crate::drives::drive_of(&path).is_some() {
            match crate::drives::file(&path, move |path| {
                let mut file = std::fs::File::open(path)?;
                file.seek(SeekFrom::Start(start))?;
                Ok(file)
            })
            .await
            {
                Ok(file) => Some(file),
                Err(why) => {
                    return (StatusCode::SERVICE_UNAVAILABLE, why.to_string()).into_response()
                }
            }
        } else {
            None
        };
        stream(path, start, length, opened)
    };
    let mut response = Response::new(body);
    *response.status_mut() = status;
    *response.headers_mut() = out;
    response
}

/// `length` bytes of `path` from `start`, read a piece at a time off the async workers.
fn stream(path: PathBuf, start: u64, length: u64, opened: Option<std::fs::File>) -> Body {
    struct Reading {
        file: Option<std::fs::File>,
        path: PathBuf,
        at: u64,
        left: u64,
    }
    let state = Reading {
        file: opened,
        path,
        at: start,
        left: length,
    };
    let pieces = futures_util::stream::unfold(state, |mut state| async move {
        if state.left == 0 {
            return None;
        }
        let wanted = state.left.min(PIECE);
        let read = tokio::task::spawn_blocking(move || {
            let read = (|| {
                let file = match state.file.as_mut() {
                    Some(file) => file,
                    None => {
                        let mut file = std::fs::File::open(&state.path)?;
                        file.seek(SeekFrom::Start(state.at))?;
                        state.file.insert(file)
                    }
                };
                let mut piece = vec![0_u8; usize::try_from(wanted).unwrap_or(0)];
                let mut filled = 0;
                while filled < piece.len() {
                    let Some(rest) = piece.get_mut(filled..) else {
                        break;
                    };
                    match file.read(rest)? {
                        0 => break,
                        got => filled += got,
                    }
                }
                if filled == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "the file got shorter while it was sent",
                    ));
                }
                piece.truncate(filled);
                Ok(piece)
            })();
            (state, read)
        })
        .await;
        match read {
            Ok((mut state, Ok(piece))) => {
                let got = u64::try_from(piece.len()).unwrap_or(0);
                state.at += got;
                state.left = state.left.saturating_sub(got);
                Some((Ok::<Bytes, std::io::Error>(Bytes::from(piece)), state))
            }
            // The connection's body ends with the error: the client sees a short read, never wrong bytes.
            Ok((mut state, Err(error))) => {
                state.left = 0;
                Some((Err(error), state))
            }
            Err(_) => None,
        }
    });
    // Fused: the compression layer polls once more after the end, and `unfold` panics when it is, which dropped
    // the connection before the compressor's last bytes (CesiumJS came short to Chrome, so no map drew, Dec 18).
    Body::from_stream(futures_util::StreamExt::fuse(pieces))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_read_as_files_ts_reads_them() {
        assert_eq!(parse_range("bytes=0-99", 1000), Range::Part(0, 99));
        assert_eq!(parse_range("bytes=900-", 1000), Range::Part(900, 999));
        assert_eq!(parse_range("bytes=-100", 1000), Range::Part(900, 999));
        assert_eq!(parse_range("bytes=-5000", 1000), Range::Part(0, 999));
        assert_eq!(parse_range("bytes=990-5000", 1000), Range::Part(990, 999));
        assert_eq!(parse_range(" Bytes = 1-2", 1000), Range::Part(1, 2));
        assert_eq!(parse_range("bytes=1000-", 1000), Range::Unsatisfiable);
        assert_eq!(parse_range("bytes=5-4", 1000), Range::Unsatisfiable);
        assert_eq!(parse_range("bytes=-0", 1000), Range::Unsatisfiable);
        assert_eq!(parse_range("bytes=-", 1000), Range::Unsatisfiable);
        assert_eq!(parse_range("bytes=0-1,5-6", 1000), Range::Unsatisfiable);
        assert_eq!(parse_range("bytes=a-b", 1000), Range::Unsatisfiable);
        assert_eq!(parse_range("items=0-1", 1000), Range::Whole);
        assert_eq!(parse_range("bytes=0-", 0), Range::Unsatisfiable);
    }

    #[tokio::test]
    async fn a_compressed_file_arrives_whole() {
        use std::io::Read as _;
        use tower::ServiceExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.js");
        let text: String = (0..300_000).map(|n| format!("v{n};")).collect();
        std::fs::write(&path, &text).unwrap();
        let router = axum::Router::new()
            .route(
                "/big.js",
                axum::routing::get(move |method: Method, headers: HeaderMap| {
                    let path = path.clone();
                    async move { serve_file(&method, &headers, path).await }
                }),
            )
            .layer(super::super::compression());
        let request = axum::http::Request::get("/big.js")
            .header(header::ACCEPT_ENCODING, "gzip")
            .body(Body::empty())
            .unwrap();
        let response = router.oneshot(request).await.unwrap();
        assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");
        let body = http_body_util::BodyExt::collect(response.into_body())
            .await
            .expect("the body ends cleanly")
            .to_bytes();
        let mut out = String::new();
        flate2::read::GzDecoder::new(&body[..])
            .read_to_string(&mut out)
            .unwrap();
        assert_eq!(out.len(), text.len());
        assert!(out == text);
    }

    #[test]
    fn http_dates_go_both_ways() {
        assert_eq!(http_date(784_111_777), "Sun, 06 Nov 1994 08:49:37 GMT");
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(784_111_777)
        );
        assert_eq!(http_date(0), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(parse_http_date("yesterday"), None);
        let now = 1_797_000_123;
        assert_eq!(parse_http_date(&http_date(now)), Some(now));
        assert_eq!(iso_time(784_111_777_120), "1994-11-06T08:49:37.120Z");
    }

    #[test]
    fn media_types_come_before_the_uis() {
        assert_eq!(type_of("/a/b/clip.MOV"), "video/quicktime");
        assert_eq!(type_of("/a/b/clip.mp4"), "video/mp4");
        assert_eq!(type_of("/a/b/notes"), "application/octet-stream");
        assert!(none_match("W/\"1-2\"", "W/\"1-2\""));
        assert!(none_match("\"x\", W/\"1-2\"", "W/\"1-2\""));
        assert!(!none_match("\"1-3\"", "W/\"1-2\""));
    }
}
