//! Bind fitted strokes to saved selections and source-time overrides. The
//! automatic path can touch only evidence that survived the current frame's
//! visibility check. Rectangular fills are reserved for explicit boxes or
//! requests for smooth/texture. A tracked box uses inverse alpha when possible.

use crate::{
    mask::{bottom_censor, overlaps, Rect},
    overlays::{Guide, Options, Region, Target},
    remove::smooth::History,
    Detection, Frame, Kind, Method, RemoveOptions, RemovePlan, SmoothOptions, SmoothRemover, Time,
    TrackedMark,
};
use serde::{Deserialize, Serialize};
use std::sync::{mpsc, Arc};

/// A hand box: (start, end, box).
type HandBox = (f64, f64, Rect);

/// Per-method operation counts recorded by a [`Repair`] run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct PipelineStats {
    pub math: usize,
    pub texture: usize,
    pub smooth: usize,
    pub kept: usize,
    #[serde(skip)]
    pub found: Found,
    /// The same per overlay (its id), so a bad pick on one box shows without a frame-by-frame
    /// search (#68).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub regions: std::collections::BTreeMap<String, RegionStats>,
}

/// Stretches of the source, in milliseconds.
pub type Times = Vec<[u64; 2]>;

/// What came of each thing to remove, frame by frame (#236). Kept with each cleaned chunk, so one
/// that's reused still says it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Found {
    /// Guided requests actually applied to emitted frames. Zero is the clock,
    /// positive values are one-based guide numbers. Separate from user IDs.
    pub verified: std::collections::BTreeSet<usize>,
    /// When each guide's mark was repaired.
    pub guided: std::collections::BTreeMap<usize, Times>,
    /// When something could still be read after its repair, by its name.
    pub left: std::collections::BTreeMap<String, Times>,
}

impl Found {
    fn add(&mut self, other: &Self) {
        self.verified.extend(&other.verified);
        for (guide, times) in &other.guided {
            self.guided.entry(*guide).or_default().extend(times);
        }
        for (id, times) in &other.left {
            self.left.entry(id.clone()).or_default().extend(times);
        }
    }

    /// Joins frames next to each other. `frame` is how long one lasts, in seconds.
    pub fn settle(&mut self, frame: f64) {
        let next = (frame * 1500.) as u64;
        for times in self.guided.values_mut().chain(self.left.values_mut()) {
            times.sort_unstable();
            times.dedup_by(|b, a| {
                let joined = b[0] <= a[1] + next;
                if joined {
                    a[1] = a[1].max(b[1]);
                }
                joined
            });
        }
    }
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
        self.found.add(&other.found);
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
pub struct Repair<'a> {
    start: f64,
    selected: &'a [Detection],
    methods: &'a RemovePlan,
    tracked: &'a [Option<Arc<TrackedMark>>],
    owners: Vec<Owner>,
    /// The same for each guide of the window, in the order it was asked in.
    asked: Vec<Owner>,
    explicit: Vec<Fill>,
    turns: Turns,
    smooth: SmoothOptions,
    /// The source time of the frame being repaired, in milliseconds.
    now: u64,
    pub stats: PipelineStats,
}

struct Fill {
    index: usize,
    current: Option<(Method, SmoothRemover)>,
}

/// The fills' histories, in the order of `Repair::explicit`. Each frame takes them all from the
/// frame before and hands them to the next, so a fill is steadied by its real neighbour however
/// many threads the frames are shared between. A thread that stops drops its end, which ends the
/// next one's wait.
struct Turns {
    before: mpsc::Receiver<Turn>,
    after: mpsc::Sender<Turn>,
}

/// A fill's history, and the method that made it.
type Turn = (Option<Method>, History);

impl Turns {
    /// One pair of ends per thread in a ring, with a blank history for each fill at `first`.
    fn ring(threads: usize, first: usize, fills: usize) -> Vec<Self> {
        let (mut after, mut before): (Vec<_>, Vec<_>) =
            (0..threads.max(1)).map(|_| mpsc::channel()).unzip();
        if let Some(start) = after.get(first % threads.max(1)) {
            for _ in 0..fills {
                let _ = start.send(Turn::default());
            }
        }
        after.rotate_left(1);
        before
            .drain(..)
            .zip(after)
            .map(|(before, after)| Self { before, after })
            .collect()
    }

    fn take(&self) -> Option<Turn> {
        self.before.recv().ok()
    }

    /// This frame leaves a fill's history as it was.
    fn pass(&self) -> Result<(), &'static str> {
        self.hand_on(self.take().ok_or("Overlay worker stopped")?);
        Ok(())
    }

    /// Nobody waits for a turn after the last frame.
    fn hand_on(&self, turn: Turn) {
        let _ = self.after.send(turn);
    }
}

/// A censor bar burned into the bottom of the source, under a hand-drawn box that reaches there.
enum Censor {
    /// The box follows the bar: filling it would repaint only a strip of scene around the bar.
    Boxed,
    /// The box runs across part of the bar, which is put back after the fill.
    Crossed(Pixels),
}

/// The bar is part of the footage, not an overlay: it hides something, and a fill over it would
/// smear the scene into it.
fn censor(f: &Frame, remover: &SmoothRemover, time: f64) -> Option<Censor> {
    let boxes: Vec<Rect> = remover
        .active_regions(f.w, f.h, time)
        .into_iter()
        .map(|(rect, _)| rect)
        .filter(|rect| rect.3 == f.h)
        .collect();
    if boxes.is_empty() {
        return None;
    }
    let bar = bottom_censor(f)?;
    let follows = |b: &Rect| {
        let shared = bar.2.min(b.2).saturating_sub(bar.0.max(b.0));
        shared * 3 >= (bar.2 - bar.0).max(b.2 - b.0) * 2
    };
    Some(if boxes.iter().any(follows) {
        Censor::Boxed
    } else {
        Censor::Crossed(Pixels::of(f, bar))
    })
}

/// A copy of what a rect on whole chroma pixels holds.
struct Pixels {
    rect: Rect,
    y: Vec<u8>,
    uv: Vec<u8>,
}

impl Pixels {
    fn rows((l, t, r, b): Rect, w: usize) -> impl Iterator<Item = std::ops::Range<usize>> {
        (t..b).map(move |y| y * w + l..y * w + r)
    }
    fn of(f: &Frame, rect: Rect) -> Self {
        let (l, t, r, b) = rect;
        let copy = |plane: &[u8], rect| {
            Self::rows(rect, f.w)
                .flat_map(|row| plane[row].iter().copied())
                .collect()
        };
        Self {
            rect,
            y: copy(&f.y, rect),
            uv: copy(&f.uv, (l, t / 2, r, b / 2)),
        }
    }
    fn restore(self, f: &mut Frame) {
        let (l, t, r, b) = self.rect;
        let w = f.w;
        for (plane, rect, saved) in [
            (&mut f.y, self.rect, &self.y),
            (&mut f.uv, (l, t / 2, r, b / 2), &self.uv),
        ] {
            for (row, before) in Self::rows(rect, w).zip(saved.chunks_exact(r - l)) {
                plane[row].copy_from_slice(before);
            }
        }
    }
}

/// A guide is looked for this long either side of the time it was given (s): one pointed at frame by frame missed the
/// mark's first and last frames, which flashed (#236). What isn't its mark there stays, as inside it: each frame is
/// checked for the lettering itself. A caption's own line is followed past its guide instead (overlays/captions.rs
/// `PAST_GUIDE`).
const GUIDE_EDGE: f64 = 0.4;

/// `guide` with its edges, up to the next guide of its kind over the same place.
fn with_edges(guide: &Guide, all: &[Guide]) -> Guide {
    let mut out = guide.clone();
    if guide.kind != Target::Logo {
        return out;
    }
    out.start = (guide.start - GUIDE_EDGE).max(0.);
    out.end = guide.end + GUIDE_EDGE;
    let meets = |other: &&Guide| {
        let ([l, t, r, b], [x, y, u, v]) = (guide.bounds, other.bounds);
        other.kind == guide.kind && l < u && x < r && t < v && y < b
    };
    for other in all.iter().filter(meets) {
        if other.end <= guide.start {
            out.start = out.start.max(other.end);
        }
        // Where two edges would cross, the later one has it.
        if other.start >= guide.end {
            out.end = out.end.min((other.start - GUIDE_EDGE).max(guide.end));
        }
    }
    out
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
            add(with_edges(g, &options.guides), Owner::Guide(index));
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

    /// Everything these searches put into the picture, in one line.
    pub fn key(&self, selected: &[Detection]) -> String {
        self.options
            .guides
            .iter()
            .zip(&self.owners)
            .map(|(g, owner)| {
                let owner = match owner {
                    Owner::Detection(i) => selected.get(*i).map_or("", |d| &d.id).to_owned(),
                    Owner::Guide(i) => i.to_string(),
                    Owner::Timestamp | Owner::Skip => String::new(),
                };
                let place = g.bounds.map(f64::to_bits);
                let (start, end) = (g.start.to_bits(), g.end.to_bits());
                // Until #224 a guide left a shadow, and all of the header; until #236 its first and last
                // frames, and the mark beside it: a chunk made then isn't this one. Without guides nothing changed, so CHUNK_VERSION stays.
                format!("{:?}+edges/{owner}:{place:?}@{start}-{end}", g.kind)
            })
            .collect::<Vec<_>>()
            .join(";")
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
        let explicit: Vec<_> = selected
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
            asked: searches.owners.clone(),
            turns: Turns::ring(1, 0, explicit.len()).remove(0),
            explicit,
            smooth,
            now: 0,
            stats: PipelineStats::default(),
        }
    }

    /// The same repair for `threads` threads that take frames in turn, `first` being the one given
    /// the first frame to repair. Every frame after it must go through its thread's repair.
    pub fn split(&self, threads: usize, first: usize) -> Vec<Self> {
        Turns::ring(threads, first, self.explicit.len())
            .into_iter()
            .map(|turns| Self {
                start: self.start,
                selected: self.selected,
                methods: self.methods,
                tracked: self.tracked,
                owners: self.owners.clone(),
                asked: self.asked.clone(),
                explicit: self
                    .explicit
                    .iter()
                    .map(|fill| Fill {
                        index: fill.index,
                        current: None,
                    })
                    .collect(),
                turns,
                smooth: self.smooth,
                now: 0,
                stats: PipelineStats::default(),
            })
            .collect()
    }

    pub fn start(&self) -> f64 {
        self.start
    }

    pub(crate) fn at(&mut self, pts: Time) {
        self.now = (pts.seconds() * 1000.).round().max(0.) as u64;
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

    /// What a guide asked for was repaired without it.
    pub(crate) fn answered(&mut self, guide: usize) {
        if let Some(Owner::Guide(g)) = self.asked.get(guide).copied() {
            self.guided(g + 1);
        }
    }

    fn guided(&mut self, number: usize) {
        self.stats.found.verified.insert(number);
        let times = self.stats.found.guided.entry(number).or_default();
        times.push([self.now; 2]);
    }

    /// Still to be seen in the repaired frame.
    pub(crate) fn left(&mut self, index: usize) {
        let id = match self.owners[index] {
            Owner::Skip | Owner::Timestamp => return,
            Owner::Guide(g) => format!("guide {}", g + 1),
            Owner::Detection(i) => self.selected[i].id.clone(),
        };
        let times = self.stats.found.left.entry(id).or_default();
        times.push([self.now; 2]);
    }

    pub(crate) fn applied(&mut self, index: usize) {
        match self.owners[index] {
            Owner::Skip => {}
            Owner::Guide(g) => {
                self.guided(g + 1);
                self.stats.record(&format!("guide{}", g + 1), Method::Math);
            }
            Owner::Timestamp => {
                self.stats.found.verified.insert(0);
                self.stats.record("timestamp", Method::Math);
            }
            Owner::Detection(i) => self.stats.record(&self.selected[i].id, Method::Math),
        }
    }

    pub(crate) fn has_explicit(&self) -> bool {
        !self.explicit.is_empty()
    }

    pub(crate) fn explicit(&mut self, f: &mut Frame) -> Result<(), String> {
        let pts = f.pts;
        let time = self.start + pts.seconds();
        f.pts = Time {
            value: (time * 1_000_000.).round() as i64,
            scale: 1_000_000,
        };
        for k in 0..self.explicit.len() {
            let Some(method) = self.explicit_fill(k, f, time) else {
                self.turns.pass()?;
                continue;
            };
            let fill = &mut self.explicit[k];
            let d = &self.selected[fill.index];
            if fill.current.as_ref().is_none_or(|(m, _)| *m != method) {
                let make = if method == Method::Texture {
                    SmoothRemover::fit_textured
                } else {
                    SmoothRemover::fit
                };
                fill.current = make((f.w, f.h), &[d], self.smooth).map(|remover| (method, remover));
            }
            let Some((_, remover)) = &fill.current else {
                self.turns.pass()?;
                continue;
            };
            let bar = if d.manual {
                censor(f, remover, time)
            } else {
                None
            };
            if let Some(Censor::Boxed) = bar {
                self.stats.kept += 1;
                self.turns.pass()?;
                continue;
            }
            let after = remover
                .apply_after(f, || {
                    let (made_by, history) = self.turns.take()?;
                    Some(if made_by == Some(method) {
                        history
                    } else {
                        History::default()
                    })
                })
                .ok_or("Overlay worker stopped")?;
            self.turns.hand_on((Some(method), after));
            if let Some(Censor::Crossed(pixels)) = bar {
                pixels.restore(f);
            }
            self.stats.record(&d.id, method);
        }
        f.pts = pts;
        Ok(())
    }

    /// The fill this frame needs from the `k`th explicit box. `None` when its time isn't now, it is
    /// kept, or its tracked mark takes care of it.
    fn explicit_fill(&mut self, k: usize, f: &mut Frame, time: f64) -> Option<Method> {
        let i = self.explicit[k].index;
        let d = &self.selected[i];
        let active = d.spans.iter().find(|s| s.start <= time && time < s.end);
        if !d.spans.is_empty() && active.is_none() {
            return None;
        }
        let method = self.methods.method_at(i, d, time);
        if method == Method::Keep {
            self.stats.kept += 1;
            return None;
        }
        if !matches!(method, Method::Math | Method::Auto) {
            return Some(method);
        }
        if !d.manual {
            return None;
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
            return None;
        }
        // Auto on a hand-drawn fill box allows filling an opaque
        // object. A track or a math-only request never does.
        if method == Method::Math {
            self.stats.kept += 1;
            return None;
        }
        Some(Method::Smooth)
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
            let wanted = plan
                .methods_over(idx, &d, own.start, own.end.min(own.start + 3600.0))
                .iter()
                .any(|(_, _, method)| matches!(method, Method::Math | Method::Auto));
            if !wanted {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guide_looks_a_little_either_side_of_its_time_but_never_into_the_next_one() {
        let guide = |bounds: [f64; 4], start: f64, end: f64| Guide {
            kind: Target::Logo,
            bounds,
            start,
            end,
        };
        let here = [0.1, 0.1, 0.3, 0.2];
        let all = [
            guide(here, 0.1, 5.),
            guide(here, 5., 8.),
            guide(here, 8.6, 10.),
            guide([0.6, 0.6, 0.8, 0.7], 5.1, 6.),
        ];
        let spans = all
            .iter()
            .map(|one| with_edges(one, &all))
            .map(|one| [one.start, one.end].map(|t| (t * 10.).round() / 10.))
            .collect::<Vec<_>>();
        assert_eq!(spans, [[0., 5.], [5., 8.2], [8.2, 10.4], [4.7, 6.4]]);
    }
}
