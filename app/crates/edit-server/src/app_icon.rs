//! Edit's icon: one of four styles picked in Settings (Sphe, Dec 16), kept on this computer in `<home>/icon.json`,
//! not the account. The page shows it as its favicon and logo (apps/web/src/lib/appIcon.ts); the Mac's window puts it
//! in the Dock while Edit runs (the long poll's `icon`, window.rs; crates/edit-window/src/dock_icon.rs); on Linux it's
//! the desktop entry's (launcher.rs). The pictures are scripts/icons.ts's.
//!
//!   GET /api/icon   {style}
//!   PUT /api/icon   {style} → {style}: picked, and shown everywhere at once

use crate::fields::Fields as _;
use std::path::Path;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::http::body::Body;
use crate::http::error::{bad, ApiResult};
use crate::App;

/// The styles, as Settings lists them; the first is Edit's own.
pub const STYLES: [&str; 4] = ["default", "dark", "light", "colour-light"];
pub const DEFAULT: &str = STYLES[0];

/// `name` as one of the styles, if it is one.
pub fn style(name: &str) -> Option<&'static str> {
    STYLES.iter().copied().find(|one| *one == name)
}

/// The style picked on this computer (Default until one is).
pub fn read(home: &Path) -> &'static str {
    std::fs::read(home.join("icon.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| value.string("style").and_then(style))
        .unwrap_or(DEFAULT)
}

pub fn write(home: &Path, style: &str) -> Result<(), String> {
    let path = home.join("icon.json");
    std::fs::create_dir_all(home)
        .and_then(|()| std::fs::write(&path, format!("{}\n", json!({ "style": style }))))
        .map_err(|error| format!("{}: {error}", path.display()))
}

pub fn routes() -> Router<Arc<App>> {
    Router::new().route("/api/icon", get(current).put(pick))
}

async fn current(State(app): State<Arc<App>>) -> Response {
    Json(json!({ "style": read(app.store.home()) })).into_response()
}

async fn pick(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let asked = body.string("style")?.unwrap_or_default();
    let style = style(&asked).ok_or_else(|| bad(format!("no icon style {asked:?}")))?;
    write(app.store.home(), style).map_err(bad)?;
    app.platform.window.set_icon(style);
    crate::launcher::show_icon(style);
    Ok(Json(json!({ "style": style })).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_style_is_kept_and_anything_else_reads_as_default() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(read(home.path()), DEFAULT);
        write(home.path(), "colour-light").unwrap();
        assert_eq!(read(home.path()), "colour-light");
        std::fs::write(home.path().join("icon.json"), "{\"style\":\"neon\"}").unwrap();
        assert_eq!(read(home.path()), DEFAULT);
        assert_eq!(style("dark"), Some("dark"));
        assert_eq!(style("Dark"), None);
    }
}
