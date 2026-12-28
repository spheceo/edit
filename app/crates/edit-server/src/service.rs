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
    let at = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(http_date_seconds(said)?);
    Some(
        at.duration_since(std::time::SystemTime::now())
            .map_or(0, |left| {
                u64::try_from(left.as_millis()).unwrap_or(u64::MAX)
            }),
    )
}

/// An IMF-fixdate ("Sun, 06 Nov 1994 08:49:37 GMT") as seconds since 1970.
fn http_date_seconds(text: &str) -> Option<u64> {
    let mut parts = text.split_whitespace().skip(1);
    let day: u64 = parts.next()?.parse().ok()?;
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|name| Some(*name) == parts.clone().next())?;
    parts.next()?;
    let year: i64 = parts.next()?.parse().ok()?;
    let mut clock = parts.next()?.split(':').map(str::parse::<u64>);
    let (hour, minute, second) = (
        clock.next()?.ok()?,
        clock.next()?.ok()?,
        clock.next()?.ok()?,
    );
    // Days from civil (Howard Hinnant's algorithm).
    let month = i64::try_from(month).ok()? + 1;
    let (y, m) = if month <= 2 {
        (year - 1, month + 9)
    } else {
        (year, month - 3)
    };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + i64::try_from(day).ok()? - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let seconds = days * 86_400 + i64::try_from(hour * 3600 + minute * 60 + second).ok()?;
    u64::try_from(seconds).ok()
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
        assert_eq!(
            http_date_seconds("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(784_111_777)
        );
    }
}
