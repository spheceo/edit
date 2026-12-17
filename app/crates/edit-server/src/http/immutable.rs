//! Only immutable UI assets are kept compressed. A content digest separates
//! test roots, rebuilt files and servers running in the same process. Memory
//! pressure drops the cache, including when the UI isn't making any requests.
use axum::{
    body::Bytes,
    http::{header, HeaderMap},
};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::{collections::VecDeque, io::Write, sync::LazyLock};

const BUDGET: usize = 32 << 20;
type Entries = VecDeque<([u8; 32], &'static str, Bytes)>;
static KEPT: LazyLock<Mutex<Entries>> = LazyLock::new(Mutex::default);

pub(crate) fn release() {
    KEPT.lock().clear()
}

pub(super) fn encoding(headers: &HeaderMap) -> Option<&'static str> {
    if headers.contains_key(header::RANGE) {
        return None;
    }
    let mut br = 0.;
    let mut gzip = 0.;
    for value in headers.get_all(header::ACCEPT_ENCODING) {
        for item in value.to_str().unwrap_or_default().split(',') {
            let mut pieces = item.split(';');
            let name = pieces.next()?.trim();
            let weight = pieces
                .find_map(|part| {
                    let (param, q) = part.split_once('=')?;
                    param
                        .trim()
                        .eq_ignore_ascii_case("q")
                        .then(|| q.trim().parse::<f64>().unwrap_or_default())
                })
                .unwrap_or(1.);
            if !(0.0..=1.0).contains(&weight) {
                continue;
            }
            if name.eq_ignore_ascii_case("br") {
                br = weight;
            }
            if name.eq_ignore_ascii_case("gzip") {
                gzip = weight;
            }
        }
    }
    if br > 0. && br >= gzip {
        Some("br")
    } else if gzip > 0. {
        Some("gzip")
    } else {
        None
    }
}

pub(super) fn compressed(input: &[u8], encoding: &'static str) -> Option<Bytes> {
    if input.len() < usize::from(super::SMALLEST) {
        return None;
    }
    let digest: [u8; 32] = Sha256::digest(input).into();
    if let Some((_, _, bytes)) = KEPT
        .lock()
        .iter()
        .find(|(d, e, _)| *d == digest && *e == encoding)
    {
        return Some(bytes.clone());
    }
    let mut out = Vec::new();
    match encoding {
        "br" => {
            let mut writer = brotli::CompressorWriter::new(&mut out, 64 << 10, 6, 22);
            writer.write_all(input).ok()?;
        }
        "gzip" => {
            let mut writer = flate2::write::GzEncoder::new(&mut out, flate2::Compression::new(4));
            writer.write_all(input).ok()?;
            writer.finish().ok()?;
        }
        _ => return None,
    }
    let bytes = Bytes::from(out);
    if bytes.len() <= BUDGET {
        let mut cache = KEPT.lock();
        if let Some((_, _, already)) = cache
            .iter()
            .find(|(d, e, _)| *d == digest && *e == encoding)
        {
            return Some(already.clone());
        }
        let mut size = cache.iter().map(|(_, _, v)| v.len()).sum::<usize>() + bytes.len();
        while size > BUDGET || cache.len() >= 512 {
            let (_, _, old) = cache.pop_front()?;
            size -= old.len();
        }
        cache.push_back((digest, encoding, bytes.clone()));
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    #[test]
    fn immutable_assets_round_trip_and_negotiate_independently() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::ACCEPT_ENCODING,
            "br;q=0, GZIP; q=0.2".parse().unwrap(),
        );
        assert_eq!(encoding(&headers), Some("gzip"));
        headers.insert(header::ACCEPT_ENCODING, "gzip,br".parse().unwrap());
        assert_eq!(encoding(&headers), Some("br"));
        headers.insert(header::RANGE, "bytes=0-10".parse().unwrap());
        assert!(encoding(&headers).is_none());
        assert!(compressed(&[1; 1023], "br").is_none());
        let original = "abcdefg".repeat(1024);
        let br = compressed(original.as_bytes(), "br").unwrap();
        let second = compressed(original.as_bytes(), "br").unwrap();
        assert_eq!(br, second);
        let mut out = String::new();
        brotli::Decompressor::new(&br[..], 4096)
            .read_to_string(&mut out)
            .unwrap();
        assert_eq!(out, original);
        assert_ne!(compressed(&[3; 1024], "br").unwrap(), br);
        assert_ne!(compressed(original.as_bytes(), "gzip").unwrap(), br);
        release();
    }
}
