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

use crate::fields::{Fields as _, ObjectField as _};
use std::collections::HashSet;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::files::write_atomic;
use crate::{diag, App, ResultMessage};

/// Smaller than this on its short side isn't worth a look (thumbnails, icons).
const MIN_SIDE: u32 = 360;
const MAX_BYTES: usize = 25_000_000;
/// Bing's pages of image results.
const PAGE: usize = 35;
const MAX_REDIRECTS: usize = 5;
pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36";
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

struct Collection<'a>(&'a Research, &'a str);

impl Drop for Collection<'_> {
    fn drop(&mut self) {
        self.0.collecting.lock().remove(self.1);
    }
}

impl Research {
    fn begin<'a>(&'a self, project: &'a str) -> Result<Collection<'a>, String> {
        if !self.collecting.lock().insert(project.to_owned()) {
            return Err(
                "already collecting images for this project; wait for it to finish".to_owned(),
            );
        }
        Ok(Collection(self, project))
    }

    pub fn collecting(&self, project: &str) -> bool {
        self.collecting.lock().contains(project)
    }
}

pub fn dir(home: &Path, project: &str) -> PathBuf {
    home.join("research").join(project)
}

/// Edit in place so a row from a newer version (or an unreadable one)
/// survives changes to other rows. The boolean says whether to publish.
pub(crate) fn edit_list<T>(
    path: &Path,
    change: impl FnOnce(&mut Vec<Value>) -> Result<(T, bool), String>,
) -> Result<T, String> {
    let lock = crate::files::state_lock(path);
    let _held = lock.lock();
    let mut rows = match crate::files::read_state(path)? {
        Some(Value::Array(rows)) => rows,
        None => Vec::new(),
        Some(_) => {
            return Err(format!(
                "Expected a list in {}. Left it unchanged.",
                path.display()
            ))
        }
    };
    let (result, changed) = change(&mut rows)?;
    if changed {
        crate::files::write_json(path, &rows).or_message()?;
    }
    Ok(result)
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

fn shown(mut row: Value, keys: &[&str]) -> Value {
    if let Some(fields) = row.as_object_mut() {
        fields.retain(|key, value| !value.is_null() && keys.contains(&key.as_str()));
    }
    row
}

fn shown_item(row: Value) -> Value {
    shown(
        row,
        &[
            "id", "file", "width", "height", "title", "page", "image", "query", "status", "media",
        ],
    )
}

/// The project's found images. One unreadable row shouldn't hide the review.
pub fn items(home: &Path, project: &str) -> Vec<Value> {
    let path = dir(home, project).join("index.json");
    crate::files::optional_json::<Vec<Value>>(path)
        .unwrap_or_default()
        .into_iter()
        .filter(is_item)
        .map(shown_item)
        .collect()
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
    let path = dir(home, project).join("articles.json");
    crate::files::optional_json::<Vec<Value>>(path)
        .unwrap_or_default()
        .into_iter()
        .filter(is_article)
        .map(|row| {
            shown(
                row,
                &[
                    "id",
                    "url",
                    "title",
                    "outlet",
                    "published",
                    "summary",
                    "text",
                ],
            )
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
    edit_list(&dir(home, project).join("index.json"), |index| {
        let item = index
            .iter_mut()
            .find(|v| v.string("id") == Some(id) && is_item(v))
            .ok_or_else(|| format!("no found image {id}"))?;
        if let Some(fields) = item.as_object_mut() {
            change(fields);
        }
        Ok((shown_item(item.clone()), true))
    })
}

/// Reject only unreviewed pictures. Check the status under the same
/// lock as the update, so an agent cannot reverse the person's choice.
pub fn reject(home: &Path, project: &str, ids: &[String]) -> Result<usize, String> {
    let mut wanted: HashSet<_> = ids.iter().map(String::as_str).collect();
    if wanted.is_empty() {
        return Ok(0);
    }
    edit_list(&dir(home, project).join("index.json"), |rows| {
        let mut count = 0;
        for row in rows {
            if row.string("status") == Some("new") && is_item(row) && wanted.remove(row.text("id"))
            {
                row.put_if_object("status", json!("rejected"));
                count += 1;
            }
        }
        Ok((count, count > 0))
    })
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
            // The well-known NAT64 prefix embeds the destination IPv4 address.
            if let [0x64, 0xff9b, 0, 0, 0, 0, hi, lo] = v6.segments() {
                return is_private(IpAddr::V4(((u32::from(hi) << 16) | u32::from(lo)).into()));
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

pub(crate) fn mock_origin(url: &reqwest::Url) -> bool {
    SEARCH
        .read()
        .as_deref()
        .and_then(|base| reqwest::Url::parse(base).ok())
        .is_some_and(|base| base.origin() == url.origin())
}

/// Use the checked addresses for the actual connection, even when DNS changes between
/// the check and the request. Redirects get their own check and client.
pub(crate) async fn public_client(url: &reqwest::Url) -> Result<reqwest::Client, String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err("only http and https pages can be read".to_owned());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("give the page's own address without a sign-in".to_owned());
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none());
    let host = url.host_str().ok_or("that address has no host")?;
    if mock_origin(url) {
        return client.build().or_message();
    }
    if !matches!(url.port(), None | Some(80 | 443)) {
        return Err("only the usual web ports can be read".to_owned());
    }
    let name = host.trim_end_matches('.');
    if name.is_empty()
        || name == "localhost"
        || [".local", ".localhost", ".internal", ".lan", ".home.arpa"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
    {
        return Err(format!("{host} isn't a public address"));
    }
    let port = url.port_or_known_default().unwrap_or(443);
    let found: Vec<std::net::SocketAddr> =
        tokio::net::lookup_host((host.trim_matches(['[', ']']), port))
            .await
            .map_err(|error| format!("{host} couldn't be found: {error}"))?
            .collect();
    if found.is_empty() || found.iter().any(|address| is_private(address.ip())) {
        return Err(format!("{host} isn't a public address"));
    }
    client.resolve_to_addrs(host, &found).build().or_message()
}

/// GETs a public address, each redirect checked.
pub(crate) async fn fetch(
    url: &str,
    referer: Option<&str>,
    wait: Duration,
) -> Result<reqwest::Response, String> {
    let mut current = reqwest::Url::parse(url).or_message()?;
    for _ in 0..=MAX_REDIRECTS {
        let client = tokio::time::timeout(wait, public_client(&current))
            .await
            .map_err(|_| "web address lookup timed out")??;
        let mut ask = client
            .get(current.clone())
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .timeout(wait);
        if let Some(referer) = referer.filter(|referer| !referer.is_empty()) {
            ask = ask.header(reqwest::header::REFERER, referer);
        }
        let answer = ask.send().await.map_err(crate::service::request_error)?;
        let location = answer
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        match location {
            Some(next) if answer.status().is_redirection() => {
                current = current.join(&next).or_message()?;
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
            let field = |name: &str| meta.owned_string(name);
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
        let encoded = crate::script::encode(query);
        let url = if first == 1 {
            format!("{base}/images/search?q={encoded}&first=1")
        } else {
            format!("{base}/images/async?q={encoded}&first={first}&count={PAGE}&mmasync=1")
        };
        let page = match fetch(&url, None, Duration::from_secs(20)).await {
            Ok(answer) => answer.text().await.map_err(crate::service::request_error)?,
            Err(_) => {
                tokio::time::sleep(Duration::from_secs(5)).await;
                fetch(&url, None, Duration::from_secs(20))
                    .await?
                    .text()
                    .await
                    .map_err(crate::service::request_error)?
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

/// Deduplicate legacy research images and remove old, unreferenced pool entries.
/// Never follow a project or pool symlink, or replace a file based on its name alone.
#[cfg(unix)]
pub(crate) fn prune_pool(home: &Path, now: u64) -> u64 {
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    fn folder(path: &Path) -> bool {
        path.symlink_metadata().is_ok_and(|meta| meta.is_dir())
    }

    let root = home.join("research");
    let pool = root.join(".images");
    if !folder(&root) {
        return 0;
    }
    let mut freed = 0;
    for project in fs::read_dir(&root).into_iter().flatten().flatten() {
        if project.file_name().to_string_lossy().starts_with('.') || !folder(&project.path()) {
            continue;
        }
        for file in fs::read_dir(project.path()).into_iter().flatten().flatten() {
            let name = file.file_name();
            if !crate::research_cloud::is_image(&name.to_string_lossy()) {
                continue;
            }
            let path = file.path();
            let Ok(meta) = path.symlink_metadata() else {
                continue;
            };
            if !meta.is_file() || meta.len() > MAX_BYTES as u64 {
                continue;
            }
            if fs::create_dir(&pool).is_err() && !folder(&pool) {
                return freed;
            }
            let pooled = pool.join(&name);
            let Ok(other) = pooled.symlink_metadata() else {
                let _ = fs::hard_link(&path, &pooled);
                continue;
            };
            if !other.is_file()
                || other.len() != meta.len()
                || (other.dev(), other.ino()) == (meta.dev(), meta.ino())
            {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else { continue };
            if !fs::read(&pooled).is_ok_and(|copy| copy == bytes) {
                continue;
            }
            let temp = path.with_extension(format!(
                "pool-{}-{}",
                std::process::id(),
                crate::files::next_file_id()
            ));
            if fs::hard_link(&pooled, &temp).is_err() {
                continue;
            }
            if fs::rename(&temp, &path).is_err() {
                let _ = fs::remove_file(temp);
            } else if meta.nlink() == 1 {
                freed += meta.len();
            }
        }
    }
    if folder(&pool) {
        for file in fs::read_dir(&pool).into_iter().flatten().flatten() {
            if !crate::research_cloud::is_image(&file.file_name().to_string_lossy()) {
                continue;
            }
            let path = file.path();
            let Ok(meta) = path.symlink_metadata() else {
                continue;
            };
            if meta.is_file()
                && meta.nlink() == 1
                && now.saturating_sub((meta.mtime().max(0) as u64).saturating_mul(1000))
                    >= 3_600_000
                && fs::remove_file(path).is_ok()
            {
                freed += meta.len();
            }
        }
    }
    freed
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
    if answer.status().as_u16() != 200 {
        return None;
    }
    let bytes = crate::service::read_at_most(answer, MAX_BYTES, "image too large")
        .await
        .ok()?;
    if bytes.len() < 12 {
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
    let (width, height) = image_dimensions(&bytes)?;
    if width.min(height) < MIN_SIDE {
        return None;
    }
    let digest = Sha256::digest(&bytes);
    let id: String = crate::ids::hex_prefix(&digest, 8);
    let name = format!("{id}.{extension}");
    let path = folder.join(&name);
    if !path.exists() {
        let (folder, name, bytes) = (folder.to_path_buf(), name.clone(), bytes);
        crate::spawn_blocking(move || link_pooled(&folder, &name, &bytes))
            .await
            .ok()?
            .ok()?;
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
    tokio::fs::create_dir_all(&folder).await.or_message()?;
    let (mut added, mut had, mut failed) = (0, 0, 0);
    for batch in hits.chunks(8) {
        let found =
            futures_util::future::join_all(batch.iter().map(|hit| download(&folder, hit, query)))
                .await;
        let path = folder.join("index.json");
        let (fresh, known, broken) = crate::tool_work(move || {
            edit_list(&path, |index| {
                let (mut fresh, mut had, mut failed) = (0, 0, 0);
                for item in found {
                    let Some(item) = item else {
                        failed += 1;
                        continue;
                    };
                    if index.iter().any(|own| {
                        own.get("id") == item.get("id") || own.get("image") == item.get("image")
                    }) {
                        had += 1;
                    } else {
                        index.push(item);
                        fresh += 1;
                    }
                }
                Ok(((fresh, had, failed), fresh > 0))
            })
        })
        .await?;
        added += fresh;
        had += known;
        failed += broken;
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
                .filter_map(|key| item.owned_string(key))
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
        diag::warn!("research", "{project}: {missed} of {} image searches failed ({last_error}); the others' pictures are kept", queries.len());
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
    let _guard = app.research.begin(project)?;
    collect_inner(app.store.home(), project, queries, per_query).await
}

/// Marks a found image new, kept or rejected; kept, it goes into the media bin, named after its caption.
pub async fn review_found(
    app: &Arc<App>,
    id: &str,
    item: &str,
    status: &str,
    origin: &str,
) -> Result<Value, String> {
    // Two simultaneous "keep" actions must not both import the same image.
    static REVIEWS: LazyLock<crate::keyed_locks::KeyedLocks<(PathBuf, String)>> =
        LazyLock::new(Default::default);
    let home = app.store.home().to_path_buf();
    let _held = REVIEWS.lock((dir(&home, id), item.to_owned())).await;
    let (read, project, wanted) = (home.clone(), id.to_owned(), item.to_owned());
    let found = crate::blocking(move || {
        items(&read, &project)
            .into_iter()
            .find(|own| own.string("id") == Some(wanted.as_str()))
    })
    .await?
    .ok_or("no such found image")?;
    let mut media = found.owned_string("media");
    if status == "kept" && media.is_none() {
        let file = PathBuf::from(found.text("file"));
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
        .await??;
        let Some(media_id) = imported.added.first().cloned() else {
            return Err(format!(
                "couldn't add it to the media bin: {:?}",
                imported.errors
            ));
        };
        let name: String = found.text("title").chars().take(80).collect();
        if !name.trim().is_empty() {
            let wanted = media_id.clone();
            app.store.update(id, origin, |project| {
                if let Some(own) = project.media_mut(&wanted) {
                    own.name = name;
                }
                Ok(())
            })?;
        }
        media = Some(media_id);
    }
    let (id, item, status) = (id.to_owned(), item.to_owned(), status.to_owned());
    crate::tool_work(move || {
        update(&home, &id, &item, |own| {
            own.insert("status".to_owned(), Value::String(status));
            if let Some(media) = media {
                own.insert("media".to_owned(), Value::String(media));
            }
        })
    })
    .await
}

#[test]
fn reviews_preserve_concurrent_choices_unknown_fields_and_unreadable_neighbors() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let file = dir(home, "p").join("index.json");
    let image = |id| json!({"id":id,"title":"a","page":"example","image":"example.jpg","file":"image.jpg","width":400,"height":400,"query":"a","status":"new","future":1});
    let bad = json!({"id":"incomplete"});
    crate::files::write_json(
        &file,
        &json!([image("one"), bad, image("two"), image("three")]),
    )
    .unwrap();
    let gate = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for id in ["one", "two"] {
            let gate = &gate;
            scope.spawn(move || {
                gate.wait();
                update(home, "p", id, |row| {
                    row.insert("status".into(), json!("kept"));
                })
                .unwrap();
            });
        }
    });
    let ids = ["three", "two", "missing", "three", "one"].map(String::from);
    assert_eq!(reject(home, "p", &ids).unwrap(), 1);
    assert_eq!(reject(home, "p", &ids).unwrap(), 0);
    let listed = items(home, "p");
    assert_eq!(
        listed.iter().map(|v| v.text("status")).collect::<Vec<_>>(),
        ["kept", "kept", "rejected"]
    );
    assert!(listed.iter().all(|v| v.get("future").is_none()));
    let saved = crate::files::read_json(&file).unwrap();
    assert_eq!(saved.get(1), Some(&bad));
    assert_eq!(saved.pointer("/2/future"), Some(&json!(1)));
    let article = json!({"id":"a","url":"https://example.org","title":"Title","outlet":"Press","summary":"Summary","text":"Text","published":null});
    crate::files::write_json(
        &dir(home, "p").join("articles.json"),
        &json!([bad, article]),
    )
    .unwrap();
    let saved = articles(home, "p");
    assert_eq!(saved.len(), 1);
    assert!(saved.first().unwrap().get("published").is_none());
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
        assert!(is_private("64:ff9b::7f00:1".parse().unwrap()));
        assert!(is_private("::ffff:192.168.1.1".parse().unwrap()));
        assert!(!is_private("64:ff9b::808:808".parse().unwrap()));
    }

    #[tokio::test]
    async fn web_addresses_checked_on_each_hop() {
        let start = reqwest::Url::parse("https://8.8.8.8/news").unwrap();
        assert!(public_client(&start).await.is_ok());
        for next in [
            "//name:secret@8.8.8.8/",
            "//box.home.arpa./",
            "//localhost.",
            "//pc.internal",
            "//printer.local",
            "//a.lan",
            "//a.localhost",
            "//127.0.0.1",
            "//[64:ff9b::a00:1]/",
            "//8.8.8.8:8080",
            "file:///tmp/local",
        ] {
            assert!(
                public_client(&start.join(next).unwrap()).await.is_err(),
                "{next}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn pool_preserves_live_images_and_skips_conflicts() {
        use std::fs;
        use std::os::unix::fs::{symlink, MetadataExt};
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("research");
        let name = "1234567890abcdef.jpg";
        let pooled = root.join(".images").join(name);
        let now = crate::files::now_ms();
        for project in ["a", "b"] {
            fs::create_dir_all(root.join(project)).unwrap();
            fs::write(root.join(project).join(name), "same picture").unwrap();
        }
        assert_eq!(prune_pool(home.path(), now), 12);
        assert_eq!(pooled.metadata().unwrap().nlink(), 3);
        fs::create_dir(root.join("c")).unwrap();
        fs::write(root.join("c").join(name), "other image!").unwrap();
        symlink(&pooled, root.join("b/abcdef1234567890.png")).unwrap();
        assert_eq!(prune_pool(home.path(), now + 7_200_000), 0);
        assert_eq!(
            fs::read(root.join("c").join(name)).unwrap(),
            b"other image!"
        );
        assert!(!root.join(".images/abcdef1234567890.png").exists());
        for project in ["a", "b"] {
            fs::remove_file(root.join(project).join(name)).unwrap();
        }
        assert_eq!(prune_pool(home.path(), now), 0);
        assert_eq!(prune_pool(home.path(), now + 7_200_000), 12);
        assert!(!pooled.exists());
    }

    #[test]
    fn cancelling_collection_releases_the_project() {
        let research = Research::default();
        let guard = research.begin("a").unwrap();
        assert!(research.begin("a").is_err());
        drop(guard);
        assert!(research.begin("a").is_ok());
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
