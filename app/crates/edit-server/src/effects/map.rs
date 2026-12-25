//! Maps in coded effects (effect_map.ts). An effect page that wants the real world loads `edit-map/map.js` as if it
//! were in its own folder, and gets Google's Photorealistic 3D Tiles in CesiumJS with the camera wholly its own:
//!
//! ```text
//! edit-map/map.js            the helper (effect_map.html): EditMap.open(), find(), look(), fly(), screen(), draw()
//! edit-map/cesium/…          CesiumJS's build, fetched once from jsDelivr and kept in `<cache>/cesium-<version>/`
//! edit-map/v1/3dtiles/…      the tiles, through the relay with this Edit's sign-in (map_tiles.rs), kept in
//!                            `<cache>/map-tiles/` as long as Google allows
//! edit-map/place?q=…         where a place is and its building's outline (Google through the relay, asked once)
//! ```
//!
//! All of it under the effect's own folder, so the page's walls stay as they are: it reaches the network only
//! through Edit, and the key never leaves the relay.
//! Existing map pages with the original canvas roof glow use the shared coverage blur at serve time.
//! The exact drawing block is recognized so other Canvas2D shadows keep their old rendering path.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::App;

/// The CesiumJS V1's map page uses too.
pub const CESIUM: &str = "1.146.0";

fn cdn() -> String {
    format!("https://cdn.jsdelivr.net/npm/cesium@{CESIUM}/Build/Cesium/")
}

const HELPER_PAGE: &str = include_str!("effect_map.html");
const GLOW_PAGE: &str = include_str!("map_glow.html");
const CANVAS_GLOW_PAGE: &str = include_str!("map_roof_glow.html");

const LEGACY_ROOF_GLOW: &str = r#"  over.save();
  over.globalAlpha = opacity;
  over.shadowColor = "rgba(255, 30, 30, 1)";
  over.shadowBlur = 90 * H / 1080;
  over.lineJoin = "round";
  over.lineWidth = 10 * H / 1080;
  over.strokeStyle = "rgba(255, 50, 50, 0.16)";
  over.fillStyle = "rgba(255, 30, 30, 0.16)";
  over.beginPath(); top.forEach((p, k) => (k ? over.lineTo(p.x, p.y) : over.moveTo(p.x, p.y))); over.closePath();
  over.fill(); over.fill(); over.stroke();
  over.restore();"#;

fn uses_legacy_roof_glow(dir: &Path, page: &str) -> bool {
    page.len() <= 2 << 20
        && page.contains("edit-map/map.js")
        && page.contains(LEGACY_ROOF_GLOW)
        && !dir.join("edit-map/map.js").exists()
}

pub(super) fn with_roof_glow<'a>(dir: &Path, page: &'a str) -> Cow<'a, str> {
    if uses_legacy_roof_glow(dir, page) {
        return page
            .replace(
                LEGACY_ROOF_GLOW,
                "  EditMap.drawRoofGlow(over, top, opacity, H);",
            )
            .into();
    }
    page.into()
}

/// Render inputs for maps using Edit's canvas glow. Include the helper in their render key.
pub(super) fn roof_glow_key(dir: &Path) -> Option<&'static str> {
    static KEY: LazyLock<String> = LazyLock::new(|| super::fingerprint(&[CANVAS_GLOW_PAGE]));
    let page = dir.join(super::ENTRY);
    if std::fs::metadata(&page).ok()?.len() > 2 << 20 {
        return None;
    }
    let page = std::fs::read_to_string(page).ok()?;
    uses_legacy_roof_glow(dir, &page).then(|| KEY.as_str())
}

/// A page's code without its `<script>` tags.
fn script_of(page: &str) -> &str {
    let page = page.trim_start();
    let page = page.strip_prefix("<script>").unwrap_or(page).trim_start();
    let page = page.trim_end();
    page.strip_suffix("</script>").unwrap_or(page).trim_end()
}

/// A building's roofs lit red (map_glow.html), taken in where the helper says ROOF_GLOW.
pub static ROOF_GLOW: LazyLock<String> = LazyLock::new(|| script_of(GLOW_PAGE).to_owned());

/// The helper's code, its `<script>` tags off.
pub static HELPER: LazyLock<String> = LazyLock::new(|| {
    script_of(HELPER_PAGE)
        .replacen("/*ROOF_GLOW*/", &ROOF_GLOW, 1)
        .replacen("/*CANVAS_ROOF_GLOW*/", script_of(CANVAS_GLOW_PAGE), 1)
});

fn type_of(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "wasm" => "application/wasm",
        "css" => "text/css; charset=utf-8",
        "png" => "image/png",
        "jpg" => "image/jpeg",
        "svg" => "image/svg+xml",
        "ktx2" => "image/ktx2",
        _ => "application/octet-stream",
    }
}

fn answer(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

/// Cesium's files being fetched now, so two pages asking at once fetch each once.
static FETCHING: LazyLock<parking_lot::Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Default::default);

/// One of Cesium's build files on disk, fetched from jsDelivr the first time.
async fn cesium_file(cache: &Path, path: &str) -> Result<Option<PathBuf>, String> {
    let dir = cache.join(format!("cesium-{CESIUM}"));
    if path
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Ok(None);
    }
    let local = dir.join(path);
    if local.exists() {
        return Ok(Some(local));
    }
    let gate = Arc::clone(FETCHING.lock().entry(local.clone()).or_default());
    let _held = gate.lock().await;
    if !local.exists() {
        let fetched = async {
            let got = reqwest::Client::new()
                .get(format!("{}{path}", cdn()))
                .timeout(Duration::from_secs(60))
                .send()
                .await
                .map_err(|error| error.to_string())?;
            if got.status().as_u16() == 404 {
                return Ok(());
            }
            if !got.status().is_success() {
                return Err(format!(
                    "jsDelivr answered {} for {path}",
                    got.status().as_u16()
                ));
            }
            let bytes = got.bytes().await.map_err(|error| error.to_string())?;
            let local = local.clone();
            tokio::task::spawn_blocking(move || {
                if let Some(parent) = local.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                crate::files::write_atomic(&local, &bytes)
            })
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())
        }
        .await;
        FETCHING.lock().remove(&local);
        fetched?;
    }
    Ok(local.exists().then_some(local))
}

/// A file under an effect's `edit-map/` (its parts after it), or None when it's none of the map's. The caller adds
/// the effect's own headers.
pub async fn serve(
    app: &Arc<App>,
    method: &Method,
    headers: &HeaderMap,
    query: &str,
    parts: &[String],
) -> Option<Response> {
    let (first, rest) = parts.split_first()?;
    if first != "edit-map" || rest.is_empty() {
        return None;
    }
    let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
    match rest.as_slice() {
        ["map.js"] => Some(
            (
                [
                    (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
                    (header::CACHE_CONTROL, "no-store"),
                ],
                HELPER.clone(),
            )
                .into_response(),
        ),
        ["cesium", path @ ..] if !path.is_empty() => {
            let path = path.join("/");
            let local = match cesium_file(&app.store.cache_dir(), &path).await {
                Ok(local) => local,
                Err(error) => {
                    crate::diag::warn("effects", &format!("map library {path}: {error}"));
                    return Some(answer(
                        StatusCode::BAD_GATEWAY,
                        json!({ "error": format!("couldn't fetch the map library ({error})") }),
                    ));
                }
            };
            let Some(local) = local else {
                return Some(answer(
                    StatusCode::NOT_FOUND,
                    json!({ "error": "no such file" }),
                ));
            };
            let kind = type_of(&path);
            let mut response = crate::http::files::serve_file(method, headers, local).await;
            response
                .headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
            // A pinned version's files never change.
            response.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("max-age=31536000, immutable"),
            );
            Some(response)
        }
        // Whether tiles are waiting on Google's quota (map_tiles.rs), for a page that gets none.
        ["held"] => Some(answer(
            StatusCode::OK,
            json!({ "ms": app.relay.tiles.held().map_or(0, |left| left.as_millis() as u64) }),
        )),
        ["v1", "3dtiles", ..] => {
            let path = format!("/{}", rest.join("/"));
            Some(
                crate::map_tiles::forward_tiles(
                    &app.relay,
                    headers,
                    &path,
                    query,
                    Some(crate::map_tiles::folder_of(&app.store.cache_dir())),
                )
                .await,
            )
        }
        ["place"] => {
            let asked = crate::http::host::query_param(query, "q").unwrap_or_default();
            let asked = asked.trim();
            if asked.is_empty() {
                return Some(answer(
                    StatusCode::BAD_REQUEST,
                    json!({ "error": "say which place: edit-map/place?q=<an address or a name>" }),
                ));
            }
            Some(match find_place(app, asked).await {
                Ok(found) => answer(StatusCode::OK, found),
                // The network's (the relay unreachable or slow) is a 502, as a tile's is.
                Err(said) => {
                    let status = if said.starts_with(crate::relay::UNREACHABLE) {
                        StatusCode::BAD_GATEWAY
                    } else {
                        StatusCode::UNPROCESSABLE_ENTITY
                    };
                    answer(status, json!({ "error": said }))
                }
            })
        }
        _ => None,
    }
}

/// A map lookup asked before (each one a billed Google call), else asked now: kept by what was asked in
/// `<cache>/map-lookups-v1.json`. Only answers are kept: a failure or no building is asked again.
async fn looked_up<F, Fut>(app: &App, key: &str, ask: F) -> Result<Option<Value>, String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>, String>>,
{
    let path = app.store.cache_dir().join("map-lookups-v1.json");
    let read = || -> serde_json::Map<String, Value> {
        std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    };
    if let Some(kept) = read().get(key) {
        return Ok(Some(kept.clone()));
    }
    let Some(answer) = ask().await? else {
        return Ok(None);
    };
    let mut now = read();
    now.insert(key.to_owned(), answer.clone());
    let _ = crate::files::write_atomic(&path, Value::Object(now).to_string().as_bytes());
    Ok(Some(answer))
}

/// A number as JavaScript writes it.
fn display(value: f64) -> String {
    format!("{value}")
}

/// A place for the map search's query: unreserved bytes as they are, spaces as +, the rest %XX.
pub fn urlencode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(char::from(byte));
        } else if byte == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

async fn relay_json(app: &App, route: &str) -> Result<Value, String> {
    let answer = app
        .relay
        .ask(Method::GET, route, None, Duration::from_secs(30), None)
        .await
        .map_err(|error| error.message().to_owned())?;
    serde_json::from_slice(&answer.body)
        .map_err(|error| format!("unexpected answer from the map search: {error}"))
}

/// Where a place is, from Google's geocoding through the relay: lat, lon and its full address.
async fn geocode(app: &App, place: &str) -> Result<Option<Value>, String> {
    let found = relay_json(app, &format!("/v1/geocode?address={}", urlencode(place))).await?;
    let status = found.get("status").and_then(Value::as_str);
    if status == Some("ZERO_RESULTS") {
        return Err(format!(
            "couldn't find \"{place}\" on the map; try a fuller address"
        ));
    }
    if status != Some("OK") {
        let said = ["error_message", "error", "status"]
            .iter()
            .find_map(|key| found.get(*key).and_then(Value::as_str))
            .unwrap_or("no answer");
        return Err(format!("the map search failed: {said}"));
    }
    let first = found.pointer("/results/0").cloned().unwrap_or(Value::Null);
    let lat = first
        .pointer("/geometry/location/lat")
        .and_then(Value::as_f64)
        .ok_or("no latitude")?;
    let lng = first
        .pointer("/geometry/location/lng")
        .and_then(Value::as_f64)
        .ok_or("no longitude")?;
    let address = first
        .get("formatted_address")
        .and_then(Value::as_str)
        .unwrap_or(place);
    Ok(Some(json!([lat, lng, address])))
}

/// The first building's outer ring in a destinations answer: the place itself if it is a building, else the building
/// that holds it.
pub fn outline_in(found: &Value) -> Option<Vec<[f64; 2]>> {
    let destination = found.get("destinations")?.as_array()?.first()?;
    let mut places = vec![destination.get("primary").cloned().unwrap_or(Value::Null)];
    if let Some(containing) = destination
        .get("containingPlaces")
        .and_then(Value::as_array)
    {
        places.extend(containing.iter().cloned());
    }
    for place in places {
        if place.get("structureType").and_then(Value::as_str) != Some("BUILDING") {
            continue;
        }
        let polygon = place.get("displayPolygon").cloned().unwrap_or(Value::Null);
        let coordinates = polygon.get("coordinates");
        let ring = match polygon.get("type").and_then(Value::as_str) {
            Some("Polygon") => coordinates.and_then(|all| all.get(0)),
            Some("MultiPolygon") => coordinates
                .and_then(|all| all.get(0))
                .and_then(|first| first.get(0)),
            _ => continue,
        };
        let Some(ring) = ring.and_then(Value::as_array) else {
            continue;
        };
        let points: Vec<[f64; 2]> = ring
            .iter()
            .filter_map(|point| Some([point.get(0)?.as_f64()?, point.get(1)?.as_f64()?]))
            .collect();
        if points.len() >= 4 {
            return Some(points);
        }
    }
    None
}

/// A place for a coded effect's map: where it is, its address and its building's outline (null when Google has
/// none), each asked of Google once and kept. "lat, lon" is taken as it is.
pub async fn find_place(app: &App, place: &str) -> Result<Value, String> {
    let given: Option<(f64, f64)> = place.split_once(',').and_then(|(lat, lon)| {
        let number = |text: &str| {
            let text = text.trim();
            let digits = text.strip_prefix('-').unwrap_or(text);
            (!digits.is_empty()
                && digits
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b'.'))
            .then(|| text.parse::<f64>().ok())
            .flatten()
        };
        Some((number(lat)?, number(lon)?))
    });
    let (lat, lon, address) = match given {
        Some((lat, lon)) => (lat, lon, place.trim().to_owned()),
        None => {
            let found = looked_up(app, &format!("geocode {place}"), || geocode(app, place))
                .await?
                .unwrap_or(Value::Null);
            (
                found.get(0).and_then(Value::as_f64).unwrap_or(0.0),
                found.get(1).and_then(Value::as_f64).unwrap_or(0.0),
                found
                    .get(2)
                    .and_then(Value::as_str)
                    .unwrap_or(place)
                    .to_owned(),
            )
        }
    };
    let key = format!("outline-v2 {},{}", display(lat), display(lon));
    let outline = looked_up(app, &key, || async {
        let found = relay_json(
            app,
            &format!("/v1/outline?lat={}&lon={}", display(lat), display(lon)),
        )
        .await?;
        Ok(Some(json!({ "ring": outline_in(&found) })))
    })
    .await
    .ok()
    .flatten()
    .and_then(|kept| kept.get("ring").cloned())
    .unwrap_or(Value::Null);
    Ok(json!({ "lat": lat, "lon": lon, "address": address, "outline": outline }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_search_escapes_punctuation_and_selects_a_building_not_a_point() {
        assert_eq!(
            urlencode("Kent Police, WA & co"),
            "Kent+Police%2C+WA+%26+co"
        );
        let result = serde_json::json!({"destinations":[{"primary":{"structureType":"POINT"},"containingPlaces":[{"structureType":"BUILDING","displayPolygon":{"type":"Polygon","coordinates":[[[0.,0.],[1.,0.],[1.,1.],[0.,0.]]]}}]}]});
        assert_eq!(outline_in(&result).unwrap().len(), 4);
        assert!(outline_in(&serde_json::json!({"destinations":[]})).is_none());
    }
    #[test]
    fn the_helper_is_the_maps_page_with_its_glow() {
        assert!(!HELPER.starts_with("<script>"));
        assert!(!HELPER.contains("/*ROOF_GLOW*/"));
        assert!(!HELPER.contains("/*CANVAS_ROOF_GLOW*/"));
        assert!(HELPER.contains(ROOF_GLOW.as_str()));
        assert!(HELPER.contains(script_of(CANVAS_GLOW_PAGE)));
        assert_eq!(urlencode("1 Main St, Tulsa"), "1+Main+St%2C+Tulsa");
    }

    #[test]
    fn the_original_canvas_roof_glow_is_versioned_and_eligible_for_webkit() {
        let dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join(super::super::ENTRY);
        let page =
            format!("<script src=\"edit-map/map.js\"></script><script>{LEGACY_ROOF_GLOW}</script>");
        std::fs::write(&entry, &page).unwrap();

        let served = with_roof_glow(dir.path(), &page);
        assert!(served.contains("EditMap.drawRoofGlow(over, top, opacity, H);"));
        assert!(!served.contains("shadowBlur"));
        assert!(roof_glow_key(dir.path()).is_some());
        assert_eq!(
            super::super::render::webkit_draws(dir.path(), true),
            cfg!(target_os = "linux")
        );

        // A map can still have other shadows, or supply a different map helper of its own.
        std::fs::write(
            &entry,
            format!("{page}<script>ctx.shadowBlur = 12;</script>"),
        )
        .unwrap();
        assert!(!super::super::render::webkit_draws(dir.path(), true));
        std::fs::write(&entry, &page).unwrap();
        std::fs::create_dir(dir.path().join("edit-map")).unwrap();
        std::fs::write(dir.path().join("edit-map/map.js"), "").unwrap();
        assert_eq!(with_roof_glow(dir.path(), &page), page);
        assert!(roof_glow_key(dir.path()).is_none());
        assert!(!super::super::render::webkit_draws(dir.path(), true));
    }
}
