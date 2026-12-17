//! Read an original's MP4/MOV sample tables once, including an index after
//! the picture data. A failed or unsupported read falls back to FFmpeg.
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use parking_lot::Mutex;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::OnceCell;

const FIRST: u64 = 64 * 1024;
const MAX_INDEX: u64 = 256 * 1024 * 1024;
type Points = Arc<OnceCell<Option<Vec<f64>>>>;
static CACHE: LazyLock<Mutex<VecDeque<(String, Points)>>> = LazyLock::new(Default::default);

/// Never conflate two distinct loopback stream keys. Ignore only the
/// authentication query of an object signed by S3.
fn identity(path: &Path) -> Option<String> {
    if edit_engine::util::is_url(path) {
        let mut url = reqwest::Url::parse(path.to_str()?).ok()?;
        let signed = url
            .query_pairs()
            .any(|(k, _)| k.eq_ignore_ascii_case("x-amz-signature"));
        if signed {
            url.set_query(None)
        }
        return Some(url.to_string());
    }
    let meta = path.metadata().ok()?;
    Some(format!(
        "{}\0{}\0{:?}",
        path.display(),
        meta.len(),
        meta.modified().ok()?
    ))
}

pub(crate) async fn before(path: &Path, time: f64) -> Option<f64> {
    let id = identity(path)?;
    let points = {
        let mut cache = CACHE.lock();
        match cache.iter().find(|(key, _)| key == &id) {
            Some((_, points)) => Arc::clone(points),
            None => {
                if cache.len() >= 64 {
                    cache.pop_front();
                }
                let points = Arc::new(OnceCell::new());
                cache.push_back((id, Arc::clone(&points)));
                points
            }
        }
    };
    let found = points
        .get_or_try_init(|| async {
            tokio::time::timeout(Duration::from_secs(120), read(path))
                .await
                .map_err(|_| ())?
        })
        .await
        .ok()?
        .as_ref()?;
    let n = found.partition_point(|point| *point <= time + 1e-6);
    found.get(n.checked_sub(1)?).copied()
}

struct Reader<'a> {
    url: Option<(&'a str, reqwest::Client)>,
    file: Option<tokio::fs::File>,
    size: u64,
    first: Vec<u8>,
}

impl<'a> Reader<'a> {
    async fn open(path: &'a Path) -> Result<Self, ()> {
        if edit_engine::util::is_url(path) {
            let url = path.to_str().ok_or(())?;
            let client = reqwest::Client::builder().build().map_err(|_| ())?;
            let (first, size) = range(&client, url, 0, FIRST).await?;
            Ok(Self {
                url: Some((url, client)),
                file: None,
                first,
                size,
            })
        } else {
            let file = tokio::fs::File::open(path).await.map_err(|_| ())?;
            let size = file.metadata().await.map_err(|_| ())?.len();
            Ok(Self {
                url: None,
                file: Some(file),
                first: vec![],
                size,
            })
        }
    }

    async fn at(&mut self, offset: u64, len: u64) -> Result<Vec<u8>, ()> {
        let end = offset.saturating_add(len).min(self.size);
        let len = end.checked_sub(offset).ok_or(())?;
        if let Some((url, client)) = &self.url {
            if let Some(bytes) = self
                .first
                .get(super::to_usize(offset)..super::to_usize(end))
            {
                return Ok(bytes.to_vec());
            }
            let (bytes, size) = range(client, url, offset, len).await?;
            if size != self.size {
                return Err(());
            }
            return Ok(bytes);
        }
        let file = self.file.as_mut().ok_or(())?;
        file.seek(std::io::SeekFrom::Start(offset))
            .await
            .map_err(|_| ())?;
        let mut bytes = vec![0u8; super::to_usize(len)];
        file.read_exact(&mut bytes).await.map_err(|_| ())?;
        Ok(bytes)
    }
}

async fn range(
    client: &reqwest::Client,
    url: &str,
    offset: u64,
    len: u64,
) -> Result<(Vec<u8>, u64), ()> {
    let end = offset
        .checked_add(len)
        .and_then(|end| end.checked_sub(1))
        .ok_or(())?;
    let mut answer = client
        .get(url)
        .header(reqwest::header::RANGE, format!("bytes={offset}-{end}"))
        .send()
        .await
        .map_err(|_| ())?;
    // Never buffer a multi-GB original when a server ignores Range.
    let size = match answer.status() {
        reqwest::StatusCode::PARTIAL_CONTENT => {
            let range = answer
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .ok_or(())?
                .to_str()
                .map_err(|_| ())?;
            let (span, total) = range.split_once('/').ok_or(())?;
            let size = total.parse::<u64>().map_err(|_| ())?;
            if span != format!("bytes {offset}-{}", end.min(size.saturating_sub(1))) {
                return Err(());
            }
            size
        }
        reqwest::StatusCode::OK if offset == 0 => {
            answer.content_length().filter(|n| *n <= len).ok_or(())?
        }
        _ => return Err(()),
    };
    let wanted = super::to_usize(size.saturating_sub(offset).min(len));
    let mut bytes = Vec::new();
    while let Some(chunk) = answer.chunk().await.map_err(|_| ())? {
        if bytes.len().saturating_add(chunk.len()) > wanted {
            return Err(());
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.len() != wanted {
        return Err(());
    }
    Ok((bytes, size))
}

async fn read(path: &Path) -> Result<Option<Vec<f64>>, ()> {
    let mut reader = Reader::open(path).await?;
    let mut at = 0u64;
    for _ in 0..64 {
        if reader.size.saturating_sub(at) < 8 {
            break;
        }
        let header = reader.at(at, 16).await?;
        let kind = super::kind_at(&header, 4).map_err(|_| ())?;
        if at == 0
            && !matches!(
                &kind,
                b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip" | b"pnot"
            )
        {
            break;
        }
        let (size, min) = match super::u32_at(&header, 0).map_err(|_| ())? {
            0 => (reader.size - at, 8),
            1 => (super::u64_at(&header, 8).map_err(|_| ())?, 16),
            n => (u64::from(n), 8),
        };
        if size < min || size > reader.size - at || &kind == b"moof" {
            break;
        }
        if &kind == b"moov" {
            if size > MAX_INDEX {
                break;
            }
            let data = reader.at(at, size).await?;
            return tokio::task::spawn_blocking(move || {
                let index = super::from_moov(&data).ok()?;
                let mut points = super::keyframes(&index);
                points.retain(|t| t.is_finite() && *t >= 0.);
                for point in &mut points {
                    *point = (*point * 1e6).round() / 1e6;
                }
                Some(points)
            })
            .await
            .map_err(|_| ());
        }
        at += size;
    }
    Ok(None)
}
