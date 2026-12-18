//! Bounded reads for the loopback movie reader. Locate the index by its
//! box headers alone. A long mdat never has to be downloaded to find it.
use super::{straight, App, Reader, Response, READ_PIECE_FIRST, READ_PIECE_MOST};
use crate::mp4_index::{self, Mp4Index};
use axum::http::{header, StatusCode};
use std::{sync::Arc, time::Duration};

const INDEX_LIMIT: u64 = 64 << 20;
type Range = (u64, u64);
#[derive(Default)]
pub(super) struct Layout {
    moov: tokio::sync::OnceCell<Option<Range>>,
}

pub(super) fn exact(answer: &Response, from: u64, end: u64, size: u64) -> bool {
    answer.status() == StatusCode::PARTIAL_CONTENT
        && answer
            .headers()
            .get(header::CONTENT_RANGE)
            .and_then(|h| h.to_str().ok())
            == Some(format!("bytes {from}-{end}/{size}").as_str())
        && answer
            .headers()
            .get(header::CONTENT_LENGTH)
            .is_none_or(|h| {
                h.to_str().ok().and_then(|s| s.parse::<u64>().ok()) == Some(end - from + 1)
            })
}

async fn get(app: &App, key: &str, size: u64, from: u64, to: u64) -> Result<axum::body::Bytes, ()> {
    let len = usize::try_from(to - from).map_err(|_| ())?;
    let answer = straight(
        app,
        key,
        Some(&format!("bytes={from}-{}", to - 1)),
        false,
        None,
    )
    .await;
    if !exact(&answer, from, to - 1, size) {
        return Err(());
    }
    let bytes = axum::body::to_bytes(answer.into_body(), len)
        .await
        .map_err(|_| ())?;
    if bytes.len() != len {
        return Err(());
    }
    Ok(bytes)
}

async fn locate(app: &App, key: &str, size: u64) -> Result<Option<Range>, ()> {
    let mut at = 0u64;
    for n in 0..64 {
        if size - at < 8 {
            return Ok(None);
        }
        let bytes = get(app, key, size, at, at.saturating_add(16).min(size)).await?;
        let kind = bytes.get(4..8).ok_or(())?;
        if kind == b"moof"
            || n == 0
                && !matches!(
                    kind,
                    b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip" | b"pnot"
                )
        {
            return Ok(None);
        }
        let count = u32::from_be_bytes(bytes.get(..4).ok_or(())?.try_into().map_err(|_| ())?);
        let len = match count {
            0 => size - at,
            1 => u64::from_be_bytes(bytes.get(8..16).ok_or(())?.try_into().map_err(|_| ())?),
            n => u64::from(n),
        };
        if len < 8 || len > size - at || (count == 1 && len < 16) {
            return Ok(None);
        }
        if kind == b"moov" {
            return Ok((len < INDEX_LIMIT).then_some((at, at + len)));
        }
        at += len;
    }
    Ok(None)
}

pub(super) async fn ranges(
    app: &App,
    key: &str,
    size: u64,
    layout: &Layout,
    window: Option<(f64, f64)>,
) -> Vec<Range> {
    let mut out = vec![];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let read = layout.moov.get_or_try_init(|| locate(app, key, size));
    let Ok(Ok(Some((a, b)))) = tokio::time::timeout_at(deadline, read).await else {
        return out;
    };
    out.push((*a, *b));
    let Some((from, to)) =
        window.filter(|(from, to)| from.is_finite() && to.is_finite() && *from >= 0. && from < to)
    else {
        return out;
    };
    let known = app
        .cloud_media
        .read_indexes
        .lock()
        .iter()
        .find(|(k, total, _)| k == key && *total == size)
        .map(|(_, _, index)| Arc::clone(index));
    let index = if let Some(index) = known {
        index
    } else {
        let Ok(Ok(bytes)) = tokio::time::timeout_at(deadline, get(app, key, size, *a, *b)).await
        else {
            return out;
        };
        let Ok(Ok(index)) = tokio::task::spawn_blocking(move || mp4_index::from_moov(&bytes)).await
        else {
            return out;
        };
        let index = Arc::new(index);
        let mut known = app.cloud_media.read_indexes.lock();
        known.push_back((key.to_owned(), size, Arc::clone(&index)));
        while known.len() > 1
            && (known.len() > 8
                || known.iter().map(|(_, _, i)| i.bytes).sum::<usize>() > INDEX_LIMIT as usize)
        {
            known.pop_front();
        }
        index
    };
    let samples = tokio::task::spawn_blocking(move || sample_ranges(&index, from, to))
        .await
        .unwrap_or_default();
    out.extend(samples);
    out
}

fn sample_ranges(index: &Mp4Index, from: f64, to: f64) -> Vec<Range> {
    let mut out: Vec<Range> = vec![];
    for (a, b) in mp4_index::ranges_with_head(index, (from - 1.).max(0.), to + 1., 0) {
        if b <= a {
            continue;
        }
        if let Some(last) = out.last_mut().filter(|r| a.saturating_sub(r.1) < 65536) {
            last.1 = last.1.max(b);
        } else {
            out.push((a, b));
        }
    }
    out
}

pub(super) fn reach(reader: &mut Reader, from: u64, size: u64, known: &[Range]) -> u64 {
    if let Some((_, stop)) = known.iter().find(|(a, b)| *a <= from && from < *b) {
        reader.next = (*stop).min(size);
        reader.piece = READ_PIECE_FIRST / 2;
    } else {
        reader.piece = if from == reader.next {
            reader.piece.saturating_mul(2).min(READ_PIECE_MOST)
        } else {
            READ_PIECE_FIRST
        };
        reader.next = known
            .iter()
            .map(|r| r.0)
            .filter(|a| *a > from)
            .fold(from.saturating_add(reader.piece).min(size), u64::min);
    }
    reader.next.saturating_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn seeks_reset_growth_and_reads_end_at_known_boundaries() {
        let mut reader = Reader {
            key: "test".into(),
            piece: READ_PIECE_FIRST / 2,
            next: 0,
            layout: Default::default(),
        };
        let size = 5_000_000;
        assert_eq!(reach(&mut reader, 0, size, &[]), READ_PIECE_FIRST - 1);
        assert_eq!(
            reach(&mut reader, READ_PIECE_FIRST, size, &[]),
            3 * READ_PIECE_FIRST - 1
        );
        assert_eq!(reach(&mut reader, 500, size, &[]), READ_PIECE_FIRST + 499);
        let spans = [(4000, 5010), (5500, 64000)];
        assert_eq!(reach(&mut reader, 30, size, &spans), 3999);
        assert_eq!(reach(&mut reader, 4000, size, &spans), 5009);
        assert_eq!(reach(&mut reader, 5010, size, &spans), 5499);
        assert_eq!(reach(&mut reader, 6010, size, &spans), 63999);
    }
}
