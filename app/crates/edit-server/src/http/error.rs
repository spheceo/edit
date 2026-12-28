//! How routes answer failures (apps/server/src/http/errors.ts): `{"error":
//! "<why>"}` with a status, or plain text where axum's own refusals were
//! plain text (the host check, body and query rejections).

use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
    /// Answer with the message as plain text instead of `{"error": …}`.
    pub plain: bool,
}

/// Script jobs and agent tools return the same explanation without an HTTP status.
impl From<ApiError> for String {
    fn from(error: ApiError) -> Self {
        error.message
    }
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            plain: false,
        }
    }

    pub(crate) fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, message)
    }

    pub(crate) fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, message)
    }

    pub(crate) fn gateway(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, message)
    }

    pub(crate) fn unavailable(message: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, message)
    }

    pub(crate) fn locked(message: impl Into<String>) -> Self {
        Self::new(StatusCode::LOCKED, message)
    }

    pub fn plain(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            plain: true,
        }
    }
}

impl crate::team_docs::Failure {
    pub(crate) fn for_page<D: crate::team_docs::Doc>(self) -> ApiError {
        match self {
            Self::Invalid(message) => bad(message),
            Self::Missing(message) => not_found(message),
            Self::Conflict(_) => ApiError::conflict(format!(
                "Someone else changed this {} at the same moment: try again.",
                D::PROJECT_TYPE
            )),
            other => ApiError::gateway(other.message()),
        }
    }
}

/// 400 with the reason.
pub fn bad(message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, message)
}

/// Forward a rejected argument to HTTP with the same reason as the tools.
pub(crate) fn bad_if(invalid: bool, message: &'static str) -> ApiResult<()> {
    crate::reject_if(invalid, message).map_err(bad)
}

/// 404 with the reason.
pub fn not_found(message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, message)
}

/// 500 with the reason.
pub fn failed(message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
}

/// axum's `Query` rejection, as the Bun server words it: plain text, 400.
pub fn bad_query(why: &str) -> ApiError {
    ApiError::plain(
        StatusCode::BAD_REQUEST,
        format!("Failed to deserialize query string: {why}"),
    )
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        if self.plain {
            return text(self.status, self.message);
        }
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

/// Plain text, as axum answers a `String`.
pub fn text(status: StatusCode, body: impl Into<String>) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        body.into(),
    )
        .into_response()
}

/// A route's answer or its failure.
pub type ApiResult<T> = Result<T, ApiError>;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejected_arguments_keep_the_json_bad_request_response() {
        bad_if(false, "missing value").unwrap();
        let error = bad_if(true, "missing value").unwrap_err();
        assert_eq!(error.message, "missing value");
        assert_eq!(error.status, StatusCode::BAD_REQUEST);
        assert!(!error.plain);
    }
}
