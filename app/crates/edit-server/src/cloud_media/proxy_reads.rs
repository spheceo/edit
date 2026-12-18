//! Missing proxies are remembered per object, so playback and prefetch can share one answer.
//! A repaired proxy can have different bytes. Its R2 ETag selects the block cache generation.

use super::*;

const PROXY_CHECK_AGAIN: Duration = Duration::from_secs(10 * 60);
const REPAIR_AGAIN: Duration = Duration::from_secs(60 * 60);

type Checked = (std::time::Instant, Option<String>);

#[derive(Default)]
pub(super) struct Proxies {
    checked: Mutex<HashMap<String, Checked>>,
    checking: Mutex<HashMap<String, std::sync::Weak<tokio::sync::Mutex<()>>>>,
    repairs: Mutex<HashMap<String, (std::time::Instant, bool)>>,
    slot: tokio::sync::Mutex<()>,
}

pub(crate) fn is_footage_proxy(key: &str) -> bool {
    valid_key(key)
        && (key.starts_with("edit/proxies/")
            || (key.starts_with("edit/pieces/v3/") && key.ends_with("/proxy.mp4")))
}

fn kept(app: &App, key: &str) -> Option<Option<String>> {
    let checked = state(app).proxies.checked.lock();
    let (at, etag) = checked.get(key)?;
    (at.elapsed() < PROXY_CHECK_AGAIN).then(|| etag.clone())
}

fn record(app: &App, key: &str, etag: Option<String>) {
    let mut checked = state(app).proxies.checked.lock();
    checked.retain(|_, (at, _)| at.elapsed() < PROXY_CHECK_AGAIN);
    checked.insert(key.to_owned(), (std::time::Instant::now(), etag));
}

pub(super) fn forget(app: &App, key: &str) {
    state(app).proxies.checked.lock().remove(key);
}

pub(super) fn missing(app: &Arc<App>, key: &str, previous: Option<&str>) {
    // An old in-flight read must not invalidate a newer confirmed generation.
    if let Some(current) = kept(app, key).flatten() {
        if Some(current.as_str()) != previous {
            return;
        }
    }
    if kept(app, key) != Some(None) {
        record(app, key, None);
        app.media.preview_landed(key);
    }
    repair_proxy(app, key);
}

pub(super) fn current(app: &App, key: &str, etag: &str) -> bool {
    kept(app, key).is_none_or(|known| known.as_deref() == Some(etag))
}

pub(super) fn changed(app: &App, key: &str, previous: Option<&str>) {
    let mut checked = state(app).proxies.checked.lock();
    if checked.get(key).and_then(|(_, etag)| etag.as_deref()) == previous {
        checked.remove(key);
    }
}

pub(super) async fn generation(app: &Arc<App>, key: &str) -> Result<Option<String>, String> {
    if let Some(checked) = kept(app, key) {
        return Ok(checked);
    }
    let gate = {
        let mut checking = state(app).proxies.checking.lock();
        checking.retain(|_, gate| gate.strong_count() > 0);
        checking
            .get(key)
            .and_then(std::sync::Weak::upgrade)
            .unwrap_or_else(|| {
                let gate = Arc::new(tokio::sync::Mutex::new(()));
                checking.insert(key.to_owned(), Arc::downgrade(&gate));
                gate
            })
    };
    let _held = gate.lock().await;
    if let Some(checked) = kept(app, key) {
        return Ok(checked);
    }
    match app
        .cloud
        .head(key)
        .await
        .map_err(|err| err.message().to_owned())?
    {
        Some(head) => {
            let etag = head.etag.ok_or("R2 gave no ETag for the proxy")?;
            record(app, key, Some(etag.clone()));
            Ok(Some(etag))
        }
        None => {
            missing(app, key, None);
            Ok(None)
        }
    }
}

pub(crate) fn block_cache_key(app: &App, key: &str) -> String {
    match kept(app, key).flatten() {
        Some(etag) => versioned(key, &etag),
        None => key.to_owned(),
    }
}

pub(super) fn versioned(key: &str, etag: &str) -> String {
    format!("{key}#{etag}")
}

pub(crate) fn repair_proxy(app: &Arc<App>, key: &str) {
    let mut repairs = state(app).proxies.repairs.lock();
    repairs.retain(|_, (at, running)| *running || at.elapsed() < REPAIR_AGAIN);
    if repairs.contains_key(key) {
        return;
    }
    let users = app.store.proxy_users(key);
    let Some((project, media)) = users
        .into_iter()
        .find(|(id, _)| crate::refetch::proxy_writer(app, id))
    else {
        return;
    };
    repairs.insert(key.to_owned(), (std::time::Instant::now(), true));
    let (app, key) = (Arc::clone(app), key.to_owned());
    tokio::spawn(async move {
        // Let the previous repair's download, encode and upload finish before taking more of the playback machine.
        let _turn = state(&app).proxies.slot.lock().await;
        crate::refetch::restore_proxy(&app, &project, &media, &key).await;
        if let Some(attempt) = state(&app).proxies.repairs.lock().get_mut(&key) {
            *attempt = (std::time::Instant::now(), false);
        }
    });
}

pub(super) fn missing_recently(app: &App, key: &str) -> bool {
    kept(app, key) == Some(None)
}

pub(super) async fn fallback(
    app: &Arc<App>,
    method: &Method,
    headers: &HeaderMap,
    key: &str,
    cloud: Option<&CloudCopy>,
) -> Option<Response> {
    let original = cloud.map(|cloud| cloud.original.clone()).or_else(|| {
        app.store
            .proxy_users(key)
            .into_iter()
            .find_map(|(_, media)| media.cloud.map(|copy| copy.original))
    })?;
    if original == key
        || is_footage_proxy(&original)
        || !valid_key(&original)
        || !previewable(&original)
    {
        return None;
    }
    let cache = app.store.cache_dir();
    let copy = original.clone();
    let local = tokio::task::spawn_blocking(move || {
        local_original(&cache, &copy, false).or_else(|| {
            let whole = local_path(&cache, &copy);
            is_file(&whole).then_some(whole)
        })
    })
    .await
    .ok()
    .flatten();
    if let Some(local) = local {
        return Some(crate::http::files::serve_file(method, headers, local).await);
    }
    if missing_recently(app, &original) {
        return None;
    }
    let answer = stream_object(app, method, headers, &original).await?;
    if answer.status() == StatusCode::NOT_FOUND {
        record(app, &original, None);
    }
    Some(answer)
}
