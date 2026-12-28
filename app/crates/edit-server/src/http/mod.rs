//! The HTTP side (apps/server/src/http/): the guard every request passes
//! (host, origin, token), the routes, the web UI for every other path,
//! compression, and a panic answered as a 500 instead of a dropped
//! connection.

pub mod assets;
pub mod body;
pub mod error;
pub mod files;
pub mod host;
pub(crate) mod immutable;
pub use edit_formats::uri;

use std::any::Any;
use std::sync::Arc;

use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{middleware, Json, Router};
use serde_json::json;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::compression::predicate::{And, Predicate, SizeAbove};
use tower_http::compression::CompressionLayer;

use crate::App;

/// A handler's server and URL parameters. Keep the router's existing guard and
/// axum's path decoding and rejections identical across all workspaces.
pub struct Target<T = String>(pub Arc<App>, pub T);

impl<T: serde::de::DeserializeOwned + Send + 'static> axum::extract::FromRequestParts<Arc<App>>
    for Target<T>
{
    type Rejection = axum::extract::rejection::PathRejection;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        app: &Arc<App>,
    ) -> Result<Self, Self::Rejection> {
        let axum::extract::Path(params) =
            axum::extract::Path::<T>::from_request_parts(parts, app).await?;
        Ok(Self(Arc::clone(app), params))
    }
}

pub type Reply = error::ApiResult<Response>;

/// Smaller than this isn't worth a header's bytes (http/compress.ts `SMALLEST`).
const SMALLEST: u16 = 1024;

/// What's compressed (http/compress.ts): a whole 200 of text, JSON, script,
/// WASM, SVG or a manifest; never a range, and never a stream that has to
/// go out as it's written.
#[derive(Clone, Copy)]
pub(crate) struct Compressible;

impl Predicate for Compressible {
    fn should_compress<B>(&self, response: &axum::http::Response<B>) -> bool
    where
        B: axum::body::HttpBody,
    {
        if response.status() != StatusCode::OK
            || response.headers().contains_key(header::CONTENT_RANGE)
        {
            return false;
        }
        let kind = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        compressible(kind)
    }
}

fn compressible(kind: &str) -> bool {
    let base = kind
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if base == "text/event-stream" || base == "application/x-ndjson" {
        return false;
    }
    base.starts_with("text/")
        || base == "application/json"
        || base == "application/javascript"
        || base == "application/wasm"
        || base == "image/svg+xml"
        || base == "application/manifest+json"
}

/// What every answer goes out through.
pub(crate) fn compression() -> CompressionLayer<And<Compressible, SizeAbove>> {
    CompressionLayer::new().compress_when(Compressible.and(SizeAbove::new(SMALLEST)))
}

/// A route that panicked (guard.ts `panicResponse`).
fn panicked(payload: Box<dyn Any + Send + 'static>) -> Response {
    let said = payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| {
            payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_owned())
        })
        .unwrap_or_else(|| "a panic".to_owned());
    crate::diag::error!("crash", "this request crashed: {said}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": format!("this request crashed ({said}); this is a bug in Edit") })),
    )
        .into_response()
}

/// Every route, the UI behind them, and the guard in front.
pub fn router(app: Arc<App>) -> Router {
    crate::routes::routes()
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&app),
            crate::folder_access::before_route,
        ))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&app),
            crate::routes::project_guard,
        ))
        // Only the local client may choose another device. Never chain tunnels.
        .merge(crate::routes::devices::routes())
        .fallback(assets::fallback)
        .layer(compression())
        .layer(CatchPanicLayer::custom(panicked))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&app),
            host::guard,
        ))
        .with_state(app)
}
