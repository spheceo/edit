//! Sparse copies keep the original clock and sound. Where their picture is filler,
//! timeline evaluation and footage readers take the picture from the original.

use crate::{CleanedRanges, Clip, ClipContent, Media, Project};
use std::ops::Range;

/// Room for a clip boundary rounded between source frames.
pub const SLACK: f64 = 0.05;

pub fn through(ranges: &[[f64; 2]], from: f64, to: f64) -> bool {
    ranges
        .iter()
        .any(|[first, end]| *first - SLACK <= from && to <= *end + SLACK)
}

impl Media {
    pub fn is_sparse(&self) -> bool {
        matches!(self.cleaned_ranges, Some(CleanedRanges::Sparse { .. }))
    }

    pub fn clean_through(&self, from: f64, to: f64) -> bool {
        self.cleaned_from.is_some()
            && self
                .cleaned_ranges
                .as_ref()
                .is_none_or(|ranges| through(ranges.ranges(), from, to))
    }

    pub fn pictured_through(&self, from: f64, to: f64) -> bool {
        !self.is_sparse() || self.clean_through(from, to)
    }

    /// Picture source for each uninterrupted part of [from, to), in source order.
    /// A final boundary is exclusive here so that adjacent readers can join their samples.
    pub fn picture_spans(&self, from: f64, to: f64) -> Vec<(&str, Range<f64>)> {
        if to <= from {
            return Vec::new();
        }
        let (Some(CleanedRanges::Sparse { pictured }), Some(original)) =
            (&self.cleaned_ranges, self.cleaned_from.as_deref())
        else {
            return vec![(self.id.as_str(), from..to)];
        };
        let mut spans = Vec::new();
        let mut at = from;
        for &[first, end] in pictured {
            let first = (first - SLACK).clamp(at, to);
            let end = (end + SLACK).min(to);
            if end <= first {
                continue;
            }
            if at < first {
                spans.push((original, at..first));
            }
            spans.push((self.id.as_str(), first..end));
            at = end;
            if at == to {
                break;
            }
        }
        if at < to {
            spans.push((original, at..to));
        }
        spans
    }

    pub fn picture_id(&self, time: f64) -> &str {
        match (&self.cleaned_ranges, self.cleaned_from.as_deref()) {
            (Some(CleanedRanges::Sparse { pictured }), Some(original))
                if !pictured
                    .iter()
                    .any(|[first, end]| *first - SLACK <= time && time < *end + SLACK) =>
            {
                original
            }
            _ => &self.id,
        }
    }
}

impl Project {
    pub fn picture_at<'a>(&'a self, media: &'a Media, time: f64) -> Option<&'a Media> {
        let id = media.picture_id(time);
        if id == media.id {
            Some(media)
        } else {
            self.media(id)
        }
    }

    /// A reader that needs one file for tracking over a run of pictures uses the
    /// original as its reference when the run crosses a source switch.
    pub fn picture_through<'a>(
        &'a self,
        media: &'a Media,
        from: f64,
        to: f64,
    ) -> Option<&'a Media> {
        if media.pictured_through(from, to) {
            Some(media)
        } else {
            self.media(media.cleaned_from.as_deref()?)
        }
    }

    pub fn clip_picture(&self, clip: &Clip) -> Option<&Media> {
        let ClipContent::Video {
            media,
            source_in,
            speed,
            ..
        } = &clip.content
        else {
            return None;
        };
        let end = source_in + clip.duration as f64 / self.fps() * speed;
        self.picture_through(
            self.media(media)?,
            (source_in.min(end) - 1.0).max(0.0),
            source_in.max(end) + 1.0,
        )
    }

    /// Picture dependencies in timeline frames. The transitions use the very same
    /// source clock as evaluate, including reverse, fractional and frozen clips.
    pub fn clip_picture_spans(&self, clip: &Clip, bounds: Range<i64>) -> Vec<(&str, Range<i64>)> {
        let ClipContent::Video {
            media,
            source_in,
            speed,
            ..
        } = &clip.content
        else {
            return Vec::new();
        };
        let Some(media) = self.media(media) else {
            return Vec::new();
        };
        let first = clip.start.max(bounds.start);
        let end = (clip.start + clip.duration).min(bounds.end);
        if first >= end {
            return Vec::new();
        }
        let source_at =
            |frame: i64| source_in + f64::from((frame - clip.start) as f32) / self.fps() * speed;
        let Some(CleanedRanges::Sparse { pictured }) = &media.cleaned_ranges else {
            return vec![(media.id.as_str(), first..end)];
        };
        let mut edges = vec![first, end];
        if *speed != 0.0 {
            for &[a, b] in pictured {
                for edge in [a - SLACK, b + SLACK] {
                    let past = |frame| {
                        let t = source_at(frame);
                        if *speed > 0.0 {
                            t >= edge
                        } else {
                            t < edge
                        }
                    };
                    let (mut lo, mut hi) = (first, end);
                    while lo < hi {
                        let mid = lo + (hi - lo) / 2;
                        if past(mid) {
                            hi = mid;
                        } else {
                            lo = mid + 1;
                        }
                    }
                    edges.push(lo);
                }
            }
        }
        edges.sort_unstable();
        edges.dedup();
        edges
            .iter()
            .zip(edges.iter().skip(1))
            .map(|(&first, &end)| (media.picture_id(source_at(first)), first..end))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_projects_can_round_trip_whole_copies_and_old_readers_refuse_sparse_copies() {
        // The field and type used by the previous nightly's Media.
        #[derive(serde::Deserialize)]
        struct OldMedia {
            cleaned_ranges: Option<Vec<[f64; 2]>>,
        }
        let mut copy: Media = serde_json::from_value(serde_json::json!({
            "id":"copy", "name":"copy", "path":"copy.mp4", "kind":"video",
            "duration":12, "cleaned_from":"source", "cleaned_ranges":[[2, 4]]
        }))
        .unwrap();
        let whole = serde_json::to_value(&copy).unwrap();
        assert_eq!(
            serde_json::from_value::<OldMedia>(whole)
                .unwrap()
                .cleaned_ranges,
            Some(vec![[2., 4.]])
        );
        copy.cleaned_ranges = Some(CleanedRanges::Sparse {
            pictured: vec![[2., 4.]],
        });
        let sparse = serde_json::to_value(&copy).unwrap();
        assert!(serde_json::from_value::<OldMedia>(sparse.clone()).is_err());
        let reloaded: Media = serde_json::from_value(sparse).unwrap();
        assert_eq!(reloaded.picture_id(3.), "copy");
        assert_eq!(reloaded.picture_id(4.1), "source");
        assert_eq!(
            reloaded.picture_spans(1., 5.),
            vec![
                ("source", 1. ..1.95),
                ("copy", 1.95..4.05),
                ("source", 4.05..5.)
            ]
        );
    }
}
