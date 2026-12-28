//! Who may ask (apps/server/src/http/host.ts). The Host header protects
//! against DNS rebinding; Origin protects the local API and its websockets
//! from a malicious page making requests to an allowed localhost; and
//! internal `/api/*` routes want the home's token, which only Edit's own page
//! (an HttpOnly cookie) and the `edit` command (`X-Edit-Token`) carry, so
//! direct HTTP callers are turned away with guidance to use `edit`.

use crate::http::uri::decode_query as decode;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

use crate::http::error::text;
use crate::App;

pub const API_TOKEN_HEADER: &str = "x-edit-token";
pub const SESSION_COOKIE: &str = "edit_session";
pub const INTERNAL_API_REFUSAL: &str = "Internal Edit API: use the `edit` CLI (`edit --help`). If a command is missing or doesn't work, file an issue instead of calling internal routes directly.";
/// Cloud footage's credential-free stream (cloud_playback.ts `PLAYBACK_ROUTE`).
pub const PLAYBACK_ROUTE: &str = "/api/cloud/preview";
/// Where the cloud footage reader FFmpeg cuts through answers (cloud_media.ts `READER_ROUTE`).
pub const READER_PREFIX: &str = "/api/cloud/reader/";

/// Only names belonging to this computer, never the other devices in the
/// status output. This does not change the bind address or API credentials.
fn tailnet_hosts(status: &serde_json::Value) -> Vec<String> {
    let mut hosts = Vec::new();
    if let Some(name) = status
        .pointer("/Self/DNSName")
        .and_then(serde_json::Value::as_str)
    {
        let name = name.trim_end_matches('.').to_ascii_lowercase();
        if crate::commands::support_url(&format!("https://{name}")).is_ok() {
            hosts.push(name);
        }
    }
    if let Some(ips) = status
        .pointer("/Self/TailscaleIPs")
        .and_then(serde_json::Value::as_array)
    {
        hosts.extend(
            ips.iter()
                .filter_map(serde_json::Value::as_str)
                .filter(|ip| tailnet_ip(ip))
                .map(str::to_owned),
        );
    }
    hosts
}

fn tailnet_ip(name: &str) -> bool {
    name.parse::<std::net::Ipv4Addr>()
        .is_ok_and(|ip| matches!(ip.octets(), [100, 64..=127, _, _]))
}

async fn own_tailnet_host(name: &str) -> bool {
    use std::time::{Duration, Instant};
    if !name.ends_with(".ts.net") && !tailnet_ip(name) {
        return false;
    }
    // Discover on demand, including when Tailscale starts after Edit. Cache
    // failures too so many invalid Host headers cannot spawn many processes.
    static LAST: tokio::sync::Mutex<Option<(Instant, Vec<String>)>> =
        tokio::sync::Mutex::const_new(None);
    let mut last = LAST.lock().await;
    if let Some((at, hosts)) = last.as_ref() {
        if at.elapsed() < Duration::from_secs(10) {
            return hosts.iter().any(|one| one == name);
        }
    }
    let mut hosts = Vec::new();
    for executable in [
        "tailscale",
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    ] {
        let argv = vec![
            executable.to_owned(),
            "status".to_owned(),
            "--json".to_owned(),
        ];
        let Ok(answer) = crate::process::run_async(argv, Duration::from_secs(5)).await else {
            continue;
        };
        if !answer.status.success() {
            continue;
        }
        if let Ok(status) = serde_json::from_str(&answer.stdout_text()) {
            hosts = tailnet_hosts(&status);
            break;
        }
    }
    let found = hosts.iter().any(|one| one == name);
    *last = Some((Instant::now(), hosts));
    found
}

/// Only the loopback router runs this guard. Even an authenticated
/// tunnel request cannot ask the local CLI to reopen a desktop window.
#[derive(Clone)]
pub(crate) struct LocalWindow;

/// Every request passes here first: refused, or let on with the headers every answer carries.
pub async fn guard(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let headers = request.headers().clone();
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let query = request.uri().query().map(str::to_owned);
    let mut allowed = app.allowed_hosts.read().clone();
    if let Some((host, _)) = header(&headers, header::HOST).and_then(authority) {
        if !allowed.contains(&host) && own_tailnet_host(&host).await {
            allowed.push(host);
        }
    }
    // A local scene's key lasts for this run. For a remote scene, the dedicated GET
    // handler checks the ticket for one folder and rechecks the signed-in owner.
    let keys = if method == Method::GET && path.starts_with(crate::routes::devices::PREVIEWS) {
        Some(crate::routes::devices::PREVIEWS)
    } else {
        Some(app.effects.base())
    };
    let mut response = if let Some(refused) = check_host(&method, &path, &headers, &allowed, keys) {
        refused
    } else if let Some(preflight) = sibling_preflight(&method, &path, &headers) {
        preflight
    } else if let Some(refused) = check_api_access(
        &method,
        &path,
        query.as_deref(),
        &headers,
        app.api_token.as_deref(),
        keys,
    ) {
        refused
    } else {
        let mut request = request;
        if cfg!(target_os = "linux") && path == "/api/notifications/reopen" {
            let host = format!("edit.localhost:{}", app.port());
            let origin = format!("http://{host}");
            if header(&headers, header::HOST) == Some(host.as_str())
                && header(&headers, header::ORIGIN) == Some(origin.as_str())
            {
                request.extensions_mut().insert(LocalWindow);
            }
        }
        let mut response = next.run(request).await;
        secure(response.headers_mut());
        response
    };
    with_sibling_cors(&path, &headers, response.headers_mut());
    response
}

/// A Host header's parts (`host[:port]`), or `None` when it isn't an authority. The host is lowercase, an IPv6 one in brackets.
pub fn authority(value: &str) -> Option<(String, Option<u32>)> {
    if value.is_empty()
        || value
            .chars()
            .any(|char| char.is_whitespace() || matches!(char, '/' | '?' | '#' | '\\'))
    {
        return None;
    }
    // An authority may carry user info; the host is what follows it.
    let raw = value.rsplit('@').next().unwrap_or(value);
    if raw.is_empty() {
        return None;
    }
    let (host, port) = if raw.starts_with('[') {
        let end = raw.find(']')?;
        let host = raw.get(..=end)?;
        let rest = raw.get(end + 1..)?;
        let port = match rest {
            "" => None,
            rest => Some(rest.strip_prefix(':')?),
        };
        (host, port)
    } else {
        match raw.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (raw, None),
        }
    };
    if host.is_empty()
        || !host
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || "-._~%!$&'()*+,;=[]:".contains(char))
    {
        return None;
    }
    let port = match port {
        None | Some("") => None,
        Some(digits) if digits.bytes().all(|byte| byte.is_ascii_digit()) => {
            let number: u32 = digits.parse().ok()?;
            if number > 65535 {
                return None;
            }
            Some(number)
        }
        Some(_) => return None,
    };
    Some((host.to_lowercase(), port))
}

fn header(headers: &HeaderMap, name: impl axum::http::header::AsHeaderName) -> Option<&str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// Refuses a request that names a host this server doesn't answer to, comes from another site's page, or says it's cross-site.
/// `strangers`: the one path a page with no origin may read from (GET), the effects' files under their key, and hand a
/// render's pictures back to.
pub fn check_host(
    method: &Method,
    path: &str,
    headers: &HeaderMap,
    allowed: &[String],
    strangers: Option<&str>,
) -> Option<Response> {
    let host = header(headers, header::HOST).unwrap_or("");
    let Some((name, _)) = authority(host) else {
        return Some(StatusCode::FORBIDDEN.into_response());
    };
    let name = name
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    if !(allowed.contains(&name) || name.ends_with(".localhost")) {
        return Some(text(
            StatusCode::FORBIDDEN,
            format!("host {name} is not allowed; set EDIT_HOSTS"),
        ));
    }
    let get = method == Method::GET;
    // The sign-in's loopback redirect: a top-level GET from the accounts site, cross-site by nature.
    if get && path == "/callback" {
        return None;
    }
    let origin = header(headers, header::ORIGIN);
    // Media bytes and map tiles come from a sibling loopback host, on their own connections.
    if (get || method == Method::OPTIONS)
        && origin.is_some_and(|origin| loopback_sibling(origin, host))
        && (path.starts_with("/v1/3dtiles/") || media_path(path))
    {
        return None;
    }
    // An <img> or <audio> sends no Origin; the browser names the page in Referer instead.
    if get
        && origin.is_none()
        && media_path(path)
        && referer_origin(header(headers, header::REFERER))
            .is_some_and(|page| loopback_sibling(&page, host))
    {
        return None;
    }
    // A coded effect's page has no origin of its own, so what it loads from its own folder comes as a stranger's request
    // would (an Origin of "null" or none, cross-site, no Referer): let in by the path alone, which holds the key.
    // A graphic thumbnail's sandboxed iframe also has origin "null" and reads Edit's bundled house fonts.
    if get
        && origin.is_none_or(|origin| origin == "null")
        && (strangers.is_some_and(|prefix| path.starts_with(prefix))
            || path.starts_with("/api/thumbnails/fonts/"))
    {
        return None;
    }
    // The pictures a render's own page hands back (`effects::render::pixels`), under the same key and one of its own.
    if method == Method::POST
        && origin == Some("null")
        && strangers.is_some_and(|prefix| {
            path.strip_prefix(prefix)
                .is_some_and(|rest| rest.split('/').nth(2) == Some(crate::effects::PIXELS))
        })
    {
        return None;
    }
    // Opening Edit from a link in another app: a top-level navigation, never the API.
    if get
        && origin.is_none()
        && header(headers, "sec-fetch-mode") == Some("navigate")
        && header(headers, "sec-fetch-dest") == Some("document")
        && !path.starts_with("/api/")
        && path != "/mcp"
    {
        return None;
    }
    if origin.is_some_and(|origin| !same_origin(origin, host)) {
        return Some(text(
            StatusCode::FORBIDDEN,
            "cross-origin requests are not allowed",
        ));
    }
    if header(headers, "sec-fetch-site") == Some("cross-site") {
        return Some(text(
            StatusCode::FORBIDDEN,
            "cross-site requests are not allowed",
        ));
    }
    None
}

/// Refuses direct callers to internal `/api/*` routes without the home's token. `keyed`: a path whose own address
/// carries this run's secret key (the effects' files), let by whatever the method.
pub fn check_api_access(
    method: &Method,
    path: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    token: Option<&str>,
    keyed: Option<&str>,
) -> Option<Response> {
    let token = token?;
    if !path.starts_with("/api/") {
        return None;
    }
    let get = method == Method::GET;
    let read = get || method == Method::HEAD;
    if get && (path == "/api/health" || path == "/api/window/next") {
        return None;
    }
    if keyed.is_some_and(|prefix| path.starts_with(prefix)) {
        return None;
    }
    // Cloud footage's streams: credential-free addresses FFmpeg and the players read (Host and Origin checked first).
    if read && (path == PLAYBACK_ROUTE || path.starts_with(READER_PREFIX)) {
        return None;
    }
    // An idea's case video FFmpeg reads for frames: its random token is the key (the route 404s any other).
    if read && (idea_frames(path) || path.starts_with("/api/thumbnails/fonts/")) {
        return None;
    }
    let host = header(headers, header::HOST).unwrap_or("");
    if (read || method == Method::OPTIONS) && media_path(path) {
        let page = header(headers, header::ORIGIN)
            .map(str::to_owned)
            .or_else(|| referer_origin(header(headers, header::REFERER)));
        if page.is_some_and(|page| loopback_sibling(&page, host)) {
            return None;
        }
    }
    if header(headers, API_TOKEN_HEADER).is_some_and(|given| same_secret(given, token)) {
        return None;
    }
    if cookie(header(headers, header::COOKIE), SESSION_COOKIE)
        .is_some_and(|given| same_secret(given, token))
    {
        return None;
    }
    // Native players and FFmpeg read local media with `?token=`.
    if read
        && (media_path(path) || script_proxy(path))
        && query
            .and_then(|query| query_param(query, "token"))
            .is_some_and(|given| same_secret(&given, token))
    {
        return None;
    }
    Some(
        (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": INTERNAL_API_REFUSAL })),
        )
            .into_response(),
    )
}

/// `/api/ideas/frames/{token}/video.mp4` (ideas/frames.rs).
fn idea_frames(path: &str) -> bool {
    path.strip_prefix("/api/ideas/frames/")
        .and_then(|rest| rest.strip_suffix("/video.mp4"))
        .is_some_and(|token| !token.is_empty() && !token.contains('/'))
}

/// `/api/script/scripts/{id}/proxy`.
fn script_proxy(path: &str) -> bool {
    path.strip_prefix("/api/script/scripts/")
        .and_then(|rest| rest.strip_suffix("/proxy"))
        .is_some_and(|id| !id.is_empty() && !id.contains('/'))
}

fn same_secret(given: &str, expected: &str) -> bool {
    given.len() == expected.len()
        && given
            .bytes()
            .zip(expected.bytes())
            .fold(0_u8, |diff, (a, b)| diff | (a ^ b))
            == 0
}

fn cookie<'a>(header: Option<&'a str>, name: &str) -> Option<&'a str> {
    header?.split(';').find_map(|part| {
        let (key, value) = part.split_once('=')?;
        (key.trim() == name).then_some(value.trim())
    })
}

/// Read the first matching parameter from the request URI. Leave the
/// remaining values (often file paths or long links) encoded and borrowed.
pub(crate) trait QueryParams {
    fn param(&self, name: &str) -> Option<String>;
    fn finite_param(&self, name: &str) -> Option<f64> {
        self.param(name)?
            .parse()
            .ok()
            .filter(|value: &f64| value.is_finite())
    }
}
impl QueryParams for axum::http::Uri {
    fn param(&self, name: &str) -> Option<String> {
        query_param(self.query()?, name)
    }
}

/// One query parameter, percent-decoded.
pub fn query_param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let matches = if key.contains(['%', '+']) {
            decode(key) == name
        } else {
            key == name
        };
        matches.then(|| decode(value))
    })
}

/// The Set-Cookie value granting Edit's own pages access to `/api/*` for this home.
pub fn session_cookie(token: &str) -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict"
    ))
    .unwrap_or_else(|_| HeaderValue::from_static(""))
}

/// Whether a path serves media bytes the viewer reads (they go on a sibling loopback host).
pub fn media_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/projects/") else {
        return false;
    };
    let Some((id, rest)) = rest.split_once('/') else {
        return false;
    };
    if id.is_empty() {
        return false;
    }
    rest.starts_with("media/")
        || rest == "playback.mp4"
        || rest.starts_with("playback/segment/")
        || rest == "playback/sound"
        || rest == "playback/file"
}

fn loopback(name: &str) -> bool {
    name == "127.0.0.1" || name == "localhost" || name.ends_with(".localhost")
}

/// Whether a request comes from Edit's own page on another loopback name of this same server.
pub fn loopback_sibling(origin: &str, host: &str) -> bool {
    let Some(from) = origin
        .strip_prefix("http://")
        .filter(|rest| !rest.contains(['/', '?', '#']))
    else {
        return false;
    };
    match (authority(from), authority(host)) {
        (Some((from, Some(port))), Some((to, to_port))) => {
            loopback(&from) && loopback(&to) && Some(port) == to_port
        }
        _ => false,
    }
}

/// The page a Referer names, as an origin (`http://127.0.0.1:7700`).
pub fn referer_origin(referer: Option<&str>) -> Option<String> {
    let referer = referer.filter(|referer| !referer.is_empty())?;
    let (scheme, rest) = referer.split_once("://")?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let auth = rest.get(..end)?;
    authority(auth)?;
    Some(format!("{scheme}://{}", auth.to_lowercase()))
}

/// Whether an Origin header is the site the Host header names (the scheme's default port allowed).
pub fn same_origin(origin: &str, host: &str) -> bool {
    let Some((scheme, rest)) = origin.split_once("://") else {
        return false;
    };
    if scheme != "http" && scheme != "https" || rest.contains('#') || rest.contains('?') {
        return false;
    }
    let (auth, path) = match rest.find('/') {
        Some(at) => (rest.get(..at).unwrap_or(""), rest.get(at..).unwrap_or("")),
        None => (rest, ""),
    };
    if !path.is_empty() && path != "/" {
        return false;
    }
    let default = if scheme == "https" { 443 } else { 80 };
    match (authority(auth), authority(host)) {
        (Some((from, from_port)), Some((to, to_port))) => {
            from == to && from_port.unwrap_or(default) == to_port.unwrap_or(default)
        }
        _ => false,
    }
}

/// The headers every answer that passed the check carries.
pub fn secure(headers: &mut HeaderMap) {
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    let framed = header(headers, header::CONTENT_SECURITY_POLICY)
        .is_some_and(|policy| policy.contains("frame-ancestors"));
    if !framed {
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    }
}

/// A sibling media read's preflight (a ranged fetch asks first): what it may send.
fn sibling_preflight(method: &Method, path: &str, headers: &HeaderMap) -> Option<Response> {
    if method != Method::OPTIONS || header(headers, "access-control-request-method").is_none() {
        return None;
    }
    let origin = header(headers, header::ORIGIN)?;
    if !loopback_sibling(origin, header(headers, header::HOST).unwrap_or("")) || !media_path(path) {
        return None;
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    let out = response.headers_mut();
    let asked = header(headers, "access-control-request-headers").unwrap_or("range");
    for (name, value) in [
        ("access-control-allow-origin", origin),
        ("access-control-allow-methods", "GET, HEAD, OPTIONS"),
        ("access-control-allow-headers", asked),
        ("access-control-max-age", "86400"),
        ("vary", "Origin"),
    ] {
        if let Ok(value) = HeaderValue::from_str(value) {
            out.insert(name, value);
        }
    }
    Some(response)
}

/// Media read from the sibling loopback host is cross-origin to the page: say it may be read (its ranges too).
fn with_sibling_cors(path: &str, request: &HeaderMap, response: &mut HeaderMap) {
    let Some(origin) = header(request, header::ORIGIN) else {
        return;
    };
    if !loopback_sibling(origin, header(request, header::HOST).unwrap_or("")) {
        return;
    }
    if !media_path(path) && !path.starts_with("/v1/3dtiles/") {
        return;
    }
    if let Ok(value) = HeaderValue::from_str(origin) {
        response.insert("access-control-allow-origin", value);
    }
    response.insert(
        "access-control-expose-headers",
        HeaderValue::from_static("content-range, content-length, accept-ranges, etag"),
    );
    response.insert("vary", HeaderValue::from_static("Origin"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_devices_tailnet_addresses_are_eligible() {
        let status = json!({
            "Self":{"DNSName":"This.Tail123.TS.NET.", "TailscaleIPs":["100.64.1.2","192.168.0.1","100.128.0.1","::1"]},
            "Peer":{"id":{"DNSName":"other.tail123.ts.net."}}
        });
        assert_eq!(
            tailnet_hosts(&status),
            ["this.tail123.ts.net", "100.64.1.2"]
        );
        assert!(tailnet_hosts(&json!({"Self":{"DNSName":"other.example"}})).is_empty());
    }

    #[test]
    fn authorities_read_as_the_url_parser_reads_them() {
        assert_eq!(
            authority("127.0.0.1:7700"),
            Some(("127.0.0.1".to_owned(), Some(7700)))
        );
        assert_eq!(authority("LocalHost"), Some(("localhost".to_owned(), None)));
        assert_eq!(
            authority("[::1]:7700"),
            Some(("[::1]".to_owned(), Some(7700)))
        );
        assert_eq!(
            authority("user@t1.localhost:80"),
            Some(("t1.localhost".to_owned(), Some(80)))
        );
        assert_eq!(authority("host:99999"), None);
        assert_eq!(authority("host:abc"), None);
        assert_eq!(authority("evil.com/x"), None);
        assert_eq!(authority(""), None);
    }

    #[test]
    fn origins_match_their_host() {
        assert!(same_origin("http://127.0.0.1:7700", "127.0.0.1:7700"));
        assert!(same_origin("http://localhost", "localhost:80"));
        assert!(same_origin("https://edit.ts.net/", "edit.ts.net"));
        assert!(!same_origin("http://127.0.0.1:7701", "127.0.0.1:7700"));
        assert!(!same_origin("http://evil.com", "127.0.0.1:7700"));
        assert!(!same_origin("null", "127.0.0.1:7700"));
        assert!(!same_origin("http://127.0.0.1:7700/page", "127.0.0.1:7700"));
    }

    #[test]
    fn siblings_are_loopback_names_on_the_same_port() {
        assert!(loopback_sibling("http://localhost:7700", "127.0.0.1:7700"));
        assert!(loopback_sibling(
            "http://t3.localhost:7700",
            "localhost:7700"
        ));
        assert!(!loopback_sibling("http://localhost:7701", "127.0.0.1:7700"));
        assert!(!loopback_sibling("http://evil.com:7700", "127.0.0.1:7700"));
        assert!(!loopback_sibling("http://localhost", "127.0.0.1"));
    }

    #[test]
    fn media_paths_are_the_viewers_bytes() {
        assert!(media_path("/api/projects/p1/media/m1/proxy"));
        assert!(media_path("/api/projects/p1/playback.mp4"));
        assert!(media_path("/api/projects/p1/playback/segment/3"));
        assert!(!media_path("/api/projects/p1/playback/stream"));
        assert!(!media_path("/api/projects/p1"));
        assert_eq!(
            query_param("a=1&token=ab%20c+d", "token").as_deref(),
            Some("ab c d")
        );
        let uri: axum::http::Uri =
            "/?first+name=one%2Btwo&%76=first&v=second&empty&bad=%FF&frame=inf&rev=0"
                .parse()
                .unwrap();
        assert_eq!(uri.param("first name").as_deref(), Some("one+two"));
        assert_eq!(uri.param("v").as_deref(), Some("first"));
        assert_eq!(uri.param("bad").as_deref(), Some("�"));
        assert_eq!(uri.param("empty").as_deref(), Some(""));
        assert_eq!(uri.param("absent"), None);
        assert_eq!(uri.finite_param("frame"), None);
        assert_eq!(uri.finite_param("rev"), Some(0.0));
    }
}
