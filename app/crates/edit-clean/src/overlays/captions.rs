//! Each caption gets a compact signature of contrasting strokes. Check the
//! signature at the actual presentation time. Do not paint a sample's mask
//! through silence or into the next line. For animated coloured lettering,
//! reuse only the learned colour and trace the glyphs on the current frame.

use super::{
    band::Band,
    flash::Flashes,
    glyph::{self, Row},
    patch::{self, Patch},
    plate::{self, Plate},
    Guide, Region, Target,
};
use crate::{mask::Rect, Frame};
type Yuv = [u8; 3];
/// How far past a guide's times the line it points at is followed, in seconds.
const PAST_GUIDE: f64 = 0.5;
/// The share of a line's strokes that have to show for it to be read.
const READ: usize = 69;
fn yuv(f: &Frame, p: usize) -> Yuv {
    let c = p / f.w / 2 * f.w + ((p % f.w) & !1);
    [f.y[p], f.uv[c], f.uv[c + 1]]
}

#[derive(Clone)]
pub(super) struct Cue {
    pub rect: Rect,
    pub ink: Yuv,
    pub probe: Vec<usize>,
    pub white: bool,
    plain: bool,
    pub strength: usize,
}
fn quantile(v: &mut [u8]) -> u8 {
    let n = v.len();
    *v.select_nth_unstable(n / 2).1
}
impl Cue {
    // A pointed line may have a soft glow and no dark border. Require
    // narrow strokes with repeated gaps, one tight colour cluster and a
    // second frame voting for the same shape. Uniform boards fail here.
    fn pointed(f: &Frame, area: Rect) -> Option<Self> {
        let (l, t, r, b) = area;
        let mut pts: [Vec<usize>; 6] = Default::default();
        for y in (t..b).step_by(2) {
            for x in (l..r).step_by(2) {
                let i = y * f.w + x;
                let [a, u, v] = yuv(f, i);
                if a > 214 || u.abs_diff(128).max(v.abs_diff(128)) > 50 {
                    let c = glyph::color(f, x, y);
                    if c != 0 {
                        pts[c].push(i);
                    }
                }
            }
        }
        let (class, mut points) = pts.into_iter().enumerate().max_by_key(|(_, p)| p.len())?;
        if points.len() < 40 {
            return None;
        }
        let ink = std::array::from_fn(|i| {
            quantile(&mut points.iter().map(|&p| yuv(f, p)[i]).collect::<Vec<_>>())
        });
        points.retain(|&p| {
            yuv(f, p)
                .into_iter()
                .zip(ink)
                .all(|(a, b)| a.abs_diff(b) < 13)
        });
        let rect = patch::bounds(&points, f.w)?;
        let (w, h) = (rect.2 - rect.0, rect.3 - rect.1);
        if w < h * 3
            || h < (f.h / 80).max(4)
            || h > f.h / 7
            || points.len() * 7 > w * h
            || points.len() * 48 < w * h
        {
            return None;
        }
        let mut edges = 0;
        for a in points.windows(2) {
            if a[1] > a[0] + 2 {
                edges += 1;
            }
        }
        if edges < 2 * h {
            return None;
        }
        let probe = points
            .iter()
            .step_by(points.len().div_ceil(200))
            .copied()
            .collect();
        Some(Self {
            rect,
            ink,
            probe,
            white: class == 1,
            strength: points.len(),
            plain: true,
        })
    }
    fn find(
        f: &Frame,
        guide: Option<Rect>,
        exclude: &[Rect],
        other: Option<&Frame>,
        upper: bool,
    ) -> Option<Self> {
        if upper {
            let (w, h) = (f.w, f.h);
            // A camera stamp hugs a corner or remains in place. Require the
            // centred, outlined strokes of a line large enough to read.
            let row = glyph::rows(f, Some((0, 0, w, h / 4 + h / 20)), exclude, other)
                .into_iter()
                .filter(|row| {
                    let (l, t, r, b) = row.rect;
                    (l + r).abs_diff(w) <= w / 16
                        && t < h / 4
                        && b - t >= h / 36
                        && r - l >= w / 14
                        && r - l >= 3 * (b - t)
                })
                .max_by_key(|row| row.hits)?;
            return Self::inside(f, row.rect, row.class, row.hits, exclude);
        }
        if let Some(cue) = guide.and_then(|a| Self::pointed(f, a)) {
            return Some(cue);
        }

        let rows = glyph::rows(f, guide, exclude, other);
        let Row {
            mut rect,
            class,
            hits,
        } = *rows.iter().max_by_key(|r| r.hits)?;
        let (_, h) = (f.w, f.h);
        for r in &rows {
            if class == r.class
                && r.hits >= hits / 5
                && r.rect.1 <= rect.3 + h / 18
                && r.rect.3 + h / 18 >= rect.1
            {
                rect = (
                    rect.0.min(r.rect.0),
                    rect.1.min(r.rect.1),
                    rect.2.max(r.rect.2),
                    rect.3.max(r.rect.3),
                );
            }
        }
        Self::inside(f, rect, class, hits, exclude)
    }

    /// The lettering of one colour inside a line's box.
    pub fn inside(
        f: &Frame,
        rect: Rect,
        class: usize,
        hits: usize,
        exclude: &[Rect],
    ) -> Option<Self> {
        let (w, h) = (f.w, f.h);
        if rect.3.saturating_sub(rect.1) > h / 5 {
            return None;
        }
        let mut pts = vec![];
        let margin = (h / 230).max(2) * 5;
        for y in (rect.1..rect.3).step_by(2) {
            for x in (rect.0.max(margin)..rect.2.min(w - margin)).step_by(2) {
                if glyph::color(f, x, y) == class
                    && glyph::contrast(f, x, y, class)
                    && !exclude
                        .iter()
                        .any(|&(l, t, r, b)| x >= l && x < r && y >= t && y < b)
                {
                    pts.push(y * w + x);
                }
            }
        }
        if pts.len() < 30 {
            return None;
        }
        let mut med = [0; 3];
        let probe = pts
            .iter()
            .step_by(pts.len().div_ceil(200))
            .copied()
            .collect::<Vec<_>>();
        for (i, level) in med.iter_mut().enumerate() {
            *level = quantile(&mut probe.iter().map(|&p| yuv(f, p)[i]).collect::<Vec<_>>());
        }
        Some(Self {
            rect,
            ink: med,
            probe,
            white: class == 1,
            plain: false,
            strength: hits,
        })
    }

    // A short caption can sit over a still door or a dark uniform. Check
    // whether its lettering changes independently of the nearby picture.
    // A sign stays put, and a cut to credits changes the surroundings too.
    fn timed(&self, shot: &[Frame], i: usize, j: usize) -> bool {
        let frame = &shot[i];
        let (w, h) = (frame.w, frame.h);
        let (l, t, r, _) = self.rect;
        if t < h / 2 || r - l < w / 8 || j - i < 3 {
            return false;
        }
        let transition = |off: &Frame, on: &Frame| {
            if self.score(off) > 40 {
                return false;
            }
            let near = self.surroundings(off, on);
            near.stay() && near.move_a_little()
        };
        // A repeated background picture can coincide with the very first
        // or last frame of a caption. Check one frame farther inside the
        // same cue before rejecting a line against a nearly still scene.
        (i > 0 && shot[i..i + 2].iter().any(|on| transition(&shot[i - 1], on)))
            || (j < shot.len()
                && shot[j - 2..j]
                    .iter()
                    .rev()
                    .any(|on| transition(&shot[j], on)))
    }

    /// The picture around the line in two frames.
    pub fn surroundings(&self, off: &Frame, on: &Frame) -> Surroundings {
        let (w, h) = (off.w, off.h);
        let (l, t, r, b) = self.rect;
        let (x0, y0, x1, y1) = patch::pad(self.rect, h / 9, (w, h));
        let margin = (h / 48).max(2);
        let mut near = Surroundings::default();
        for y in (y0..y1).step_by((h / 65).max(2)) {
            for x in (x0..x1).step_by((h / 65).max(2)) {
                if x + margin >= l && x < r + margin && y + margin >= t && y < b + margin {
                    continue;
                }
                let p = y * w + x;
                let a = yuv(off, p);
                let b = yuv(on, p);
                near.changed += usize::from(a[0].abs_diff(b[0]) >= 3);
                near.same += usize::from(
                    a[0].abs_diff(b[0]) < 19
                        && a[1].abs_diff(b[1]) < 13
                        && a[2].abs_diff(b[2]) < 13,
                );
                near.count += 1;
            }
        }
        near
    }

    fn like(&self, [y, u, v]: Yuv) -> bool {
        let [c, d, e] = self.ink;
        if self.plain {
            return y.abs_diff(c) < 23 && u.abs_diff(d).max(v.abs_diff(e)) < 22;
        }
        if self.white {
            y > 141 && u.abs_diff(128).max(v.abs_diff(128)) <= 36
        } else {
            y.abs_diff(c) < 39 && u.abs_diff(d).max(v.abs_diff(e)) < 26
        }
    }
    /// Whether the line is in this frame too, a little way off.
    pub fn moved(&self, f: &Frame) -> bool {
        let far = (f.h / 24) as isize;
        let probes = self
            .probe
            .iter()
            .step_by(self.probe.len().div_ceil(80))
            .collect::<Vec<_>>();
        let most = probes.len() / 4;
        let d = (f.h / 230).max(2) * 5;
        let shown = |x: usize, y: usize| {
            x >= d
                && x + d < f.w
                && y < f.h
                && self.like(yuv(f, y * f.w + x))
                && (self.plain || !self.white || glyph::contrast(f, x, y, 1))
        };
        let step = (f.h / 360).max(1);
        (-far..=far).step_by(step).any(|dy| {
            (-far..=far).step_by(step).any(|dx| {
                let mut missed = 0;
                probes.iter().all(|&&p| {
                    let on = (p % f.w)
                        .checked_add_signed(dx)
                        .zip((p / f.w).checked_add_signed(dy))
                        .is_some_and(|(x, y)| shown(x, y));
                    missed += usize::from(!on);
                    missed <= most
                })
            })
        })
    }

    pub fn score(&self, f: &Frame) -> usize {
        self.probe
            .iter()
            .filter(|&&p| {
                self.like(yuv(f, p))
                    && (self.plain || !self.white || glyph::contrast(f, p % f.w, p / f.w, 1))
            })
            .count()
            * 100
            / self.probe.len()
    }
}

/// How many of the points around a line stayed, and how many moved at all.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Surroundings {
    same: usize,
    changed: usize,
    count: usize,
}

impl Surroundings {
    pub fn stay(self) -> bool {
        self.same > 20 && self.same * 4 >= self.count * 3
    }
    /// Another picture altogether.
    pub fn gone(self) -> bool {
        self.same * 2 < self.count
    }
    /// Footage, not a title on a flat card.
    pub fn move_a_little(self) -> bool {
        self.changed * 20 >= self.count
    }
}

#[derive(Clone)]
pub(super) struct Entry {
    track: Track,
    /// Which of the plan's regions it's part of.
    region: usize,
    cue: Cue,
    span: [f64; 2],
    /// When its strokes are there in full. On either side it fades.
    solid: [f64; 2],
    search: Rect,
    backing: Option<Plate>,
    patch: Option<Patch>,
}

impl Entry {
    pub fn solid(self, solid: [f64; 2]) -> Self {
        Self { solid, ..self }
    }

    /// On a plate the scene shows through, which is lifted by how dark it is.
    pub fn see_through(&self) -> bool {
        self.backing.as_ref().is_some_and(|p| !p.opaque())
    }

    /// The same words in the same place.
    pub fn is(&self, other: &Self) -> bool {
        let near = |a: usize, b: usize| a.abs_diff(b) <= 6;
        let (a, b) = (self.cue.rect, other.cue.rect);
        let covers = |one: &Self, two: &Self| {
            two.patch.as_ref().is_none_or(|patch| {
                let (l, t, r, b) = patch.rect;
                let w = patch.width();
                let on = |p: usize| {
                    let (x, y) = (p % w, p / w);
                    (l..r).contains(&x) && (t..b).contains(&y) && patch.covers(x, y)
                };
                let hits = one.cue.probe.iter().filter(|&&p| on(p)).count();
                hits * 10 >= one.cue.probe.len() * 9
            })
        };
        near(a.0, b.0)
            && near(a.1, b.1)
            && near(a.2, b.2)
            && near(a.3, b.3)
            && covers(self, other)
            && covers(other, self)
    }

    pub fn bounds(&self) -> Rect {
        self.backing.as_ref().map_or(self.cue.rect, |p| p.rect)
    }

    fn fill(
        &mut self,
        f: &mut Frame,
        band: &mut Band,
        score: usize,
        plates: &mut Vec<Rect>,
    ) -> Result<bool, String> {
        let Some(patch) = &mut self.patch else {
            let line = (score >= 85).then_some(self.cue.rect);
            return Ok(band.repair(f, self.search, self.cue.ink, line));
        };
        if let Some(backing) = &self.backing {
            backing.restore(f);
        }
        patch.apply(f)?;
        match &self.backing {
            None => patch.texture(f, &[]),
            Some(plate) if !plate.opaque() => {
                plate.stabilize(f);
                plates.push(plate.rect);
            }
            Some(_) => {}
        }
        Ok(true)
    }

    fn method(&self) -> &'static str {
        match &self.backing {
            Some(p) if p.opaque() => "opaque-plate",
            Some(_) => "inverse-plate",
            None if self.patch.is_some() => "strokes",
            None => "tracked-ink",
        }
    }

    /// The fill for a line read on these frames. None where its strokes can't be told apart.
    pub fn read(
        samples: &[Frame],
        mut cue: Cue,
        area: Option<Rect>,
        exclude: &[Rect],
        guided: bool,
    ) -> Option<Self> {
        let (w, h) = (samples.first()?.w, samples.first()?.h);
        let white = white_ink(samples, &cue, area, exclude);
        if let Some(rect) = patch::bounds(&white, w) {
            cue.rect = rect;
        }
        let backing = plate::measure(samples, cue.rect, area).filter(|p| {
            // A cast shadow behind coloured letters can make a dark
            // baseline. A real plate extends past both ends of the ink.
            let pad = (h / 180).max(1);
            cue.white
                || (p.rect.0 + pad < cue.rect.0
                    && p.rect.2 > cue.rect.2 + pad
                    && p.rect.1 + pad <= cue.rect.1
                    && p.rect.3 >= cue.rect.3 + pad)
        });
        let patch = if cue.plain || cue.white || backing.is_some() {
            Some(static_ink(samples, &cue, backing.as_ref(), &white, guided)?)
        } else {
            None
        };
        let (_, t, _, b) = cue.rect;
        Some(Self {
            track: Track::Main,
            region: 0,
            solid: [f64::NEG_INFINITY, f64::INFINITY],
            search: area.unwrap_or((0, t.saturating_sub(h / 18), w, (b + h / 18).min(h))),
            span: [0.; 2],
            cue,
            backing,
            patch,
        })
    }
}

#[derive(Clone, Default)]
pub(super) struct Captions {
    entries: Vec<Entry>,
    /// Lines, and ends of lines, only the look at every frame saw (`flash`).
    brief: Vec<Entry>,
    /// Those that could be read in the frame being repaired.
    read: Vec<(Cue, usize)>,
    band: Band,
}

// Follow a bright fill across the whole letter. A long crossbar can
// have no dark neighbours on its left and right. Require that contrast
// of the connected component, and a stable colour over the cue's life.
fn white_ink(samples: &[Frame], cue: &Cue, guide: Option<Rect>, exclude: &[Rect]) -> Vec<usize> {
    if !cue.white {
        return Vec::new();
    }
    let f = &samples[samples.len() / 2];
    let (w, h) = (f.w, f.h);
    let (mut l, mut t, mut r, mut b) = patch::pad(cue.rect, h / 30, (w, h));
    if let Some((x, y, u, v)) = guide {
        l = l.max(x);
        t = t.max(y);
        r = r.min(u);
        b = b.min(v);
    }
    if l >= r || t >= b {
        return Vec::new();
    }
    // The empty outer ring is the stopping condition in all four directions.
    let stride = r - l + 2;
    let mut pending = vec![false; stride * (b - t + 2)];
    let step = samples.len().div_ceil(7);
    let needed = (2 * samples.len().div_ceil(step)).div_ceil(3);
    let threshold = cue.ink[0].saturating_sub(30).max(165);
    let matches = |frame: &Frame, p: usize| frame.y[p] >= threshold && cue.like(yuv(frame, p));
    for y in t..b {
        for x in l..r {
            let p = y * w + x;
            if !matches(f, p)
                || exclude
                    .iter()
                    .any(|&(x0, y0, x1, y1)| x >= x0 && x < x1 && y >= y0 && y < y1)
            {
                continue;
            }
            let votes = samples
                .iter()
                .step_by(step)
                .filter(|s| matches(s, p) && f.y[p].abs_diff(s.y[p]) < 28)
                .count();
            pending[(y - t + 1) * stride + x - l + 1] = votes >= needed;
        }
    }
    let margin = (h / 230).max(2) * 5;
    let mut stack = Vec::new();
    let mut ink = Vec::new();
    let mut components = Vec::new();
    for start in 0..pending.len() {
        if !std::mem::take(&mut pending[start]) {
            continue;
        }
        let base = ink.len();
        let mut anchors = 0;
        stack.push(start);
        while let Some(k) = stack.pop() {
            let (x, y) = (l + k % stride - 1, t + k / stride - 1);
            ink.push(y * w + x);
            anchors += usize::from(
                cue.plain || (x >= margin && x + margin < w && glyph::contrast(f, x, y, 1)),
            );
            for i in [k - stride, k - 1, k + 1, k + stride] {
                if std::mem::take(&mut pending[i]) {
                    stack.push(i);
                }
            }
        }
        let component = &ink[base..];
        if let Some(rect) = patch::bounds(component, w).filter(|&(x, y, u, v)| {
            anchors > 1
                && anchors * 16 >= component.len()
                && v - y <= h / 7
                && u - x <= w / 6
                && y + h / 64 >= cue.rect.1
                && v <= cue.rect.3 + h / 64
        }) {
            components.push(rect);
        } else {
            ink.truncate(base);
        }
    }
    // An isolated reflection above or below the line can pull a plate
    // edge away from the lettering. Keep punctuation near the main run.
    if !ink.is_empty() {
        let mut ys = ink.iter().map(|&p| p / w).collect::<Vec<_>>();
        let top = *ys.select_nth_unstable(ink.len() / 6).1;
        let bottom = *ys.select_nth_unstable(ink.len() * 5 / 6).1;
        let (mut left, mut right) = (w, 0);
        for (x, y, u, v) in components {
            if y <= bottom && v > top {
                left = left.min(x);
                right = right.max(u);
            }
        }
        ink.retain(|&p| p % w <= right + h / 36 && p % w + h / 36 >= left);
    }
    ink
}

fn static_ink(
    samples: &[Frame],
    cue: &Cue,
    plate: Option<&Plate>,
    white: &[usize],
    guided: bool,
) -> Option<Patch> {
    let f = &samples[samples.len() / 2];
    let size = (f.w, f.h);
    if plate.is_none() && !white.is_empty() {
        // Include the antialiased outer edge of a dark outline.
        let radius = (f.h / 155).max(3) + 1;
        let mut points = patch::expand(white, size, radius, radius);
        if guided {
            points = patch::with_shadow(&samples.iter().collect::<Vec<_>>(), points);
        }
        return Patch::new(size, &points);
    }
    let (l, t, r, b) = plate
        .map(|p| p.rect)
        .unwrap_or_else(|| patch::pad(cue.rect, f.h / 30, size));
    let mut points = vec![];
    let opaque = plate.is_some_and(Plate::opaque);
    let dark_plate = plate.is_some_and(|p| p.transmit < 0.22);
    let border = if dark_plate {
        (f.h / 760).max(1)
    } else if plate.is_some() {
        (f.h / 380).max(2)
    } else {
        0
    };
    for y in t..b {
        for x in l..r {
            let p = y * f.w + x;
            if opaque
                || (x - l).min(r - x - 1).min(y - t).min(b - y - 1) < border
                || (cue.like(yuv(f, p))
                    && (cue.plain
                        || plate.is_some()
                        || (x >= (f.h / 230).max(2) * 5
                            && x + (f.h / 230).max(2) * 5 < f.w
                            && glyph::contrast(f, x, y, 1))))
            {
                points.push(p);
            }
        }
    }
    let d = if cue.plain {
        (f.h / 55).max(4)
    } else if opaque {
        (f.h / 300).max(3)
    } else if dark_plate {
        (f.h / 575).max(2)
    } else if b - t > f.h / 12 {
        (f.h / 400).max(2)
    } else {
        (f.h / 130).max(4)
    };
    let grown = patch::expand(&points, size, d, d);
    Patch::new(size, &grown)
}

/// Search priority also decides which repair to keep where two rows overlap.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Track {
    Guide(usize),
    Main,
    Upper,
    Brief,
}

impl Captions {
    pub fn fit(
        shot: &[Frame],
        exclude: &[Rect],
        guides: &[Guide],
        duration: f64,
        regions: &mut Vec<Region>,
        upper_area: &mut impl FnMut(Rect, [f64; 2]) -> Option<Rect>,
    ) -> Result<Self, String> {
        let mut out = Self::default();
        // Guides add independent rows. A left-aligned translation must not
        // replace the regular captions above it or extend into the next cue.
        let tracks = guides
            .iter()
            .enumerate()
            .filter(|(_, g)| g.kind == Target::Subtitle)
            .map(|(index, g)| (Track::Guide(index), Some(g)))
            .chain([(Track::Main, None), (Track::Upper, None)]);
        for search in tracks {
            out.scan(shot, exclude, search, duration, regions, upper_area)?;
        }
        Ok(out)
    }

    /// Takes in what the look at every frame found. A line the samples also
    /// saw stays one line, with the frames on either side they didn't. A guide
    /// vouches for what's inside it, and takes the line to its real ends if
    /// they're only just past the times it was given.
    pub fn add(
        &mut self,
        flashes: &Flashes,
        guides: &[(usize, Rect, [f64; 2])],
        regions: &mut Vec<Region>,
        keep: impl Fn(Rect) -> bool,
    ) -> Vec<Region> {
        let mut unsure = Vec::new();
        for flash in &flashes.0 {
            let entry = &flash.entry;
            let bounds = entry.bounds();
            let [start, end] = flash.span;
            let mut guided = false;
            for &(guide, area, [from, to]) in guides {
                let shared = (bounds.2.min(area.2)).saturating_sub(bounds.0.max(area.0))
                    * (bounds.3.min(area.3)).saturating_sub(bounds.1.max(area.1));
                let whole = (bounds.2 - bounds.0) * (bounds.3 - bounds.1);
                if start >= to || end <= from || shared * 10 < whole * 7 {
                    continue;
                }
                guided = true;
                let near = |at: f64, edge: f64| {
                    if (at - edge).abs() <= PAST_GUIDE {
                        at
                    } else {
                        edge
                    }
                };
                let span = [
                    if start < from {
                        near(start, from)
                    } else {
                        start
                    },
                    if end > to { near(end, to) } else { end },
                ];
                regions.push(Region {
                    kind: "subtitle",
                    guide: Some(guide),
                    method: entry.method(),
                    bounds,
                    span: [span[0].max(0.), span[1]],
                });
                self.brief.push(Entry {
                    track: Track::Brief,
                    region: regions.len() - 1,
                    span,
                    ..entry.clone()
                });
            }
            if keep(bounds) {
                continue;
            }
            if !flash.proven {
                if flash.likely && !guided {
                    unsure.push(Region {
                        kind: "subtitle",
                        guide: None,
                        method: entry.method(),
                        bounds,
                        span: [start.max(0.), end],
                    });
                }
                continue;
            }
            let same = self.entries.iter().find(|e| {
                let span = regions[e.region].span;
                regions[e.region].guide.is_none()
                    && span[0] < end
                    && start < span[1]
                    && crate::mask::overlaps(e.cue.rect, entry.cue.rect)
            });
            let region = if let Some(line) = same {
                let region = &mut regions[line.region];
                region.span = [region.span[0].min(start.max(0.)), region.span[1].max(end)];
                line.region
            } else {
                regions.push(Region {
                    kind: "subtitle",
                    guide: None,
                    method: entry.method(),
                    bounds,
                    span: [start.max(0.), end],
                });
                regions.len() - 1
            };
            self.brief.push(Entry {
                track: Track::Brief,
                region,
                span: flash.span,
                ..entry.clone()
            });
        }
        // What the samples took is no longer in question.
        unsure.retain(|one| {
            !regions.iter().any(|r| {
                r.span[0] < one.span[1]
                    && one.span[0] < r.span[1]
                    && crate::mask::overlaps(r.bounds, one.bounds)
            })
        });
        unsure
    }

    fn scan(
        &mut self,
        shot: &[Frame],
        exclude: &[Rect],
        (track, guide): (Track, Option<&Guide>),
        duration: f64,
        regions: &mut Vec<Region>,
        upper_area: &mut impl FnMut(Rect, [f64; 2]) -> Option<Rect>,
    ) -> Result<(), String> {
        let (w, h) = (shot[0].w, shot[0].h);
        let upper = track == Track::Upper;
        let area = guide.map(|g| g.rect(w, h));
        let mut i = 0;
        let step = duration / shot.len() as f64;
        while i < shot.len() {
            let time = shot[i].pts.seconds();
            if guide.is_some_and(|g| time < g.start || time >= g.end) {
                i += 1;
                continue;
            }
            let Some(mut cue) = Cue::find(&shot[i], area, exclude, shot.get(i + 1), upper) else {
                i += 1;
                continue;
            };
            let mut j = i + 1;
            // Blending the yellow fill with its dark outline can lower the
            // score even against the frame used to identify the words.
            let matching = if upper && !cue.white {
                (cue.score(&shot[i]) * 4 / 5).clamp(52, 69)
            } else {
                69
            };
            while j < shot.len()
                && cue.score(&shot[j]) > matching
                && guide.is_none_or(|g| shot[j].pts.seconds() < g.end)
            {
                j += 1;
            }
            if j - i < 2 && (cue.plain || ((cue.white || cue.strength < 260) && guide.is_none())) {
                i += 1;
                continue;
            }
            if let Some(middle) =
                Cue::find(&shot[(i + j) / 2], area, exclude, Some(&shot[i]), upper)
            {
                if middle.score(&shot[i]) > 78 {
                    cue = middle;
                }
            }
            let samples = &shot[i..j];
            // A single noisy sample can mask the start of a line from the
            // row detector. Recheck it using the now-known lettering.
            let time = if i > 0 && cue.score(&shot[i - 1]) > 78 {
                shot[i - 1].pts.seconds().max(guide.map_or(0., |g| g.start))
            } else {
                time
            };
            let span = [
                (time - step).max(guide.map_or(0., |g| g.start)),
                (shot[j - 1].pts.seconds() + 2. * step).min(guide.map_or(duration, |g| g.end)),
            ];
            // A ticking clock changes a few digits but most of the same
            // strokes remain. Look for the words actually leaving the frame.
            if upper && !shot.iter().any(|f| cue.score(f) < 40) {
                i = j;
                continue;
            }
            let Some(mut entry) = Entry::read(samples, cue, area, exclude, guide.is_some()) else {
                i = j;
                continue;
            };
            let cue = &entry.cue;
            if cue.white
                && entry.backing.is_none()
                && guide.is_none()
                && (cue.ink[0] < 203
                    || cue.strength < 160
                    // Keep still titles and credits on a flat background.
                    || (samples.len() >= 4 && !super::logos::changing(samples, cue.rect) && !cue.timed(shot,i,j)))
            {
                i = j;
                continue;
            }
            let bounds = entry.bounds();
            if upper {
                let Some(rect) = upper_area(bounds, span) else {
                    i = j;
                    continue;
                };
                entry.search = rect;
            }
            if entry.patch.is_some() {
                // A long run of changing 4K plates can otherwise accumulate
                // a full brush for every sample, multiplied by the workers.
                let area = |r: Rect| (r.2 - r.0) * (r.3 - r.1);
                let used = self
                    .entries
                    .iter()
                    .filter_map(|e| e.patch.as_ref())
                    .map(|p| area(p.rect))
                    .sum::<usize>();
                if used + area(bounds) > 5_000_000 {
                    // A guide has this line already.
                    if guide.is_none()
                        && self.entries.iter().any(|e| {
                            e.track != track
                                && time < e.span[1]
                                && shot[j - 1].pts.seconds() >= e.span[0]
                                && crate::mask::overlaps(e.cue.rect, entry.cue.rect)
                        })
                    {
                        i = j;
                        continue;
                    }
                    return Err("Too many large caption masks. Try a shorter preview.".into());
                }
            }
            regions.push(Region {
                kind: "subtitle",
                guide: if let Track::Guide(i) = track {
                    Some(i)
                } else {
                    None
                },
                method: entry.method(),
                bounds,
                span: [
                    time,
                    (shot[j - 1].pts.seconds() + step).min(guide.map_or(duration, |g| g.end)),
                ],
            });
            self.entries.push(Entry {
                track,
                region: regions.len() - 1,
                span,
                ..entry
            });
            i = j;
        }
        Ok(())
    }
    /// Gives the see-through plates it lifted, and every line it repaired.
    pub fn apply(
        &mut self,
        f: &mut Frame,
        policy: &mut Option<&mut crate::Repair>,
    ) -> Result<(Vec<Rect>, Vec<Rect>), String> {
        let at = f.pts.seconds();
        let mut choices = self
            .entries
            .iter_mut()
            .filter(|e| {
                at >= e.span[0]
                    && at < e.span[1]
                    && policy.as_ref().is_none_or(|p| p.automatic(e.region, at))
            })
            .map(|e| (e.cue.score(f), e))
            .collect::<Vec<_>>();
        choices.sort_by_key(|(score, e)| (e.track, std::cmp::Reverse(*score)));
        // The next words can cover half of this line's strokes by chance, and
        // its brush would leave them in pieces. Theirs fits better.
        let mut brief = self
            .brief
            .iter_mut()
            .filter(|e| {
                at >= e.span[0]
                    && at < e.span[1]
                    && policy.as_ref().is_none_or(|p| p.automatic(e.region, at))
            })
            .map(|e| (e.cue.score(f), e))
            .collect::<Vec<_>>();
        brief.sort_by_key(|(_, e)| std::cmp::Reverse(e.cue.strength));
        choices.retain(|(score, line)| {
            !brief.iter().any(|(better, e)| {
                *better > score + 12 && crate::mask::overlaps(e.cue.rect, line.cue.rect)
            })
        });
        self.read.clear();
        if policy.is_some() {
            let all = choices.iter().chain(&brief);
            let read = all.filter(|(score, _)| *score > READ);
            self.read
                .extend(read.map(|(_, e)| (e.cue.clone(), e.region)));
        }
        let mut placed = Vec::new();
        let mut plates = Vec::new();
        for (score, e) in choices {
            if placed
                .iter()
                .any(|&(track, rect)| track == e.track || crate::mask::overlaps(rect, e.cue.rect))
            {
                continue;
            }
            if (e.patch.is_some() || e.track == Track::Upper) && score < 52 {
                continue;
            }
            if !e.fill(f, &mut self.band, score, &mut plates)? {
                continue;
            }
            if let Some(p) = policy.as_mut() {
                p.applied(e.region);
            }
            placed.push((e.track, e.cue.rect));
        }
        for (score, e) in brief {
            let solid = at >= e.solid[0] && at < e.solid[1];
            if (solid && e.patch.is_some() && score < 52)
                || placed
                    .iter()
                    .any(|&(_, rect)| crate::mask::overlaps(rect, e.cue.rect))
                || !e.fill(f, &mut self.band, 100, &mut plates)?
            {
                continue;
            }
            if let Some(p) = policy.as_mut() {
                p.applied(e.region);
            }
            placed.push((e.track, e.cue.rect));
        }
        let placed = placed.into_iter().map(|(_, rect)| rect).collect();
        Ok((plates, placed))
    }

    /// The regions whose words can still be read after the repair.
    pub fn left(&self, f: &Frame) -> Vec<usize> {
        self.read
            .iter()
            .filter(|(cue, _)| cue.score(f) > READ)
            .map(|&(_, region)| region)
            .collect()
    }
}
