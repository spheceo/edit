//! JSON bodies read as the Bun server reads them (http/router.ts `readJson`,
//! routes.ts `body`/`field`), which itself words them as axum's `Json`
//! extractor and serde did: 415 without a JSON content type, 413 past the
//! limit, 400 when it doesn't parse, 422 when a field is the wrong kind.
//! Each field stays its raw text until it's asked for, so a project in a body
//! is read straight into a `Project` (its `-0`s too) without a detour
//! through `Value`.

use std::collections::HashMap;

use axum::body::Bytes;
use axum::extract::Request;
use axum::http::{header, HeaderMap, StatusCode};
use serde_json::value::RawValue;
use serde_json::Value;

use crate::http::error::{ApiError, ApiResult};

/// The most a JSON body may be (router.ts `DEFAULT_BODY_LIMIT`, axum's default).
pub const BODY_LIMIT: usize = 2 << 20;

const SHAPE: &str = "Failed to deserialize the JSON body into the target type: ";

/// A JSON body that isn't the shape a route wants (axum's 422).
pub fn bad_shape(why: impl std::fmt::Display) -> ApiError {
    ApiError::plain(StatusCode::UNPROCESSABLE_ENTITY, format!("{SHAPE}{why}"))
}

/// A JSON object's fields, each as its text.
#[derive(Default)]
pub struct Body {
    fields: HashMap<String, Box<RawValue>>,
}

/// What serde says it expected of a JSON kind.
#[derive(Clone, Copy)]
enum Expected {
    String,
    Boolean,
    U32,
    U64,
}

impl Expected {
    fn said(self) -> &'static str {
        match self {
            Self::String => "a string",
            Self::Boolean => "a boolean",
            Self::U32 => "u32",
            Self::U64 => "u64",
        }
    }
}

/// How serde names a JSON value's kind in its errors.
pub fn kind_of(value: &Value) -> String {
    match value {
        Value::Number(n) if n.is_u64() => format!("integer `{n}`"),
        Value::Number(n) if n.is_f64() => format!("floating point `{n}`"),
        _ => crate::fields::unexpected(value),
    }
}

fn too_big() -> ApiError {
    ApiError::plain(
        StatusCode::PAYLOAD_TOO_LARGE,
        "Failed to buffer the request body: length limit exceeded",
    )
}

/// Enforce the supplied limit for both declared lengths and streamed bodies.
/// The route owns its file size policy.
pub(crate) async fn bounded(request: Request, limit: usize) -> ApiResult<Bytes> {
    let length = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if length.is_some_and(|n| n > limit) {
        return Err(too_big());
    }
    axum::body::to_bytes(request.into_body(), limit)
        .await
        .map_err(|_| too_big())
}

pub(crate) fn media_type(headers: &HeaderMap) -> &str {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
}
pub(crate) fn require_json(headers: &HeaderMap) -> ApiResult<()> {
    let mime = media_type(headers).to_lowercase();
    if mime == "application/json" || (mime.starts_with("application/") && mime.ends_with("+json")) {
        return Ok(());
    }
    Err(ApiError::plain(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "Expected request with `Content-Type: application/json`",
    ))
}

pub(crate) fn parse_json(bytes: &[u8]) -> ApiResult<Value> {
    if bytes.len() > BODY_LIMIT {
        return Err(too_big());
    }
    serde_json::from_slice(bytes).map_err(|error| {
        ApiError::plain(
            StatusCode::BAD_REQUEST,
            format!("Failed to parse the request body as JSON: {error}"),
        )
    })
}

async fn json_payload(request: Request) -> ApiResult<Bytes> {
    require_json(request.headers())?;
    bounded(request, BODY_LIMIT).await
}

pub(crate) async fn read_json(request: Request) -> ApiResult<Value> {
    parse_json(&json_payload(request).await?)
}

/// For second-pass typed deserialization that needs the original number text.
pub(crate) async fn json_bytes(request: Request) -> ApiResult<Bytes> {
    let bytes = json_payload(request).await?;
    parse_json(&bytes)?;
    Ok(bytes)
}

/// Required object bodies use the same content type, size and error handling
/// everywhere. Handlers with access checks before reading can still use read.
impl<S: Send + Sync> axum::extract::FromRequest<S> for Body {
    type Rejection = ApiError;
    async fn from_request(request: Request, _: &S) -> ApiResult<Self> {
        Self::read(request).await
    }
}
impl Body {
    /// For routes where an absent or malformed body means no options.
    pub(crate) async fn lenient(request: Request) -> Self {
        Self::read(request).await.unwrap_or_default()
    }
    /// Only for fields where a wrong type and a missing value mean the same thing.
    pub(crate) fn maybe<T: serde::de::DeserializeOwned>(&self, name: &str) -> Option<T> {
        serde_json::from_str(self.raw(name)?.get()).ok()
    }
    /// The request's body as a JSON object.
    pub async fn read(request: Request) -> ApiResult<Self> {
        Self::parse(&json_payload(request).await?)
    }

    /// `Option<Json<T>>`: no content type is no body (the defaults); one is read as `Json`.
    pub async fn optional(request: Request) -> ApiResult<Self> {
        if !request.headers().contains_key(header::CONTENT_TYPE) {
            return Ok(Self::default());
        }
        Self::read(request).await
    }

    /// A body's bytes as a JSON object.
    pub fn parse(bytes: &[u8]) -> ApiResult<Self> {
        match serde_json::from_slice::<HashMap<String, Box<RawValue>>>(bytes) {
            Ok(fields) => Ok(Self { fields }),
            Err(error) => match serde_json::from_slice::<Value>(bytes) {
                // JSON, but not an object.
                Ok(value) => Err(bad_shape(format!(
                    "invalid type: {}, expected a struct",
                    kind_of(&value)
                ))),
                Err(_) => Err(ApiError::plain(
                    StatusCode::BAD_REQUEST,
                    format!("Failed to parse the request body as JSON: {error}"),
                )),
            },
        }
    }

    /// A field's text, when it's there (`null` included).
    pub fn raw(&self, name: &str) -> Option<&RawValue> {
        self.fields.get(name).map(AsRef::as_ref)
    }

    pub fn has(&self, name: &str) -> bool {
        self.fields.contains_key(name)
    }

    /// A field as a JSON value (`None`: absent).
    pub fn value(&self, name: &str) -> ApiResult<Option<Value>> {
        self.raw(name)
            .map(|raw| {
                serde_json::from_str(raw.get())
                    .map_err(|error| bad_shape(format!("{name}: {error}")))
            })
            .transpose()
    }

    /// A field checked as routes.ts `field` checks it: absent or null is `None` unless `required`.
    fn field(&self, name: &str, kind: Expected, required: bool) -> ApiResult<Option<Value>> {
        let value = self.value(name)?;
        let expected = kind.said();
        let value = match value {
            None if required => return Err(bad_shape(format!("missing field `{name}`"))),
            Some(Value::Null) if required => {
                return Err(bad_shape(format!(
                    "{name}: invalid type: null, expected {expected}"
                )))
            }
            None | Some(Value::Null) => return Ok(None),
            Some(value) => value,
        };
        let wrong = || {
            bad_shape(format!(
                "{name}: invalid type: {}, expected {expected}",
                kind_of(&value)
            ))
        };
        match kind {
            Expected::String if !value.is_string() => Err(wrong()),
            Expected::Boolean if !value.is_boolean() => Err(wrong()),
            Expected::U32 | Expected::U64 => {
                let Value::Number(number) = &value else {
                    return Err(wrong());
                };
                if number.is_f64() {
                    return Err(wrong());
                }
                let fits = match kind {
                    Expected::U32 => number.as_u64().is_some_and(|n| n <= u64::from(u32::MAX)),
                    _ => number.as_u64().is_some(),
                };
                if !fits {
                    return Err(bad_shape(format!(
                        "{name}: invalid value: {}, expected {expected}",
                        kind_of(&value)
                    )));
                }
                Ok(Some(value))
            }
            _ => Ok(Some(value)),
        }
    }

    pub fn string(&self, name: &str) -> ApiResult<Option<String>> {
        Ok(self
            .field(name, Expected::String, false)?
            .and_then(|value| value.as_str().map(str::to_owned)))
    }

    pub fn required_string(&self, name: &str) -> ApiResult<String> {
        Ok(self
            .field(name, Expected::String, true)?
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_default())
    }

    pub fn boolean(&self, name: &str) -> ApiResult<Option<bool>> {
        Ok(self
            .field(name, Expected::Boolean, false)?
            .and_then(|value| value.as_bool()))
    }

    pub fn u32(&self, name: &str) -> ApiResult<Option<u32>> {
        Ok(self
            .field(name, Expected::U32, false)?
            .and_then(|value| value.as_u64())
            .and_then(|value| u32::try_from(value).ok()))
    }

    pub fn u64(&self, name: &str) -> ApiResult<Option<u64>> {
        Ok(self
            .field(name, Expected::U64, false)?
            .and_then(|value| value.as_u64()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn all_readers_agree_on_media_type_size_and_malformed_json() {
        let body = |text: &'static str| {
            Request::builder()
                .header(
                    header::CONTENT_TYPE,
                    "Application/vnd.edit+Json; charset=utf-8",
                )
                .body(axum::body::Body::from(text))
                .unwrap()
        };
        use axum::extract::FromRequest as _;
        for (input, status) in [
            ("{", StatusCode::BAD_REQUEST),
            ("[]", StatusCode::UNPROCESSABLE_ENTITY),
        ] {
            assert_eq!(
                Body::from_request(body(input), &())
                    .await
                    .err()
                    .unwrap()
                    .status,
                status
            );
            assert!(!Body::lenient(body(input)).await.has("x"));
        }
        let data = Body::from_request(body(r#"{"x":null,"name":3,"valid":true}"#), &())
            .await
            .unwrap();
        assert_eq!(data.maybe::<Value>("x"), Some(Value::Null));
        assert_eq!(data.maybe::<String>("name"), None);
        assert_eq!(data.maybe("valid"), Some(true));
        assert!(data.string("name").is_err());
        assert_eq!(json_bytes(body("-0")).await.unwrap(), "-0");
        assert_eq!(read_json(body("true")).await.unwrap(), Value::Bool(true));
        assert_eq!(
            read_json(body("{")).await.unwrap_err().status,
            StatusCode::BAD_REQUEST
        );
        let missing = Request::new(axum::body::Body::empty());
        assert_eq!(
            read_json(missing).await.unwrap_err().status,
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );
        assert_eq!(bounded(body("123"), 3).await.unwrap(), "123");
        assert_eq!(
            bounded(body("1234"), 3).await.unwrap_err().status,
            StatusCode::PAYLOAD_TOO_LARGE
        );
        let mut declared = body("1");
        declared
            .headers_mut()
            .insert(header::CONTENT_LENGTH, "4".parse().unwrap());
        assert_eq!(
            bounded(declared, 3).await.unwrap_err().status,
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }

    #[test]
    fn fields_are_refused_as_serde_words_them() {
        let body = Body::parse(br#"{"name":3,"fps":-1,"n":1.5,"ok":true,"none":null}"#).unwrap();
        assert_eq!(
            body.string("name").unwrap_err().message,
            format!("{SHAPE}name: invalid type: integer `3`, expected a string")
        );
        assert_eq!(
            body.u32("fps").unwrap_err().message,
            format!("{SHAPE}fps: invalid value: integer `-1`, expected u32")
        );
        assert_eq!(
            body.u64("n").unwrap_err().message,
            format!("{SHAPE}n: invalid type: floating point `1.5`, expected u64")
        );
        assert_eq!(body.boolean("ok").unwrap(), Some(true));
        assert_eq!(body.string("none").unwrap(), None);
        assert_eq!(
            body.required_string("missing").unwrap_err().message,
            format!("{SHAPE}missing field `missing`")
        );
        assert_eq!(
            Body::parse(b"[1]").err().unwrap().status,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            Body::parse(b"{").err().unwrap().status,
            StatusCode::BAD_REQUEST
        );
    }
}
