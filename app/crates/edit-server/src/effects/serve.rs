//! Serving an effect's page, shut in (effects.ts `file`): `GET /api/effects/<KEY>/<project>/<name>/<parts…>`.
//!
//! Every answer carries the page's walls (`policy`): `sandbox allow-scripts` gives it no origin; it may load from its
//! own folder (`own_source`), from data it made itself, and from nowhere else, and ask the network for nothing. The
//! server's guard is the second wall: a page with no origin is a stranger to every route but this one (http/host.rs).
//!
//! What's served, in order, for parts after the effect's name (three at most, eight under `edit-map/`):
//! - `edit-map/…` the folder hasn't: the map (`map.rs`);
//! - `edit-look/<handle>` the folder hasn't: a still Edit just drew, handed back once to the page that drew it;
//! - `edit-fonts/<file>` the folder hasn't: one of Edit's faces;
//! - `edit-fonts/<slug>/<file>` the folder hasn't: one of the project's fonts or the cloud's;
//! - else the file itself, wherever a link in the folder points but never outside it: an `.html` page with Edit's
//!   runtime and faces ahead of its own code, anything else with its ranges.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use parking_lot::Mutex;

use super::{folder, fonts, FACES, FONTS, RUNTIME, WATCH};
use crate::http::error::{bad, not_found, ApiResult};
use crate::App;

/// Where a page fetches the still it just drew from (`edit-look/<handle>` in its own folder).
pub const HANDED: &str = "edit-look";

/// What effects' pages asked of Edit lately.
#[derive(Default)]
pub struct Served {
    /// Files a page asked for that its folder hasn't, by `project/name`: what a page stuck getting ready waits on.
    misses: Mutex<HashMap<String, Vec<(String, u64)>>>,
    /// Stills handed back to the page that drew them, once, by `project/name/handle`.
    handed: Mutex<HashMap<String, Vec<u8>>>,
    /// What a page asked of the network through Edit (its map's tiles, its place, the map's library), by
    /// `project/name`: requests not answered yet, and the last that failed.
    reaching: Mutex<HashMap<String, Reach>>,
    /// Where the pictures of a page being rendered go, by the render's own key (`render::pixels`).
    pixels: Mutex<HashMap<String, Sink>>,
}

/// One page's pictures: how many bytes each has, and who waits for them.
struct Sink {
    size: usize,
    to: std::sync::mpsc::Sender<(u64, axum::body::Bytes)>,
}

#[derive(Default)]
struct Reach {
    pending: HashSet<(String, u64)>,
    failure: Option<(u64, String)>,
    asked_at: u64,
}

impl Served {
    fn missed(&self, project: &str, name: &str, path: &str) {
        let now = crate::files::now_ms();
        let mut misses = self.misses.lock();
        let list = misses.entry(format!("{project}/{name}")).or_default();
        list.retain(|(one, at)| one != path && *at > now.saturating_sub(10 * 60_000));
        list.push((path.to_owned(), now));
        let extra = list.len().saturating_sub(12);
        list.drain(..extra);
    }

    /// The files `project/name`'s page asked for since `since` that its folder hasn't.
    pub fn misses_since(&self, project: &str, name: &str, since: u64) -> Vec<String> {
        self.misses
            .lock()
            .get(&format!("{project}/{name}"))
            .map(|list| {
                list.iter()
                    .filter(|(_, at)| *at >= since)
                    .map(|(path, _)| path.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Pictures of `size` bytes posted to `PIXELS/<key>/<frame>` go to `to`, until `close_pixels`.
    pub(super) fn open_pixels(
        &self,
        key: &str,
        size: usize,
        to: std::sync::mpsc::Sender<(u64, axum::body::Bytes)>,
    ) {
        self.pixels.lock().insert(key.to_owned(), Sink { size, to });
    }

    pub(super) fn close_pixels(&self, key: &str) {
        self.pixels.lock().remove(key);
    }

    /// A still handed to the page that drew it: served once at `edit-look/<handle>`.
    pub fn hand(&self, project: &str, name: &str, handle: &str, png: Vec<u8>) {
        self.handed
            .lock()
            .insert(format!("{project}/{name}/{handle}"), png);
    }

    pub fn take_back(&self, project: &str, name: &str, handle: &str) {
        self.handed
            .lock()
            .remove(&format!("{project}/{name}/{handle}"));
    }

    /// What was wrong with the network for `project/name`'s page since `since`, in a line, or None.
    pub fn network_trouble(
        &self,
        project: &str,
        name: &str,
        since: u64,
        relay_failed_at: Option<(u64, String)>,
    ) -> Option<String> {
        let now = crate::files::now_ms();
        let reaching = self.reaching.lock();
        let reach = reaching.get(&format!("{project}/{name}"));
        let hanging: Vec<&(String, u64)> = reach
            .map(|reach| {
                reach
                    .pending
                    .iter()
                    .filter(|one| now.saturating_sub(one.1) >= 5_000)
                    .collect()
            })
            .unwrap_or_default();
        if !hanging.is_empty() {
            let longest = hanging
                .iter()
                .map(|one| now.saturating_sub(one.1))
                .max()
                .unwrap_or(0)
                / 1000;
            let tiles = hanging
                .iter()
                .all(|one| one.0.starts_with("edit-map/v1/3dtiles/"));
            return Some(format!(
                "{} of its {} unanswered after {longest} s (Edit's relay wasn't answering)",
                hanging.len(),
                if tiles {
                    "map's tiles"
                } else {
                    "requests through Edit"
                }
            ));
        }
        let reach = reach?;
        if let Some((at, said)) = &reach.failure {
            if *at >= since {
                return Some(format!(
                    "its requests through Edit's relay failing ({})",
                    said.trim_end_matches(['.', ' '])
                ));
            }
        }
        match relay_failed_at {
            Some((at, said)) if reach.asked_at >= since && at >= since => Some(format!(
                "Edit's relay unreachable ({})",
                said.trim_end_matches(['.', ' '])
            )),
            _ => None,
        }
    }
}

/// What the page may do, sent with every file of an effect.
pub fn policy(own: &str) -> String {
    [
        "sandbox allow-scripts".to_owned(),
        "default-src 'none'".to_owned(),
        format!("script-src 'unsafe-inline' 'unsafe-eval' {own}"),
        format!("style-src 'unsafe-inline' {own}"),
        format!("img-src {own} data: blob:"),
        format!("font-src {own} data:"),
        format!("media-src {own} data: blob:"),
        // Its own folder only: a map's tiles and library come through Edit under it, its workers start from blobs.
        format!("connect-src {own}"),
        format!("worker-src {own} blob:"),
        "frame-src 'none'".to_owned(),
        "form-action 'none'".to_owned(),
        "base-uri 'none'".to_owned(),
        // Framed by Edit's own viewer and by no other site's page.
        "frame-ancestors 'self'".to_owned(),
    ]
    .join("; ")
}

/// The effect's own folder as the page's browser names it: the host it asked and the folder's path, by either scheme
/// (behind Tailscale's HTTPS the page came by https); on a loopback name with a port, its sibling names too (a map's
/// tiles are spread over t0…t7.localhost). A host a policy can't name (IPv6) is `'self'`.
pub fn own_source(host: &str, address: &str) -> String {
    let (name, port) = match host.rsplit_once(':') {
        Some((name, port))
            if !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            (name, Some(port))
        }
        _ => (host, None),
    };
    let plain = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-')
        && !host.ends_with(':');
    if !plain {
        return "'self'".to_owned();
    }
    let path = format!("{host}{address}");
    let lower = name.to_ascii_lowercase();
    let loopback = lower == "127.0.0.1"
        || lower == "localhost"
        || lower.strip_suffix(".localhost").is_some_and(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        });
    let siblings = match port {
        Some(port) if loopback => format!(" http://*.localhost:{port}{address}"),
        _ => String::new(),
    };
    format!("http://{path} https://{path}{siblings}")
}

/// The page with Edit's runtime and faces ahead of its own code (just after its doctype, if it has one).
pub fn with_runtime(page: &str, more: &str) -> String {
    with_scripts(page, more, "")
}

/// `with_runtime`, and `scripts` between it and the page's own code.
fn with_scripts(page: &str, more: &str, scripts: &str) -> String {
    let ahead = format!(
        "<style>\n{}{}\n</style>\n{RUNTIME}\n{WATCH}{scripts}",
        FACES.as_str(),
        if more.is_empty() {
            String::new()
        } else {
            format!("\n{more}")
        }
    );
    let trimmed = page.trim_start();
    let lead = page.len() - trimmed.len();
    let doctype = trimmed
        .get(..9)
        .filter(|head| head.eq_ignore_ascii_case("<!doctype"))
        .and_then(|_| trimmed.find('>'))
        .map(|end| lead + end + 1);
    match doctype.and_then(|end| Some((page.get(..end)?, page.get(end..)?))) {
        Some((doctype, rest)) => format!("{doctype}\n{ahead}{rest}"),
        None => format!("{ahead}{page}"),
    }
}

fn with_headers(mut response: Response, csp: &str, keep_cache: bool) -> Response {
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(csp) {
        headers.insert(header::CONTENT_SECURITY_POLICY, value);
    }
    if !(keep_cache && headers.contains_key(header::CACHE_CONTROL)) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    // A page with no origin reads a file of its own folder only when the server says a page of no origin may.
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("null"),
    );
    response
}

fn font_type(path: &str) -> &'static str {
    if path.ends_with(".woff2") {
        "font/woff2"
    } else if path.ends_with(".woff") {
        "font/woff"
    } else if path.ends_with(".otf") {
        "font/otf"
    } else {
        "font/ttf"
    }
}

/// A picture its own page hands back (`segments`: the path after `/api/effects/`).
pub async fn picture(
    app: &Arc<App>,
    segments: &[String],
    body: axum::body::Body,
) -> ApiResult<Response> {
    let gone = || not_found("no such render");
    let [key, _, _, kind, render, frame] = segments else {
        return Err(gone());
    };
    let tagged = frame.strip_suffix(".rows");
    let frame: u64 = tagged.unwrap_or(frame).parse().map_err(|_| gone())?;
    if *key != app.effects.key || kind != super::PIXELS {
        return Err(gone());
    }
    let (size, to) = {
        let pixels = app.effects.served.pixels.lock();
        let sink = pixels.get(render).ok_or_else(gone)?;
        (sink.size, sink.to.clone())
    };
    let bytes = axum::body::to_bytes(body, size)
        .await
        .ok()
        .filter(|bytes| {
            if tagged.is_some() {
                bytes.len() < size && bytes.starts_with(b"EGR1")
            } else {
                bytes.len() == size
            }
        })
        .ok_or_else(|| bad("not a whole picture"))?;
    to.send((frame, bytes)).map_err(|_| gone())?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// An effect's file (`segments`: the path after `/api/effects/`, each percent-decoded).
pub async fn file(
    app: &Arc<App>,
    method: &Method,
    headers: &HeaderMap,
    query: &str,
    segments: &[String],
) -> ApiResult<Response> {
    let effects = &app.effects;
    let [key, project, name, parts @ ..] = segments else {
        return Err(not_found("no such effect"));
    };
    if *key != effects.key {
        return Err(not_found("no such effect"));
    }
    crate::routes::load_or_404(app, project).await?;
    let dir = folder(&app.store, project, name).map_err(|_| not_found("no such effect"))?;
    if parts.is_empty() || parts.len() > 8 {
        return Err(not_found("no such file"));
    }
    if parts.iter().any(|part| {
        part.is_empty() || part == "." || part == ".." || part.contains(['/', '\\', '\0'])
    }) {
        return Err(not_found("no such file"));
    }
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let csp = policy(&own_source(host, &effects.address_of(project, name)));
    let joined = parts.join("/");
    let inside: PathBuf = parts.iter().fold(dir.clone(), |path, part| path.join(part));
    let own = inside.exists();
    // The map, as if it were in the folder (a file of the effect's own by that name is never shadowed).
    if parts.first().map(String::as_str) == Some("edit-map") && !own {
        let reach_key = format!("{project}/{name}");
        let asking = (joined.clone(), crate::files::now_ms());
        {
            let mut reaching = effects.served.reaching.lock();
            let reach = reaching.entry(reach_key.clone()).or_default();
            reach.pending.insert(asking.clone());
            reach.asked_at = asking.1;
        }
        let answer = super::map::serve(app, method, headers, query, parts).await;
        let mut reaching = effects.served.reaching.lock();
        let reach = reaching.entry(reach_key).or_default();
        reach.pending.remove(&asking);
        if let Some(answer) = answer {
            if answer.status().is_server_error() {
                let said = if joined.starts_with("edit-map/v1/3dtiles/") {
                    format!("a map tile answered {}", answer.status().as_u16())
                } else {
                    format!("{joined} answered {}", answer.status().as_u16())
                };
                reach.failure = Some((crate::files::now_ms(), said));
            }
            return Ok(with_headers(answer, &csp, true));
        }
    }
    if parts.len() > 3 && parts.first().map(String::as_str) != Some("edit-map") {
        effects.served.missed(project, name, &joined);
        return Err(not_found("no such file"));
    }
    // A still Edit's browser just drew, handed back to the page that drew it, once.
    if let [first, handle] = parts {
        if first == HANDED && !own {
            let bytes = effects
                .served
                .handed
                .lock()
                .remove(&format!("{project}/{name}/{handle}"));
            let bytes = bytes.ok_or_else(|| not_found("no such file"))?;
            let response = ([(header::CONTENT_TYPE, "image/png")], bytes).into_response();
            return Ok(with_headers(response, &csp, false));
        }
        // One of Edit's faces, as if it were in the folder.
        if first == "edit-fonts" && !own {
            if let Some(face) = FONTS.iter().find(|font| font.file == handle.as_str()) {
                if let Some(bytes) = edit_render::text::bundled_font_bytes(face.file) {
                    let response = ([(header::CONTENT_TYPE, "font/ttf")], bytes).into_response();
                    let mut response = with_headers(response, &csp, false);
                    response.headers_mut().insert(
                        header::CACHE_CONTROL,
                        HeaderValue::from_static("max-age=86400"),
                    );
                    return Ok(response);
                }
            }
        }
    }
    // A font of the project's or the cloud's, as if it were in the folder too.
    if let [first, slug, file] = parts {
        if first == "edit-fonts" && !own {
            let all = effects.fonts_for(&app.store, project);
            if let Some(path) = fonts::file_of(&all, slug, file) {
                let kind = font_type(&path.to_string_lossy());
                let mut response = crate::http::files::serve_file(method, headers, path).await;
                response
                    .headers_mut()
                    .insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
                let mut response = with_headers(response, &csp, false);
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("max-age=86400"),
                );
                return Ok(response);
            }
        }
    }
    // A fast effect's page, made from its scene (no page of its own).
    if let [only] = parts {
        if only == super::ENTRY && !own {
            if let Ok(scene) = super::fast_scene(&dir) {
                let response = (
                    [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    with_runtime(&fast_page(&scene), ""),
                )
                    .into_response();
                let mut response = with_headers(response, &csp, false);
                response
                    .headers_mut()
                    .remove(header::ACCESS_CONTROL_ALLOW_ORIGIN);
                return Ok(response);
            }
        }
    }
    // The file itself, wherever a link in the folder points: nothing outside the folder is served.
    let real = std::fs::canonicalize(&inside).ok().filter(|real| {
        std::fs::canonicalize(&dir).is_ok_and(|root| real.starts_with(&root) && *real != root)
    });
    let Some(real) = real.filter(|real| real.is_file()) else {
        effects.served.missed(project, name, &joined);
        return Err(not_found("no such file"));
    };
    if real
        .extension()
        .is_some_and(|extension| extension == "html")
    {
        let page = std::fs::read_to_string(&real).map_err(|_| not_found("no such file"))?;
        let page = if joined == super::ENTRY {
            super::map::with_roof_glow(&dir, &page)
        } else {
            std::borrow::Cow::Borrowed(page.as_str())
        };
        let faces = fonts::faces_of(&effects.fonts_for(&app.store, project));
        let wants = |key: &str| joined == super::ENTRY && query.split('&').any(|one| one == key);
        let prints = if wants(super::render::NAMED) {
            super::render::pixels::SCRIPT.to_owned() + &super::render::prints::script(effects, &dir)
        } else if wants(super::render::MAP_CANVAS) {
            super::render::pixels::SCRIPT.to_owned()
        } else {
            String::new()
        };
        let response = (
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            with_scripts(&page, &faces, &prints),
        )
            .into_response();
        let mut response = with_headers(response, &csp, false);
        // A page as it is now, never a stored one (`with_headers` lets any origin read its files: not this one).
        response
            .headers_mut()
            .remove(header::ACCESS_CONTROL_ALLOW_ORIGIN);
        return Ok(response);
    }
    let response = crate::http::files::serve_file(method, headers, real).await;
    Ok(with_headers(response, &csp, false))
}

/// A JSON-only effect's page (`scene.json`, drawn by Edit's compositor): what the viewer plays live, a title over
/// nothing that says what it is until its render lands.
pub fn fast_page(json: &str) -> String {
    let duration =
        edit_engine::fast_effect::FastEffect::parse(json).map_or(0.0, |effect| effect.duration);
    format!(
        "<!doctype html>\n<html><body style=\"margin:0;background:transparent\"><script>window.duration = {duration};\nwindow.ready = Promise.resolve();\nwindow.seek = () => {{}};</script></body></html>\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_name_the_folder_by_both_schemes() {
        assert_eq!(
            own_source("127.0.0.1:7700", "/api/effects/k/p/n/"),
            "http://127.0.0.1:7700/api/effects/k/p/n/ https://127.0.0.1:7700/api/effects/k/p/n/ http://*.localhost:7700/api/effects/k/p/n/"
        );
        assert_eq!(
            own_source("mac.tail.ts.net", "/x/"),
            "http://mac.tail.ts.net/x/ https://mac.tail.ts.net/x/"
        );
        assert_eq!(own_source("[::1]:7700", "/x/"), "'self'");
        assert!(policy("'self'").starts_with("sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline' 'unsafe-eval' 'self'"));
    }

    #[test]
    fn the_runtime_goes_after_a_doctype() {
        let page = with_runtime("  <!DOCTYPE html><p>hi</p>", "");
        assert!(page.starts_with("  <!DOCTYPE html>\n<style>\n@font-face"));
        assert!(page.ends_with("<p>hi</p>"));
        let bare = with_runtime("<p>hi</p>", "more");
        assert!(bare.starts_with("<style>\n@font-face"));
        assert!(bare.contains("\nmore\n</style>\n<script>"));
    }
}
