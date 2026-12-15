//! A project's research on this machine (research.ts, the part its routes need): images found by search, kept in
//! `<home>/research/<project>/` (`index.json`, each image named by its hash and hard-linked from the pool,
//! `<home>/research/.images/`) for the person to review, and the articles saved for the case (`articles.json`).
//!
//! An image search is Bing's HTML, read over plain HTTP from this machine; stock libraries are left out, and an image
//! is kept only when it's a real JPEG, PNG or WebP at least 360 px on its short side. Images are fetched only from
//! public addresses (net_guard.ts): never this machine or its network, each redirect checked the same way. One
//! collection runs per project at a time. A found image kept goes into the project's media bin, named by its
//! caption; one found on another Mac is taken from the cloud first (research_cloud.rs).
//!
//! `use_search` points the search at a test's own server (and lets images come from it).

use std::collections::HashSet;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::files::write_atomic;
use crate::{diag, App};

/// Smaller than this on its short side isn't worth a look (thumbnails, icons).
const MIN_SIDE: u32 = 360;
const MAX_BYTES: usize = 25_000_000;
/// Bing's pages of image results.
const PAGE: usize = 35;
const MAX_REDIRECTS: usize = 5;
const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36";
const STOCK: [&str; 17] = [
    "dreamstime",
    "shutterstock",
    "alamy",
    "gettyimages",
    "istockphoto",
    "depositphotos",
    "123rf",
    "stock.adobe",
    "adobestock",
    "pond5",
    "bigstockphoto",
    "canstockphoto",
    "vectorstock",
    "freepik",
    "pexels",
    "unsplash",
    "pixabay",
];

/// The search's address while a test points it at its own server.
static SEARCH: LazyLock<RwLock<Option<String>>> = LazyLock::new(RwLock::default);

/// Points image search at `base` (a test's server, whose images may then be fetched), or back at Bing.
pub fn use_search(base: Option<String>) {
    *SEARCH.write() = base;
}

/// Collections in progress, by project.
#[derive(Default)]
pub struct Research {
    collecting: Mutex<HashSet<String>>,
}

impl Research {
    pub fn collecting(&self, project: &str) -> bool {
        self.collecting.lock().contains(project)
    }
}

pub fn dir(home: &Path, project: &str) -> PathBuf {
    home.join("research").join(project)
}

fn read_list(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| match value {
            Value::Array(list) => Some(list),
            _ => None,
        })
        .unwrap_or_default()
}

fn is_item(item: &Value) -> bool {
    ["id", "file", "title", "page", "image", "query", "status"]
        .iter()
        .all(|key| item.get(*key).is_some_and(Value::is_string))
        && ["width", "height"]
            .iter()
            .all(|key| item.get(*key).is_some_and(Value::is_u64))
        && item
            .get("media")
            .is_none_or(|media| media.is_null() || media.is_string())
}

/// An item as it's always been written: `media` only once there is one.
fn shown_item(item: &Value) -> Value {
    let mut out = Map::new();
    for key in [
        "id", "file", "width", "height", "title", "page", "image", "query", "status",
    ] {
        out.insert(
            key.to_owned(),
            item.get(key).cloned().unwrap_or(Value::Null),
        );
    }
    if let Some(media) = item.get("media").filter(|media| media.is_string()) {
        out.insert("media".to_owned(), media.clone());
    }
    Value::Object(out)
}

/// The project's found images.
pub fn items(home: &Path, project: &str) -> Vec<Value> {
    let list = read_list(&dir(home, project).join("index.json"));
    if list.iter().all(is_item) {
        list.iter().map(shown_item).collect()
    } else {
        Vec::new()
    }
}

fn write_index(home: &Path, project: &str, found: &[Value]) -> Result<(), String> {
    let shown: Vec<Value> = found.iter().map(shown_item).collect();
    let text = serde_json::to_string_pretty(&shown).map_err(|error| error.to_string())?;
    let folder = dir(home, project);
    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    write_atomic(&folder.join("index.json"), text.as_bytes()).map_err(|error| error.to_string())
}

fn is_article(article: &Value) -> bool {
    ["id", "url", "title", "outlet", "summary", "text"]
        .iter()
        .all(|key| article.get(*key).is_some_and(Value::is_string))
        && article
            .get("published")
            .is_none_or(|published| published.is_null() || published.is_string())
}

/// The articles saved for the case.
pub fn articles(home: &Path, project: &str) -> Vec<Value> {
    let list = read_list(&dir(home, project).join("articles.json"));
    if !list.iter().all(is_article) {
        return Vec::new();
    }
    list.iter()
        .map(|article| {
            let mut out = Map::new();
            for key in ["id", "url", "title", "outlet"] {
                out.insert(
                    key.to_owned(),
                    article.get(key).cloned().unwrap_or(Value::Null),
                );
            }
            if let Some(published) = article
                .get("published")
                .filter(|published| published.is_string())
            {
                out.insert("published".to_owned(), published.clone());
            }
            for key in ["summary", "text"] {
                out.insert(
                    key.to_owned(),
                    article.get(key).cloned().unwrap_or(Value::Null),
                );
            }
            Value::Object(out)
        })
        .collect()
}

/// Changes one item (its status, the media it became).
pub fn update(
    home: &Path,
    project: &str,
    id: &str,
    change: impl FnOnce(&mut Map<String, Value>),
) -> Result<Value, String> {
    let mut index = items(home, project);
    let item = index
        .iter_mut()
        .find(|own| own.get("id").and_then(Value::as_str) == Some(id))
        .ok_or_else(|| format!("no found image {id}"))?;
    if let Value::Object(fields) = item {
        change(fields);
    }
    let changed = shown_item(item);
    write_index(home, project, &index)?;
    Ok(changed)
}

// ---------------------------------------------------------------------------
// Fetching from the web, never this machine.

/// Whether `ip` is somewhere a public page can't be: this machine, its network, link-local, multicast, reserved.
pub fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            a == 0
                || a == 10
                || a == 127
                || a >= 224
                || (a == 100 && (64..=127).contains(&b))
                || (a == 169 && b == 254)
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && b == 168)
                || (a == 192 && b == 0 && (c == 0 || c == 2))
                || (a == 198 && (b == 18 || b == 19))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_private(IpAddr::V4(v4));
            }
            let first = v6.segments().first().copied().unwrap_or(0);
            v6.is_unspecified()
                || v6.is_loopback()
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80
                || (first & 0xff00) == 0xff00
        }
    }
}

/// Whether `url` may be fetched: http(s) on the usual ports, every address its name gives public.
async fn public(url: &reqwest::Url) -> Result<(), String> {
    if SEARCH.read().is_some() {
        return Ok(());
    }
    if !matches!(url.scheme(), "http" | "https") {
        return Err("only http and https pages can be read".to_owned());
    }
    if !matches!(url.port(), None | Some(80 | 443)) {
        return Err("only the usual web ports can be read".to_owned());
    }
    let host = url.host_str().ok_or("that address has no host")?;
    let port = url.port_or_known_default().unwrap_or(443);
    let found: Vec<std::net::SocketAddr> =
        tokio::net::lookup_host((host.trim_matches(['[', ']']), port))
            .await
            .map_err(|error| format!("{host} couldn't be found: {error}"))?
            .collect();
    if found.is_empty() || found.iter().any(|address| is_private(address.ip())) {
        return Err(format!("{host} isn't a public address"));
    }
    Ok(())
}

static CLIENT: LazyLock<Option<reqwest::Client>> = LazyLock::new(|| {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()
});

/// GETs a public address, each redirect checked.
pub(crate) async fn fetch(
    url: &str,
    referer: Option<&str>,
    wait: Duration,
) -> Result<reqwest::Response, String> {
    let client = CLIENT.as_ref().ok_or("no web client")?;
    let mut current = reqwest::Url::parse(url).map_err(|error| error.to_string())?;
    for _ in 0..=MAX_REDIRECTS {
        public(&current).await?;
        let mut ask = client
            .get(current.clone())
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .timeout(wait);
        if let Some(referer) = referer.filter(|referer| !referer.is_empty()) {
            ask = ask.header(reqwest::header::REFERER, referer);
        }
        let answer = ask
            .send()
            .await
            .map_err(|error| crate::service::words(&error))?;
        let location = answer
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        match location {
            Some(next) if answer.status().is_redirection() => {
                current = current.join(&next).map_err(|error| error.to_string())?;
            }
            _ => return Ok(answer),
        }
    }
    Err("too many redirects".to_owned())
}

fn host_of(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|url| {
            url.host_str()
                .map(|host| host.trim_start_matches("www.").to_lowercase())
        })
        .unwrap_or_default()
}

/// Whether a hit (its image or page) comes from a stock library.
pub fn is_stock(image: &str, page: &str) -> bool {
    [image, page].iter().any(|url| {
        let host = format!("{}.", host_of(url));
        STOCK.iter().any(|stock| {
            host.starts_with(&format!("{stock}.")) || host.contains(&format!(".{stock}."))
        })
    })
}

fn decode_entities(text: &str) -> String {
    text.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// One image result: (image, page, title).
pub type Hit = (String, String, String);

/// The image results on a Bing images page: their `m` attributes.
pub fn image_hits(page: &str) -> Vec<Hit> {
    page.split("class=\"iusc\"")
        .skip(1)
        .filter_map(|block| {
            let tag = block.split('>').next().unwrap_or("");
            let rest = tag.get(tag.find(" m=\"")? + 4..)?;
            let raw = decode_entities(rest.get(..rest.find('"')?)?);
            let meta: Value = serde_json::from_str(&raw).ok()?;
            let field = |name: &str| meta.get(name).and_then(Value::as_str).map(str::to_owned);
            let image = field("murl").filter(|image| image.starts_with("http"))?;
            Some((
                image,
                field("purl").unwrap_or_default(),
                field("t").unwrap_or_default(),
            ))
        })
        .collect()
}

/// What an image search finds for `query`: at most `per_query` hits, stock libraries left out.
pub async fn image_search(query: &str, per_query: usize) -> Result<Vec<Hit>, String> {
    let base = SEARCH
        .read()
        .clone()
        .unwrap_or_else(|| "https://www.bing.com".to_owned());
    let mut hits: Vec<Hit> = Vec::new();
    let mut first = 1;
    while hits.len() < per_query {
        let encoded = crate::writer::encode(query);
        let url = if first == 1 {
            format!("{base}/images/search?q={encoded}&first=1")
        } else {
            format!("{base}/images/async?q={encoded}&first={first}&count={PAGE}&mmasync=1")
        };
        let page = match fetch(&url, None, Duration::from_secs(20)).await {
            Ok(answer) => answer
                .text()
                .await
                .map_err(|error| crate::service::words(&error))?,
            Err(_) => {
                tokio::time::sleep(Duration::from_secs(5)).await;
                fetch(&url, None, Duration::from_secs(20))
                    .await?
                    .text()
                    .await
                    .map_err(|error| crate::service::words(&error))?
            }
        };
        let found = image_hits(&page);
        if found.is_empty() {
            break;
        }
        hits.extend(found);
        first += PAGE;
    }
    Ok(hits
        .into_iter()
        .filter(|(image, page, _)| !is_stock(image, page))
        .take(per_query)
        .collect())
}

fn u16_at(bytes: &[u8], at: usize, big: bool) -> Option<u32> {
    let pair: [u8; 2] = bytes.get(at..at + 2)?.try_into().ok()?;
    Some(u32::from(if big {
        u16::from_be_bytes(pair)
    } else {
        u16::from_le_bytes(pair)
    }))
}

fn u32_at(bytes: &[u8], at: usize, big: bool) -> Option<u32> {
    let four: [u8; 4] = bytes.get(at..at + 4)?.try_into().ok()?;
    Some(if big {
        u32::from_be_bytes(four)
    } else {
        u32::from_le_bytes(four)
    })
}

fn byte(bytes: &[u8], at: usize) -> u32 {
    bytes.get(at).copied().map_or(0, u32::from)
}

/// PNG, JPEG or WebP dimensions read from the bytes.
pub fn image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let sized = |w: u32, h: u32| (w > 0 && h > 0).then_some((w, h));
    if bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47]) && bytes.len() >= 24 {
        return sized(u32_at(bytes, 16, true)?, u32_at(bytes, 20, true)?);
    }
    if bytes.len() >= 30 && bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        match bytes.get(12..16)? {
            b"VP8X" => {
                let w = 1 + (byte(bytes, 24) | (byte(bytes, 25) << 8) | (byte(bytes, 26) << 16));
                let h = 1 + (byte(bytes, 27) | (byte(bytes, 28) << 8) | (byte(bytes, 29) << 16));
                return sized(w, h);
            }
            b"VP8 " if bytes.get(23..26) == Some(&[0x9d, 0x01, 0x2a]) => {
                return sized(
                    u16_at(bytes, 26, false)? & 0x3fff,
                    u16_at(bytes, 28, false)? & 0x3fff,
                );
            }
            b"VP8L" if bytes.get(20) == Some(&0x2f) => {
                let bits = u32_at(bytes, 21, false)?;
                return sized((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1);
            }
            _ => {}
        }
    }
    if bytes.starts_with(&[0xff, 0xd8]) {
        let mut at = 2;
        while at + 3 < bytes.len() {
            if bytes.get(at) != Some(&0xff) {
                break;
            }
            while bytes.get(at) == Some(&0xff) {
                at += 1;
            }
            let Some(&marker) = bytes.get(at) else {
                break;
            };
            at += 1;
            if marker == 0xd9 || marker == 0xda {
                break;
            }
            if marker == 0x01 || (0xd0..=0xd8).contains(&marker) {
                continue;
            }
            let Some(length) = u16_at(bytes, at, true) else {
                break;
            };
            let length = usize::try_from(length).unwrap_or(0);
            if length < 2 || at + length > bytes.len() {
                break;
            }
            if (0xc0..=0xcf).contains(&marker)
                && ![0xc4, 0xc8, 0xcc].contains(&marker)
                && at + 6 < bytes.len()
            {
                return sized(u16_at(bytes, at + 5, true)?, u16_at(bytes, at + 3, true)?);
            }
            at += length;
        }
    }
    None
}

/// Writes an image once into the pool and links it into the project's folder (else the folder keeps a copy).
fn link_pooled(folder: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    let pool = folder
        .parent()
        .map_or_else(|| folder.join(".images"), |root| root.join(".images"));
    let pooled = pool.join(name);
    let path = folder.join(name);
    if !pooled.exists() {
        std::fs::create_dir_all(&pool)?;
        write_atomic(&pooled, bytes)?;
    }
    match std::fs::hard_link(&pooled, &path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(_) => std::fs::write(&path, bytes),
    }
}

/// Downloads one found image into `folder`, if it's a real image big enough to use.
pub async fn download(folder: &Path, (image, page, title): &Hit, query: &str) -> Option<Value> {
    let answer = fetch(image, Some(page), Duration::from_secs(25))
        .await
        .ok()?;
    if answer.status().as_u16() != 200
        || answer
            .content_length()
            .is_some_and(|length| length > MAX_BYTES as u64)
    {
        return None;
    }
    let bytes = answer.bytes().await.ok()?;
    if bytes.len() > MAX_BYTES || bytes.len() < 12 {
        return None;
    }
    let extension = if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        "jpg"
    } else if bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47]) {
        "png"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "webp"
    } else {
        return None;
    };
    let digest = Sha256::digest(&bytes);
    let id: String = digest
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let name = format!("{id}.{extension}");
    let path = folder.join(&name);
    if !path.exists() {
        let (folder, name, bytes) = (folder.to_path_buf(), name.clone(), bytes.clone());
        tokio::task::spawn_blocking(move || link_pooled(&folder, &name, &bytes))
            .await
            .ok()?
            .ok()?;
    }
    let (width, height) = image_dimensions(&bytes)?;
    if width.min(height) < MIN_SIDE {
        let _ = std::fs::remove_file(&path);
        return None;
    }
    Some(json!({
        "id": id,
        "file": path.to_string_lossy(),
        "width": width,
        "height": height,
        "title": title,
        "page": page,
        "image": image,
        "query": query,
        "status": "new",
    }))
}

pub(crate) async fn store_hits(
    home: &Path,
    project: &str,
    query: &str,
    hits: Vec<Hit>,
) -> Result<(usize, usize, usize), String> {
    let folder = dir(home, project);
    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    let (mut added, mut had, mut failed) = (0, 0, 0);
    for batch in hits.chunks(8) {
        let found =
            futures_util::future::join_all(batch.iter().map(|hit| download(&folder, hit, query)))
                .await;
        let mut index = items(home, project);
        for item in found {
            let Some(item) = item else {
                failed += 1;
                continue;
            };
            let known = index.iter().any(|own| {
                own.get("id") == item.get("id") || own.get("image") == item.get("image")
            });
            if known {
                had += 1;
            } else {
                index.push(item);
                added += 1;
            }
        }
        write_index(home, project, &index)?;
    }
    Ok((added, had, failed))
}

async fn collect_inner(
    home: &Path,
    project: &str,
    queries: &[String],
    per_query: usize,
) -> Result<(usize, usize, usize), String> {
    let seen: HashSet<String> = items(home, project)
        .iter()
        .flat_map(|item| {
            ["id", "image"]
                .iter()
                .filter_map(|key| item.get(*key).and_then(Value::as_str).map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .collect();
    let (mut added, mut had, mut failed, mut missed) = (0, 0, 0, 0);
    let mut last_error = String::new();
    for batch in queries.chunks(3) {
        let results = futures_util::future::join_all(batch.iter().map(|query| async {
            let hits = image_search(query, per_query).await?;
            let before = hits.len();
            let fresh: Vec<Hit> = hits
                .into_iter()
                .filter(|(image, _, _)| !seen.contains(image))
                .collect();
            let known = before - fresh.len();
            let (n, already, broken) = store_hits(home, project, query, fresh).await?;
            Ok::<_, String>((n, known + already, broken))
        }))
        .await;
        for result in results {
            match result {
                Ok((n, a, b)) => {
                    added += n;
                    had += a;
                    failed += b;
                }
                Err(error) => {
                    last_error = error;
                    missed += 1;
                }
            }
        }
    }
    if missed == queries.len() && !last_error.is_empty() {
        return Err(last_error);
    }
    if missed > 0 {
        diag::warn(
            "research",
            &format!("{project}: {missed} of {} image searches failed ({last_error}); the others' pictures are kept", queries.len()),
        );
    }
    Ok((added, had, failed))
}

/// Searches each query's images and adds the new ones to the project's review: (added, already had, failed).
pub async fn collect(
    app: &App,
    project: &str,
    queries: &[String],
    per_query: usize,
) -> Result<(usize, usize, usize), String> {
    if !app.research.collecting.lock().insert(project.to_owned()) {
        return Err("already collecting images for this project; wait for it to finish".to_owned());
    }
    let done = collect_inner(app.store.home(), project, queries, per_query).await;
    app.research.collecting.lock().remove(project);
    done
}

/// Marks a found image new, kept or rejected; kept, it goes into the media bin, named after its caption.
pub async fn review_found(
    app: &Arc<App>,
    id: &str,
    item: &str,
    status: &str,
    origin: &str,
) -> Result<Value, String> {
    let home = app.store.home().to_path_buf();
    let found = items(&home, id)
        .into_iter()
        .find(|own| own.get("id").and_then(Value::as_str) == Some(item))
        .ok_or("no such found image")?;
    let mut media = found
        .get("media")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if status == "kept" && media.is_none() {
        let file = PathBuf::from(found.get("file").and_then(Value::as_str).unwrap_or(""));
        let path = crate::research_cloud::image(app, &file).await?;
        let (app_import, id_import, origin_import) =
            (Arc::clone(app), id.to_owned(), origin.to_owned());
        let imported = crate::routes::blocking(move || {
            crate::import::import_paths(
                &app_import,
                &id_import,
                &[path.to_string_lossy().into_owned()],
                false,
                &origin_import,
            )
        })
        .await
        .map_err(|error| error.message)??;
        let Some(media_id) = imported.added.first().cloned() else {
            return Err(format!(
                "couldn't add it to the media bin: {:?}",
                imported.errors
            ));
        };
        let name: String = found
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(80)
            .collect();
        if !name.trim().is_empty() {
            let wanted = media_id.clone();
            app.store.update(id, origin, |project| {
                if let Some(own) = project
                    .media
                    .iter_mut()
                    .find(|candidate| candidate.id == wanted)
                {
                    own.name = name;
                }
                Ok(())
            })?;
        }
        media = Some(media_id);
    }
    update(&home, id, item, |own| {
        own.insert("status".to_owned(), json!(status));
        match &media {
            Some(media) => own.insert("media".to_owned(), json!(media)),
            None => own.remove("media"),
        };
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bing_hits_and_stock() {
        let page = r##"<a class="iusc" m="{&quot;murl&quot;:&quot;https://news.example.com/a.jpg&quot;,&quot;purl&quot;:&quot;https://news.example.com/story&quot;,&quot;t&quot;:&quot;A photo&quot;}" href="#">"##;
        assert_eq!(
            image_hits(page),
            vec![(
                "https://news.example.com/a.jpg".to_owned(),
                "https://news.example.com/story".to_owned(),
                "A photo".to_owned()
            )]
        );
        assert!(is_stock("https://www.shutterstock.com/x.jpg", ""));
        assert!(!is_stock(
            "https://news.example.com/x.jpg",
            "https://news.example.com/"
        ));
    }

    #[test]
    fn private_addresses() {
        assert!(is_private("127.0.0.1".parse().unwrap()));
        assert!(is_private("192.168.1.4".parse().unwrap()));
        assert!(is_private("::1".parse().unwrap()));
        assert!(!is_private("192.0.66.1".parse().unwrap()));
        assert!(!is_private("8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn png_dimensions() {
        let mut png = vec![
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
        ];
        png.extend(640_u32.to_be_bytes());
        png.extend(480_u32.to_be_bytes());
        assert_eq!(image_dimensions(&png), Some((640, 480)));
    }
}
