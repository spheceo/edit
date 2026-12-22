//! Signing in (accounts.ts routes; accounts.rs does the work).
//!
//!   GET  /api/account            the status: who's signed in, what they may use, a sign-in under way, renewal trouble
//!   POST /api/account/sign-in    {url}: the accounts site's sign-in page, opened in this computer's browser too, or
//!                                for a page on the owner's tailnet to go to itself
//!   POST /api/account/device     the status with a device code to type at the accounts site (502 {error} when it
//!                                couldn't start): for an Edit used from another device, or headless
//!   POST /api/account/sign-out   the status, signed out
//!   POST /api/account/check      the status once the accounts site has been looked at now (the page asks when the
//!                                browser sees the network come back; a look under way is waited for, never doubled)
//!   GET  /callback               the loopback redirect (RFC 8252): the accounts site sends the browser here.
//!                                Over the tailnet, on to Edit, which says how it went

use std::sync::Arc;

use axum::extract::{RawQuery, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;

use crate::App;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/account", get(status))
        .route("/api/account/sign-in", post(sign_in))
        .route("/api/account/device", post(device))
        .route("/api/account/sign-out", post(sign_out))
        .route("/api/account/check", post(check))
        .route("/callback", get(callback))
}

async fn status(State(app): State<Arc<App>>) -> Response {
    Json(app.accounts.status_json()).into_response()
}

/// Any body is ignored.
async fn sign_in(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let from = headers
        .get(header::ORIGIN)
        .and_then(|origin| origin.to_str().ok())
        .filter(|origin| crate::accounts::tailnet_page(origin));
    let url = app.accounts.begin(app.port(), from);
    if from.is_none() {
        app.accounts.open_browser(&url);
    }
    Json(json!({ "url": url })).into_response()
}

async fn device(State(app): State<Arc<App>>) -> Response {
    if let Err(error) = app.accounts.begin_device("remote").await {
        return (StatusCode::BAD_GATEWAY, Json(json!({ "error": error }))).into_response();
    }
    Json(app.accounts.status_json()).into_response()
}

async fn sign_out(State(app): State<Arc<App>>) -> Response {
    app.accounts.sign_out().await;
    Json(app.accounts.status_json()).into_response()
}

/// Any body is ignored. A home in the temporary folders looks too: someone asked.
async fn check(State(app): State<Arc<App>>) -> Response {
    app.accounts.check_available().await;
    Json(app.accounts.status_json()).into_response()
}

async fn callback(
    State(app): State<Arc<App>>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let (ok, said) = app.accounts.finish(query.as_deref().unwrap_or("")).await;
    let away = headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .is_some_and(|host| crate::accounts::tailnet_page(&format!("https://{host}")));
    if away {
        return ([(header::CACHE_CONTROL, "no-store")], Redirect::to("/")).into_response();
    }
    let window_open = focus_after_sign_in(&app.platform.window, ok);
    let message = if ok {
        let email = app.accounts.email().unwrap_or_else(|| "you".to_owned());
        let next = if window_open {
            "Back to Edit…"
        } else {
            "You can go back to Edit."
        };
        format!("Signed in as {email}. {next}")
    } else {
        said
    };
    let title = if ok {
        "Signed in to Edit"
    } else {
        "Couldn't sign in"
    };
    let page = crate::accounts::callback_page(ok, title, &message, window_open);
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    (
        status,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        page,
    )
        .into_response()
}

// Dec 18: successful browser sign-in stopped bringing the native window forward.
fn focus_after_sign_in(window: &crate::window::Window, ok: bool) -> bool {
    let open = ok && window.attached();
    if ok {
        window.focus();
    }
    open
}

#[cfg(test)]
#[tokio::test]
async fn sign_in_focuses_an_attached_window_and_leaves_the_browser_open_headless() {
    use crate::window::{Asking, Window};
    let headless = Window::default();
    assert!(!focus_after_sign_in(&headless, true));

    let window = Window::default();
    window.set_hold(std::time::Duration::ZERO);
    window.next(Asking::default(), "build").await;
    assert!(!focus_after_sign_in(&window, false));
    assert!(!window.next(Asking::default(), "build").await.focus);
    assert!(focus_after_sign_in(&window, true));
    assert!(window.next(Asking::default(), "build").await.focus);
}
