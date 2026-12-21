//! Bind fitted strokes to saved selections and source-time overrides. The
//! automatic path can touch only evidence that survived the current frame's
//! visibility check. Rectangular fills are reserved for explicit boxes or
//! requests for smooth/texture. A tracked box uses inverse alpha when possible.

use crate::{
    mask::{overlaps, Rect},
    overlays::{Guide, Options, Region, Target},
    Detection, Frame, Kind, Method, RemoveOptions, RemovePlan, SmoothOptions, SmoothRemover, Time,
    TrackedMark,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// A hand box: (start, end, box).
type HandBox = (f64, f64, Rect);

/// Per-method operation counts recorded by a [`Repair`] run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct PipelineStats {
    pub math: usize,
    pub texture: usize,
    pub smooth: usize,
    pub kept: usize,
    /// Guided requests actually applied to emitted frames. Zero is the clock,
    /// positive values are one-based guide numbers. Separate from user IDs.
    #[serde(skip)]
    pub verified: std::collections::BTreeSet<usize>,
    /// The same per overlay (its id), so a bad pick on one box shows without a frame-by-frame
    /// search (#68).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub regions: std::collections::BTreeMap<String, RegionStats>,
}

/// One overlay's counts in [`PipelineStats::regions`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct RegionStats {
    pub math: usize,
    pub texture: usize,
    pub smooth: usize,
}

impl PipelineStats {
    /// Add `other`'s counts to these.
    pub fn add(&mut self, other: &PipelineStats) {
        self.math += other.math;
        self.texture += other.texture;
        self.smooth += other.smooth;
        self.kept += other.kept;
        self.verified.extend(&other.verified);
        for (id, r) in &other.regions {
            let m = self.regions.entry(id.clone()).or_default();
            m.math += r.math;
            m.texture += r.texture;
            m.smooth += r.smooth;
        }
    }
}

impl PipelineStats {
    fn record(&mut self, id: &str, method: Method) {
        let r = self.regions.entry(id.to_owned()).or_default();
        match method {
            Method::Math | Method::Auto => {
                self.math += 1;
                r.math += 1;
            }
            Method::Texture => {
                self.texture += 1;
                r.texture += 1;
            }
            Method::Smooth => {
                self.smooth += 1;
                r.smooth += 1;
            }
            Method::Keep => self.kept += 1,
        }
    }
}

#[derive(Clone, Copy)]
enum Owner {
    Detection(usize),
    Guide(usize),
    Timestamp,
    Skip,
}

/// One window of a source. The caller passes source timestamps to repair_selected.
#[derive(Clone)]
pub struct Repair<'a> {
    start: f64,
    selected: &'a [Detection],
    methods: &'a RemovePlan,
    tracked: &'a [Option<Arc<TrackedMark>>],
    owners: Vec<Owner>,
    explicit: Vec<Fill>,
    smooth: SmoothOptions,
    pub stats: PipelineStats,
}

#[derive(Clone)]
struct Fill {
    index: usize,
    current: Option<(Method, SmoothRemover)>,
}

/// Bind the clipped guide list to its source IDs, independent of the order
/// the detector found the lettering in. Old '=subs' boxes are searches too.
pub struct Searches {
    pub options: Options,
    owners: Vec<Owner>,
}

impl Searches {
    pub fn new(options: &RemoveOptions, selected: &[Detection], start: f64, end: f64) -> Self {
        let mut out = Self {
            options: Options {
                guides: vec![],
                remove_timestamp: options.remove_timestamp,
            },
            owners: vec![],
        };
        let mut add = |mut g: Guide, owner: Owner| {
            g.start = (g.start - start).max(0.);
            g.end = g.end.min(end) - start;
            if g.start < g.end {
                out.options.guides.push(g);
                out.owners.push(owner);
            }
        };
        for (index, g) in options.guides.iter().enumerate() {
            add(g.clone(), Owner::Guide(index));
        }
        for (index, d) in selected
            .iter()
            .enumerate()
            .filter(|(_, d)| d.subtitle_box())
        {
            let (w, h) = (d.frame.0 as f64, d.frame.1 as f64);
            for span in &d.spans {
                let (l, t, r, b) = span.bbox;
                add(
                    Guide {
                        kind: Target::Subtitle,
                        bounds: [l as f64 / w, t as f64 / h, r as f64 / w, b as f64 / h],
                        start: span.start,
                        end: span.end,
                    },
                    Owner::Detection(index),
                );
            }
        }
        out
    }
}

impl Detection {
    // The s-prefix belongs to a manually pointed subtitle, even with a custom ID.
    fn subtitle_box(&self) -> bool {
        self.kind == Kind::Subs && self.hash.starts_with('s')
    }
}

impl<'a> Repair<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        start: f64,
        end: f64,
        regions: &[Region],
        searches: &Searches,
        selected: &'a [Detection],
        methods: &'a RemovePlan,
        tracked: &'a [Option<Arc<TrackedMark>>],
        smooth: SmoothOptions,
    ) -> Self {
        let owners = regions
            .iter()
            .map(|region| {
                if region.kind == "timestamp" {
                    return Owner::Timestamp;
                }
                if let Some(guide) = region.guide {
                    return searches.owners.get(guide).copied().unwrap_or(Owner::Skip);
                }
                let kind = match region.kind {
                    "logo" => Kind::Logo,
                    "moving_logo" => Kind::MovingLogo,
                    _ => Kind::Subs,
                };
                selected
                    .iter()
                    .position(|d| {
                        !d.manual
                            && !d.subtitle_box()
                            && d.kind == kind
                            && overlaps(d.bbox, region.bounds)
                            && (d.spans.is_empty()
                                || d.spans.iter().any(|s| {
                                    s.start < start + region.span[1]
                                        && s.end > start + region.span[0]
                                        && overlaps(s.bbox, region.bounds)
                                }))
                    })
                    .map_or(Owner::Skip, Owner::Detection)
            })
            .collect();
        let explicit = selected
            .iter()
            .enumerate()
            .filter(|(index, d)| {
                (d.manual || methods.has_fill(*index, d, start, end))
                    && (d.spans.is_empty()
                        || d.spans.iter().any(|s| s.start < end && s.end > start))
            })
            .map(|(index, _)| Fill {
                index,
                current: None,
            })
            .collect();
        Self {
            start,
            selected,
            methods,
            tracked,
            owners,
            explicit,
            smooth,
            stats: PipelineStats::default(),
        }
    }

    pub(crate) fn start(&self) -> f64 {
        self.start
    }

    pub(crate) fn automatic(&self, index: usize, time: f64) -> bool {
        match self.owners[index] {
            Owner::Skip => false,
            Owner::Guide(_) | Owner::Timestamp => true,
            Owner::Detection(i) => matches!(
                self.methods
                    .method_at(i, &self.selected[i], self.start + time),
                Method::Math | Method::Auto
            ),
        }
    }

    pub(crate) fn applied(&mut self, index: usize) {
        match self.owners[index] {
            Owner::Skip => {}
            Owner::Guide(g) => {
                self.stats.verified.insert(g + 1);
                self.stats.record(&format!("guide{}", g + 1), Method::Math);
            }
            Owner::Timestamp => {
                self.stats.verified.insert(0);
                self.stats.record("timestamp", Method::Math);
            }
            Owner::Detection(i) => self.stats.record(&self.selected[i].id, Method::Math),
        }
    }

    pub(crate) fn has_explicit(&self) -> bool {
        !self.explicit.is_empty()
    }

    pub(crate) fn explicit(&mut self, f: &mut Frame) {
        let pts = f.pts;
        let time = self.start + pts.seconds();
        f.pts = Time {
            value: (time * 1_000_000.).round() as i64,
            scale: 1_000_000,
        };
        for fill in &mut self.explicit {
            let i = fill.index;
            let d = &self.selected[i];
            let active = d.spans.iter().find(|s| s.start <= time && time < s.end);
            if !d.spans.is_empty() && active.is_none() {
                continue;
            }
            let mut method = self.methods.method_at(i, d, time);
            if method == Method::Keep {
                self.stats.kept += 1;
                continue;
            }
            if matches!(method, Method::Math | Method::Auto) {
                if !d.manual {
                    continue;
                }
                if let Some(mark) = self
                    .tracked
                    .get(i)
                    .and_then(Option::as_ref)
                    .filter(|m| m.confident)
                {
                    if mark.apply(f, active.map_or(d.bbox, |s| s.bbox)) {
                        self.stats.record(&d.id, Method::Math);
                    }
                    continue;
                }
                // Auto on a hand-drawn fill box allows filling an opaque
                // object. A track or a math-only request never does.
                if method == Method::Math {
                    self.stats.kept += 1;
                    continue;
                }
                method = Method::Smooth;
            }
            if fill.current.as_ref().is_none_or(|(m, _)| *m != method) {
                let make = if method == Method::Texture {
                    SmoothRemover::fit_textured
                } else {
                    SmoothRemover::fit
                };
                fill.current = make((f.w, f.h), &[d], self.smooth).map(|remover| (method, remover));
            }
            if let Some((_, remover)) = &mut fill.current {
                remover.apply(f);
                self.stats.record(&d.id, method);
            }
        }
        f.pts = pts;
    }

    /// Learn the moving see-through marks under hand boxes once for a video (#80): boxes of
    /// about one size, filled `math` or `auto`, are taken as one mark followed through the
    /// video. Each such detection gets its mark (`None` for the rest).
    pub fn fit_tracked_marks(
        frame_size: (usize, usize),
        sample_frames: &[Frame],
        selected: &[&Detection],
        plan: &RemovePlan,
    ) -> Vec<Option<Arc<TrackedMark>>> {
        let mut out = vec![None; selected.len()];
        if sample_frames.is_empty() {
            return out;
        }
        // Hand boxes one after another, near each other, are one mark followed through the
        // video (a box a second, as drawn for 5z2se m9); boxes on together are different marks.
        // (members, their boxes (start, end, box)).
        let mut marks: Vec<(Vec<usize>, Vec<HandBox>)> = vec![];
        let follows = |a: &(f64, f64, Rect), b: &(f64, f64, Rect)| {
            let together = a.1.min(b.1) - a.0.max(b.0);
            let gap = a.0.max(b.0) - a.1.min(b.1);
            let shorter = (a.1 - a.0).min(b.1 - b.0);
            let (ra, rb) = (a.2, b.2);
            let reach = (ra.2 - ra.0)
                .max(rb.2 - rb.0)
                .max(ra.3 - ra.1)
                .max(rb.3 - rb.1);
            let near = ra.0 <= rb.2 + reach
                && rb.0 <= ra.2 + reach
                && ra.1 <= rb.3 + reach
                && rb.1 <= ra.3 + reach;
            gap <= 1.0 && together <= 0.5 * shorter && near
        };
        for (idx, d) in selected.iter().enumerate() {
            if !d.manual || d.spans.is_empty() {
                continue;
            }
            let d = d.at_size(frame_size);
            let own = d.spans[0];
            let wanted =
                plan.method_at(idx, &d, (own.start + own.end.min(own.start + 3600.0)) * 0.5);
            if !matches!(wanted, Method::Math | Method::Auto) {
                continue;
            }
            // Its own boxes, not the overlapping ones `share_overlaps` lent it. A detected
            // moving logo is one detection of many spans; a hand track is usually one span a box.
            let mut widths: Vec<usize> = d.spans.iter().map(|s| s.bbox.2 - s.bbox.0).collect();
            widths.sort_unstable();
            let own_w = widths[widths.len() / 2].max(1);
            let boxes: Vec<(f64, f64, Rect)> = d
                .spans
                .iter()
                .filter(|s| (s.bbox.2 - s.bbox.0).abs_diff(own_w) * 5 <= own_w)
                .map(|s| (s.start, s.end, s.bbox))
                .collect();
            let joins: Vec<usize> = (0..marks.len())
                .filter(|&m| {
                    marks[m]
                        .1
                        .iter()
                        .any(|a| boxes.iter().any(|b| follows(a, b)))
                })
                .collect();
            match joins.split_first() {
                None => marks.push((vec![idx], boxes)),
                Some((&first, rest)) => {
                    for &m in rest.iter().rev() {
                        let (members, more) = marks.swap_remove(m);
                        marks[first].0.extend(members);
                        marks[first].1.extend(more);
                    }
                    marks[first].0.push(idx);
                    marks[first].1.extend(boxes);
                }
            }
        }
        for (members, boxes) in marks {
            if let Some(mark) = TrackedMark::fit(sample_frames, &boxes).map(Arc::new) {
                for idx in members {
                    out[idx] = Some(Arc::clone(&mark));
                }
            }
        }
        out
    }
}
