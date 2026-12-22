//! Drive and Docs share one route and sign-in. Normal homes always use
//! Edit's relay. The developer home can use its owner's Google OAuth keys.
//! A test stand-in is isolated from both sign-ins and from live traffic.

use crate::App;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};
use std::{
    path::Path,
    time::{Duration, Instant},
};

const API: &str = "https://www.googleapis.com/";
const OAUTH: &str = "https://oauth2.googleapis.com/token";
const UPLOAD: &str = "https://www.googleapis.com/upload/";

enum Route {
    Relay,
    Developer([String; 3]),
    Mock(String),
    Invalid,
}

fn mock_base(value: &str) -> Option<String> {
    let url = reqwest::Url::parse(value.trim().trim_end_matches('/')).ok()?;
    let host = url
        .host_str()?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<std::net::IpAddr>()
        .ok()?;
    (host.is_loopback()
        && matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none())
    .then(|| url.origin().ascii_serialization())
}

impl Route {
    fn from_settings(
        dev: bool,
        isolated: bool,
        stand: Option<&str>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Self {
        if let Some(stand) = stand.filter(|s| !s.trim().is_empty()) {
            if !isolated {
                return Self::Invalid;
            }
            return mock_base(stand).map_or(Self::Invalid, Self::Mock);
        }
        if dev {
            let keys = [
                "GOOGLE_DRIVE_CLIENT_ID",
                "GOOGLE_DRIVE_CLIENT_SECRET",
                "GOOGLE_DOCS_REFRESH_TOKEN",
            ]
            .map(|name| env(name).filter(|v| !v.is_empty()));
            if let [Some(id), Some(secret), Some(refresh)] = keys {
                return Self::Developer([id, secret, refresh]);
            }
        }
        Self::Relay
    }

    // The only destinations that can ever receive a bearer are the
    // configured gateway and Google's own API. A mock uses its own bearer.
    fn through(&self, relay: &str, url: &str) -> String {
        if !url.starts_with(API) {
            return String::new();
        }
        let rest = url.trim_start_matches("https://");
        match self {
            Self::Relay => format!("{}/v1/google/{rest}", relay.trim_end_matches('/')),
            Self::Developer(_) => url.to_owned(),
            Self::Mock(base) => format!("{base}/{rest}"),
            Self::Invalid => String::new(),
        }
    }

    fn upload(&self, relay: &str, url: &str) -> bool {
        let Ok(parsed) = reqwest::Url::parse(url) else {
            return false;
        };
        let base = self.through(relay, UPLOAD);
        !base.is_empty()
            && (parsed.as_str().starts_with(&base)
                || (matches!(self, Self::Relay) && parsed.as_str().starts_with(UPLOAD)))
    }
}

pub(crate) struct Google {
    route: Route,
    #[cfg(test)]
    public_test_route: std::sync::OnceLock<Route>,
    pub(crate) line: crate::network::Line,
    token: tokio::sync::Mutex<Option<(Instant, HeaderValue)>>,
}

impl Google {
    pub(crate) fn open(home: &Path) -> std::io::Result<Self> {
        let actual = std::fs::canonicalize(home).ok();
        let dev = home == crate::config::dev_home() && actual.as_deref() == Some(home);
        let isolated = cfg!(debug_assertions)
            && actual.as_ref().is_some_and(|p| {
                // A debug binary alone does not make the installed home a test fixture.
                (dev || p.starts_with(
                    std::env::temp_dir()
                        .canonicalize()
                        .unwrap_or_else(|_| std::env::temp_dir()),
                )) && p != &crate::files::user_home().join(".edit")
                    && p.file_name().is_some_and(|name| name != ".edit")
            });
        let stand = std::env::var("EDIT_GOOGLE_API_URL").ok();
        Self::new(Route::from_settings(dev, isolated, stand.as_deref(), |k| {
            std::env::var(k).ok()
        }))
    }

    fn new(route: Route) -> std::io::Result<Self> {
        // A 307/308 must never forward an OAuth form or a resumable body
        // to a different server. Loopback tests also bypass proxy settings.
        let line = if matches!(route, Route::Mock(_)) {
            crate::network::Line::shaped(|http| {
                http.redirect(reqwest::redirect::Policy::none()).no_proxy()
            })
        } else {
            crate::network::Line::shaped(|http| http.redirect(reqwest::redirect::Policy::none()))
        };
        Ok(Self {
            route,
            #[cfg(test)]
            public_test_route: Default::default(),
            line: line.map_err(std::io::Error::other)?,
            token: Default::default(),
        })
    }
    pub(crate) fn http(&self) -> reqwest::Client {
        self.line.client()
    }

    #[cfg(test)]
    pub(crate) fn mock_public_at(&self, base: &str) {
        assert!(self
            .public_test_route
            .set(Route::Mock(mock_base(base).expect("loopback Google mock")))
            .is_ok());
    }

    pub(crate) fn public_mock(&self, url: &str) -> Result<Option<String>, String> {
        let route = &self.route;
        #[cfg(test)]
        let route = self.public_test_route.get().unwrap_or(route);
        match route {
            Route::Invalid => Err(
                "The Google test server requires a loopback URL and isolated debug home.".into(),
            ),
            Route::Mock(base) => {
                if ![
                    "https://docs.google.com/",
                    "https://drive.google.com/",
                    "https://drive.usercontent.google.com/",
                ]
                .iter()
                .any(|prefix| url.starts_with(prefix))
                {
                    return Err("Unexpected Google test address.".into());
                }
                Ok(Some(format!(
                    "{base}/{}",
                    url.trim_start_matches("https://")
                )))
            }
            _ => Ok(None),
        }
    }

    async fn authorization(&self) -> Result<HeaderValue, String> {
        let mut token = self.token.lock().await;
        if let Some((_, value)) = token.as_ref().filter(|(until, _)| *until > Instant::now()) {
            return Ok(value.clone());
        }
        let (url, [id, secret, refresh]) = match &self.route {
            Route::Developer(keys) => (OAUTH.to_owned(), keys.each_ref().map(String::as_str)),
            Route::Mock(base) => (
                format!("{base}/oauth2.googleapis.com/token"),
                ["mock-id", "mock-secret", "mock-refresh"],
            ),
            _ => {
                return Err(
                    "Google's test address needs a loopback URL and isolated debug home.".into(),
                )
            }
        };
        if [id, secret, refresh]
            .iter()
            .any(|key| key.chars().any(char::is_control))
        {
            return Err("A Google sign-in setting contains a control character.".into());
        }
        let body = format!(
            "client_id={}&client_secret={}&refresh_token={}&grant_type=refresh_token",
            crate::library::encode(id),
            crate::library::encode(secret),
            crate::library::encode(refresh)
        );
        let answer = self
            .http()
            .post(url)
            .timeout(Duration::from_secs(30))
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(body)
            .send()
            .await
            .map_err(|_| "Couldn't reach Google's Drive sign-in.")?;
        let status = answer.status().as_u16();
        let failed = || format!("Google refused the Drive sign-in ({status}).");
        if status != 200 {
            return Err(failed());
        }
        let mut answer = answer;
        let mut bytes = Vec::new();
        while let Some(chunk) = answer.chunk().await.map_err(|_| failed())? {
            if bytes.len().saturating_add(chunk.len()) > 64 * 1024 {
                return Err(failed());
            }
            bytes.extend_from_slice(&chunk);
        }
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| failed())?;
        let access = value
            .get("access_token")
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty() && !v.chars().any(char::is_control))
            .ok_or_else(failed)?;
        let mut bearer =
            HeaderValue::from_str(&format!("Bearer {access}")).map_err(|_| failed())?;
        bearer.set_sensitive(true);
        let ttl = value
            .get("expires_in")
            .and_then(|v| v.as_u64())
            .unwrap_or(3600)
            .min(86400)
            .saturating_sub(120);
        *token = Some((Instant::now() + Duration::from_secs(ttl), bearer.clone()));
        Ok(bearer)
    }
}

pub(crate) fn through(app: &App, url: &str) -> String {
    app.google.route.through(&app.relay.url(), url)
}
pub(crate) fn session_address(app: &App, url: &str) -> bool {
    app.google.route.upload(&app.relay.url(), url)
}

pub(crate) async fn headers(app: &App, signed_out: &str) -> Result<HeaderMap, String> {
    if matches!(&app.google.route, Route::Relay) {
        let headers = app.relay.signed_headers().await?;
        if !headers.is_empty() {
            return Ok(headers);
        }
        if app.accounts.has_session() {
            return Err(format!(
                "{}: {}",
                crate::relay::UNREACHABLE,
                app.accounts.renewal_words()
            ));
        }
        return Err(signed_out.to_owned());
    }
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, app.google.authorization().await?);
    Ok(headers)
}

pub(crate) async fn signed(app: &App) -> Result<HeaderMap, String> {
    headers(app, "Google Drive needs you signed in to Edit.").await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_an_isolated_loopback_mock_is_accepted() {
        for bad in [
            "https://example.invalid",
            "http://127.0.0.1@else.invalid",
            "http://127.0.0.1:1234/path",
            "http://127.0.0.1:9000?q=y",
            "file:///tmp",
        ] {
            assert!(mock_base(bad).is_none());
        }
        let local = "http://127.0.0.1:7900/";
        let no_secrets = |_: &str| panic!("must never read credentials");
        assert!(matches!(
            Route::from_settings(true, false, Some(local), no_secrets),
            Route::Invalid
        ));
        assert!(matches!(
            Route::from_settings(false, false, None, no_secrets),
            Route::Relay
        ));
        let mock = Route::from_settings(true, true, Some(local), no_secrets);
        assert_eq!(
            mock.through("ignored", API),
            "http://127.0.0.1:7900/www.googleapis.com/"
        );
        assert!(mock.upload(
            "ignored",
            "http://127.0.0.1:7900/www.googleapis.com/upload/drive/v3/files?upload_id=id"
        ));
        assert!(!mock.upload("ignored", UPLOAD));
        assert!(!mock.upload(
            "ignored",
            "http://127.0.0.1:7900/www.googleapis.com/upload/../other"
        ));
        let dev =
            Route::from_settings(true, true, None, |_| Some("local developer setting".into()));
        assert_eq!(dev.through("ignored", API), API);
        assert!(dev
            .through("ignored", "https://www.googleapis.com.bad.example/")
            .is_empty());
        assert!(!dev.upload("ignored", "https://example.invalid/upload/"));
        assert!(matches!(
            Route::from_settings(true, true, None, |_| None),
            Route::Relay
        ));
    }

    #[tokio::test]
    async fn short_lived_tokens_expire_and_a_redirect_is_never_followed() {
        use axum::response::IntoResponse;
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        let server = axum::Router::new().route(
            "/oauth2.googleapis.com/token",
            axum::routing::post(move || async move {
                match seen.fetch_add(1, Ordering::SeqCst) {
                    0 => axum::Json(serde_json::json!({"access_token":"short","expires_in":119}))
                        .into_response(),
                    1 => axum::response::Redirect::temporary("/oauth2.googleapis.com/token")
                        .into_response(),
                    _ => (
                        axum::http::StatusCode::UNAUTHORIZED,
                        "private failure details",
                    )
                        .into_response(),
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = format!("http://{}", listener.local_addr().unwrap());
        let serving = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
        let google = Google::new(Route::Mock(local)).unwrap();
        assert_eq!(google.authorization().await.unwrap(), "Bearer short");
        assert_eq!(
            google.authorization().await.unwrap_err(),
            "Google refused the Drive sign-in (307)."
        );
        assert_eq!(
            google.authorization().await.unwrap_err(),
            "Google refused the Drive sign-in (401)."
        );
        assert_eq!(count.load(Ordering::SeqCst), 3);
        serving.abort();
    }

    #[tokio::test]
    async fn mock_uses_only_synthetic_credentials_and_coalesces_refreshes() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        let server=axum::Router::new().route("/oauth2.googleapis.com/token",axum::routing::post(move|body:String|async move{
            assert_eq!(body,"client_id=mock-id&client_secret=mock-secret&refresh_token=mock-refresh&grant_type=refresh_token");
            seen.fetch_add(1,Ordering::SeqCst);
            axum::Json(serde_json::json!({"access_token":"mock-token","expires_in":3600}))
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = format!("http://{}", listener.local_addr().unwrap());
        let serving = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
        let google = Google::new(Route::from_settings(true, true, Some(&local), |_| {
            panic!("must never read a real credential")
        }))
        .unwrap();
        let (first, next) = tokio::join!(google.authorization(), google.authorization());
        assert_eq!(first.unwrap(), "Bearer mock-token");
        assert!(next.unwrap().is_sensitive());
        assert_eq!(count.load(Ordering::SeqCst), 1);
        serving.abort();
    }
}
