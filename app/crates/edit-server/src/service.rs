//! A call to a service Edit relies on (the accounts site, Edit's relay, R2),
//! and the four ways it can fail (effect/service.ts): it couldn't be reached,
//! it didn't answer in time, it answered with a refusal, or its answer wasn't
//! what it always sends. Each has a kind: temporary (asked again by itself),
//! later (a person can change it: a sign-in, a quota, a permission), or
//! permanent. Error texts never carry a URL: a presigned one is a secret.

use std::time::Duration;

use reqwest::header::HeaderMap;
use reqwest::{Method, StatusCode};

/// What a failure is, as what follows it reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Temporary,
    Later,
    Permanent,
}

/// Statuses worth asking again for: the service busy, down for a moment, or slow.
const TEMPORARY_STATUS: [u16; 12] = [408, 425, 429, 500, 502, 503, 504, 520, 521, 522, 523, 524];
/// Statuses a person can change: a sign-in, a payment or quota, a permission.
const LATER_STATUS: [u16; 3] = [401, 402, 403];

/// The kind of a status a service answered with.
pub fn kind_of_status(status: u16) -> Kind {
    if TEMPORARY_STATUS.contains(&status) {
        Kind::Temporary
    } else if LATER_STATUS.contains(&status) {
        Kind::Later
    } else {
        Kind::Permanent
    }
}

/// Why a call to a service failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServiceError {
    /// It couldn't be reached (offline, refused the connection, closed it).
    Unreachable { service: String, message: String },
    /// It didn't answer within its time.
    TimedOut {
        service: String,
        after_ms: u64,
        message: String,
    },
    /// It answered, but not with what was asked for.
    Refused {
        service: String,
        status: u16,
        retry_after_ms: Option<u64>,
        message: String,
    },
    /// It answered, but not with what it says it sends.
    Invalid { service: String, message: String },
    /// A file changed under a transfer, or R2 stored another size: doing it again can fix it.
    Mismatch { message: String },
}

impl ServiceError {
    pub fn message(&self) -> &str {
        match self {
            Self::Unreachable { message, .. }
            | Self::TimedOut { message, .. }
            | Self::Refused { message, .. }
            | Self::Invalid { message, .. }
            | Self::Mismatch { message } => message,
        }
    }

    pub fn kind(&self) -> Kind {
        match self {
            Self::Unreachable { .. } | Self::TimedOut { .. } | Self::Mismatch { .. } => {
                Kind::Temporary
            }
            Self::Refused { status, .. } => kind_of_status(*status),
            Self::Invalid { .. } => Kind::Permanent,
        }
    }

    pub fn temporary(&self) -> bool {
        self.kind() == Kind::Temporary
    }

    /// The status the service refused with, if it did.
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Refused { status, .. } => Some(*status),
            _ => None,
        }
    }

    /// How long the service asked to be left before it's asked again.
    pub fn retry_after_ms(&self) -> Option<u64> {
        match self {
            Self::Refused { retry_after_ms, .. } => *retry_after_ms,
            _ => None,
        }
    }

    pub fn invalid(service: &str, message: impl Into<String>) -> Self {
        Self::Invalid {
            service: service.to_owned(),
            message: message.into(),
        }
    }
}

impl From<ServiceError> for String {
    fn from(error: ServiceError) -> Self {
        error.message().to_owned()
    }
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for ServiceError {}

/// An answer, read whole.
#[derive(Clone, Debug)]
pub struct Answer {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Answer {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    pub fn retry_after_ms(&self) -> Option<u64> {
        retry_after_of(&self.headers)
    }
}

/// "Retry-After: 60" (seconds) or an HTTP date, in ms; `None` when there's none.
pub fn retry_after_of(headers: &HeaderMap) -> Option<u64> {
    let said = headers.get("retry-after")?.to_str().ok()?.trim();
    if said.is_empty() {
        return None;
    }
    if let Ok(seconds) = said.parse::<f64>() {
        // Whole ms, never negative or past what a wait can be.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        return (seconds.is_finite() && seconds >= 0.0).then_some((seconds * 1000.0) as u64);
    }
    let at = std::time::SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(
        crate::http::files::parse_http_date(said)?,
    ))?;
    Some(
        at.duration_since(std::time::SystemTime::now())
            .map_or(0, |left| {
                u64::try_from(left.as_millis()).unwrap_or(u64::MAX)
            }),
    )
}

/// A reqwest error in words, with its causes, never its URL.
pub fn words(error: &reqwest::Error) -> String {
    use std::error::Error as _;
    let mut said = error.to_string();
    // reqwest names the URL in its own words ("error sending request for url (…)"): said without it.
    if let Some(at) = said.find(" for url (") {
        said.truncate(at);
    }
    let mut source = error.source();
    while let Some(cause) = source {
        let cause_words = cause.to_string();
        if !said.contains(&cause_words) {
            said.push_str(": ");
            said.push_str(&cause_words);
        }
        source = cause.source();
    }
    crate::diag::scrub(&said)
}

/// Reject every non-2xx response, including an unfollowed redirect. Each
/// service supplies the action to take. Never print a signed request URL.
pub(crate) fn check_status(
    answer: &reqwest::Response,
    refused: impl FnOnce(u16) -> String,
) -> Result<(), String> {
    let status = answer.status();
    if status.is_success() {
        Ok(())
    } else {
        Err(refused(status.as_u16()))
    }
}

/// Fail before buffering an oversized download, even if the server omits its size.
/// The caller keeps its own status, timeout, decoding and user-facing size limit.
pub(crate) async fn read_at_most(
    mut response: reqwest::Response,
    limit: usize,
    too_large: &str,
) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        return Err(too_large.to_owned());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(request_error)? {
        if chunk.len() > limit - bytes.len() {
            return Err(too_large.to_owned());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Strip signed URLs before any formatting, including for third-party services.
pub(crate) fn request_error(error: reqwest::Error) -> String {
    words(&error.without_url())
}

/// One request to `service` at `url`, its answer read whole within `timeout`.
pub async fn request(
    client: &reqwest::Client,
    service: &str,
    method: Method,
    url: &str,
    headers: HeaderMap,
    body: Option<Vec<u8>>,
    timeout: Duration,
) -> Result<Answer, ServiceError> {
    let mut asked = client.request(method, url).headers(headers);
    if let Some(body) = body {
        asked = asked.body(body);
    }
    let unreachable = |error: &reqwest::Error| ServiceError::Unreachable {
        service: service.to_owned(),
        message: format!("could not reach {service}: {}", words(error)),
    };
    let timed_out = || ServiceError::TimedOut {
        service: service.to_owned(),
        after_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
        message: format!(
            "{service} didn't answer within {} s",
            (timeout.as_millis() + 500) / 1000
        ),
    };
    let work = async {
        let response = asked.send().await.map_err(|error| unreachable(&error))?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let body = response
            .bytes()
            .await
            .map_err(|error| unreachable(&error))?
            .to_vec();
        Ok(Answer {
            status,
            headers,
            body,
        })
    };
    match tokio::time::timeout(timeout, work).await {
        Ok(answer) => answer,
        Err(_) => Err(timed_out()),
    }
}

/// `answer`, or `Refused` when its status isn't `accepted`, saying `said` (the body's start by default).
pub fn ok(service: &str, answer: Answer, accepted: &[u16]) -> Result<Answer, ServiceError> {
    if accepted.contains(&answer.status) {
        return Ok(answer);
    }
    let start: String = answer.text().trim().chars().take(300).collect();
    Err(ServiceError::Refused {
        service: service.to_owned(),
        status: answer.status,
        retry_after_ms: answer.retry_after_ms(),
        message: format!("{service} answered {}: {start}", answer.status),
    })
}

/// A status code's number.
pub fn code(status: StatusCode) -> u16 {
    status.as_u16()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn downloads_stop_at_the_limit_with_or_without_a_known_length() {
        let limit = "too big";
        let known = |s: &'static str| reqwest::Response::from(axum::http::Response::new(s));
        assert_eq!(read_at_most(known("abc"), 3, limit).await.unwrap(), b"abc");
        assert_eq!(
            read_at_most(known("abc"), 2, limit).await.unwrap_err(),
            limit
        );
        assert!(read_at_most(known(""), 0, limit).await.unwrap().is_empty());

        let stream = |chunks: Vec<std::io::Result<&'static str>>| {
            let body = reqwest::Body::wrap_stream(futures_util::stream::iter(chunks));
            reqwest::Response::from(axum::http::Response::new(body))
        };
        let chunks = stream(vec![Ok("a"), Ok("bc")]);
        assert_eq!(chunks.content_length(), None);
        assert_eq!(read_at_most(chunks, 3, limit).await.unwrap(), b"abc");
        let error = || Err(std::io::Error::other("transfer interrupted"));
        let large = stream(vec![Ok("ab"), Ok("cd"), error()]);
        assert_eq!(read_at_most(large, 3, limit).await.unwrap_err(), limit);
        let short = stream(vec![Ok("a"), error()]);
        assert!(read_at_most(short, 3, limit)
            .await
            .unwrap_err()
            .contains("transfer interrupted"));
    }

    #[tokio::test]
    async fn failed_requests_never_quote_the_signed_address() {
        let error = reqwest::Client::new()
            .get("unknown://example.test/private-file?code=secret-value")
            .send()
            .await
            .unwrap_err();
        let message = request_error(error);
        assert!(!message.is_empty());
        assert!(!message.contains("private-file"));
        assert!(!message.contains("secret-value"));
    }

    #[test]
    fn a_redirect_is_not_a_successful_download() {
        for status in [200, 201, 204, 206, 302, 403, 429, 503] {
            let response = axum::http::Response::builder()
                .status(status)
                .body("")
                .unwrap();
            let result = check_status(&response.into(), |code| format!("HTTP {code}"));
            if status < 300 {
                assert!(result.is_ok());
            } else {
                assert_eq!(result.unwrap_err(), format!("HTTP {status}"));
            }
        }
    }

    #[test]
    fn statuses_have_kinds() {
        assert_eq!(kind_of_status(503), Kind::Temporary);
        assert_eq!(kind_of_status(401), Kind::Later);
        assert_eq!(kind_of_status(404), Kind::Permanent);
    }

    #[test]
    fn retry_after_reads_seconds_and_dates() {
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", "2".parse().unwrap());
        assert_eq!(retry_after_of(&headers), Some(2000));
        headers.insert(
            "retry-after",
            "Sun, 06 Nov 1994 08:49:37 GMT".parse().unwrap(),
        );
        assert_eq!(retry_after_of(&headers), Some(0));
        headers.insert(
            "retry-after",
            "Fri, 10 Dec 9223372036854775807 00:00:00 GMT"
                .parse()
                .unwrap(),
        );
        assert_eq!(retry_after_of(&headers), None);
        assert_eq!(
            crate::http::files::parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(784_111_777)
        );
    }
}
