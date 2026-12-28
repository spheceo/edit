//! A timestamp, ID and camera badge can share the header with subtitles.
//! Preserve the header except for a measured, changing line of lettering
//! or a timed guide to a publisher mark. A ticking clock also protects
//! persistent lettering of the same size, like the date and unit ID.
//! At the bottom corners, keep repeated neutral strokes with dark edges.
//! Restore only the pixels visible in this frame.

use super::{
    patch::{self, Patch},
    Guide,
};
use crate::{
    mask::{overlaps, Rect},
    Frame,
};
use std::borrow::Cow;

fn ink(f: &Frame, p: usize) -> bool {
    let c = p / f.w / 2 * f.w + ((p % f.w) & !1);
    f.y[p] > 160 && f.uv[c].abs_diff(128) < 25 && f.uv[c + 1].abs_diff(128) < 25
}

/// Neutral strokes brighter than `floor` in the same place in at least one of
/// `most` samples.
fn stable(shot: &[&Frame], (l, t, r, b): Rect, floor: u8, most: usize) -> Vec<usize> {
    let (w, h) = (shot[0].w, shot[0].h);
    let step = shot.len().div_ceil(16);
    let n = shot.len().div_ceil(step);
    let d = (h / 240).max(2);
    let mut out = Vec::new();
    for y in t.max(d)..b.min(h - d) {
        for x in l.max(d)..r.min(w - d) {
            let p = y * w + x;
            let mut count = 0;
            for f in shot.iter().step_by(step) {
                if ink(f, p)
                    && f.y[p] > floor
                    && [p - d, p + d, p - d * w, p + d * w]
                        .iter()
                        .any(|&q| f.y[p].saturating_sub(f.y[q]) > 65)
                {
                    count += 1;
                }
            }
            if most * count >= n {
                out.push(p);
            }
        }
    }
    out
}

// Compact persistent corner strips get no automatic logo repair. The
// publisher bugs we remove can be much larger, even in the same corner.
pub(super) fn protected(rect: Rect, size: (usize, usize)) -> bool {
    rect.1 < size.1 / 6 || corner_strip(rect, size)
}

pub(super) fn corner_strip((l, t, r, b): Rect, (w, h): (usize, usize)) -> bool {
    b > h * 96 / 100 && b - t <= h / 12 && r - l > 2 * (b - t) && (r < w * 2 / 5 || l > w * 3 / 5)
}

/// Rows `save` keeps of the picture's top.
fn header_rows(h: usize) -> usize {
    2 * h.div_ceil(12)
}

/// Lines of small lettering among `points`: a camera's date, time or ID, or a
/// publisher's tag. A window frame or a lamp has the brightness but not the
/// row of letters.
fn lines(points: &[usize], (w, h): (usize, usize)) -> Vec<Rect> {
    let mut rows = vec![0usize; header_rows(h)];
    for &p in points {
        if let Some(n) = rows.get_mut(p / w) {
            *n += 1;
        }
    }
    let threshold = (w / 160).max(4);
    let gap = (h / 270).max(1);
    let mut out = Vec::new();
    let mut y = 0;
    while y < rows.len() {
        if rows[y] < threshold {
            y += 1;
            continue;
        }
        let top = y;
        let mut end = y + 1;
        while y < rows.len() && y <= end + gap {
            if rows[y] >= threshold {
                end = y + 1;
            }
            y += 1;
        }
        if end - top < (h / 90).max(4) {
            continue;
        }
        let mut band = points
            .iter()
            .copied()
            .filter(|p| (top..end).contains(&(p / w)))
            .collect::<Vec<_>>();
        band.sort_unstable_by_key(|p| p % w);
        // Words of one field. The date and a unit ID can sit at opposite sides.
        let apart = (3 * (end - top)).min(w / 24);
        let fields = band
            .chunk_by(|a, b| b % w - a % w < apart)
            .collect::<Vec<_>>();
        if fields.len() > 1 {
            // A tall tag on one side shares its rows with two lines on the other.
            for field in fields {
                out.extend(lines(field, (w, h)));
            }
            continue;
        }
        let (l, r) = (band[0] % w, band[band.len() - 1] % w);
        let letters = band.windows(2).filter(|x| x[1] % w > x[0] % w + 1).count();
        if end - top <= h / 14 && r - l >= w / 14 && letters >= 5 {
            out.push((l, top, r + 1, end));
        }
    }
    out
}

#[derive(Clone, Default)]
pub(super) struct Camera {
    header: Vec<u8>,
    /// Where captions and guides may repair the header, and when. Even pixels, for the chroma.
    open: Vec<(Rect, [f64; 2])>,
    /// The camera's own lines up there, put back whatever overlaps them.
    stamp: Vec<Rect>,
    bottom: Vec<Rect>,
    pub top: Option<Patch>,
    anchors: Vec<usize>,
}

// Count registered bright strokes beside darker pixels. A bright sky or a
// blurred transition should not match merely because the row got brighter.
fn hits(f: &Frame, anchors: &[usize]) -> usize {
    let d = (f.h / 240).max(2);
    anchors
        .iter()
        .filter(|&&p| {
            ink(f, p)
                && [p - d, p + d, p - d * f.w, p + d * f.w]
                    .iter()
                    .any(|&q| f.y[p].saturating_sub(f.y[q]) > 45)
        })
        .count()
}

// AXON places a unit ID below the date. Other cameras put the ID beside
// the time. Separate those fields before looking for changing digits.
fn timestamp(shot: &[Frame]) -> Option<Vec<usize>> {
    let (w, h) = (shot[0].w, shot[0].h);
    let all = shot.iter().collect::<Vec<_>>();
    let points = stable(&all, (w / 2, 0, w, h / 7), 198, 2);
    let mut rows = vec![0; h / 7];
    for &i in &points {
        rows[i / w] += 1;
    }
    // A flare behind the clock can join both lines or add a few dense
    // pixels above them. Measure the line against its own peak.
    let threshold = (w / 90).max(4).max(*rows.iter().max()? / 4);
    let mut start = 0;
    let height = loop {
        start += rows.get(start..)?.iter().position(|&n| n >= threshold)?;
        let h1 = rows[start..]
            .iter()
            .take_while(|&&n| n >= threshold)
            .count();
        if h1 >= (h / 90).max(4) {
            if h1 > h / 18 {
                return None;
            }
            break h1;
        }
        start += h1;
    };
    let mut strokes = points
        .into_iter()
        .filter(|p| (start..start + height).contains(&(p / w)))
        .collect::<Vec<_>>();
    let (l, _, r, _) = patch::bounds(&strokes, w)?;
    if r - l < w / 8 || strokes.len() < w / 2 {
        return None;
    }
    // A device number is a long, separate field. A shorter UTC offset
    // after a normal space belongs to the time. Split independently of
    // motion because the unit itself can change during a cut.
    let mut columns = vec![false; w];
    for &p in &strokes {
        columns[p % w] = true;
    }
    let mut prev = l;
    for (x, &marked) in columns.iter().enumerate().take(r).skip(l + 1) {
        if !marked {
            continue;
        }
        let gap = x - prev;
        if prev - l >= w / 8
            && (2 * gap >= 3 * height || (5 * gap >= 4 * height && r - x >= 6 * height))
        {
            strokes.retain(|p| p % w < x);
            break;
        }
        prev = x;
    }
    // A missing or partially obscured banner must not count as all the
    // digits ticking at once, or turn static text into a working clock.
    let visible: Vec<_> = shot
        .iter()
        .filter(|f| 5 * hits(f, &strokes) >= 4 * strokes.len())
        .collect();
    if visible.len() < 2 {
        return None;
    }
    let changed = strokes
        .iter()
        .filter(|&&p| visible.iter().any(|f| f.y[p] < 110))
        .count();
    (changed >= height && changed * 3 < strokes.len()).then_some(strokes)
}

/// Whether a letter of a line changes while the rest stays: a clock's digits.
/// A tag's and a unit ID's never do. Compression frays the edges of every
/// letter a little, so a digit has to lose a good part of its strokes.
fn ticks(shot: &[&Frame], points: &[usize], (l, t, r, b): Rect) -> bool {
    let w = shot[0].w;
    let cell = (b - t).max(4);
    let strokes = points
        .iter()
        .copied()
        .filter(|p| (l..r).contains(&(p % w)) && (t..b).contains(&(p / w)))
        .collect::<Vec<_>>();
    let mut held = vec![0usize; (r - l).div_ceil(cell)];
    for &p in &strokes {
        held[(p % w - l) / cell] += 1;
    }
    let mut seen = 0;
    let mut changed = 0;
    for f in shot {
        if 10 * hits(f, &strokes) < 7 * strokes.len() {
            continue;
        }
        seen += 1;
        let mut lost = vec![0usize; held.len()];
        for &p in strokes.iter().filter(|&&p| f.y[p] < 110) {
            lost[(p % w - l) / cell] += 1;
        }
        changed += usize::from(
            lost.iter()
                .zip(&held)
                .any(|(&lost, &held)| held >= cell && 4 * lost >= held),
        );
    }
    // Once can be somebody walking behind it.
    seen >= 2 && changed >= 2
}

impl Camera {
    // Repeated edges in a short shot can join a changing caption to
    // the stationary camera readout. Classifying the union as a publisher
    // logo would hide half the line from the subtitle detector.
    pub fn includes_readout(&self, (x, y, r, b): Rect) -> bool {
        r - x >= 4 * (b - y)
            && self.bottom.iter().any(|&(l, t, right, foot)| {
                2 * right.min(r).saturating_sub(l.max(x)) >= right - l
                    && 2 * foot.min(b).saturating_sub(t.max(y)) >= foot - t
            })
    }

    pub fn clear_bottom(&self) -> bool {
        self.bottom.is_empty()
    }
    pub fn find(shot: &[Frame], remove_timestamp: bool) -> Self {
        let (w, h) = (shot[0].w, shot[0].h);
        let mut camera = Self::default();
        let pad = (h / 270).max(2);
        let all = shot.iter().collect::<Vec<_>>();
        for (l, r) in [(0, w / 3), (w * 2 / 3, w)] {
            let points = stable(&all, (l, h * 94 / 100, r, h - pad), 160, 2);
            if let Some(bounds) = patch::bounds(&points, w) {
                if points.len() > w / 5 && bounds.2 - bounds.0 > w / 12 {
                    camera.bottom.push(patch::pad(bounds, pad, (w, h)));
                }
            }
        }
        if remove_timestamp {
            camera.top = timestamp(shot).and_then(|mut points| {
                let (l, t, r, b) = patch::bounds(&points, w)?;
                camera.anchors.clone_from(&points);
                // Include all positions taken by changing seconds. Keep the
                // vertical limits on the first line and skip coloured emblems.
                for y in t..b {
                    for x in l..r {
                        let p = y * w + x;
                        if shot
                            .iter()
                            .step_by(shot.len().div_ceil(24))
                            .any(|f| ink(f, p))
                        {
                            points.push(p);
                        }
                    }
                }
                let mask = patch::expand(&points, (w, h), pad + 1, pad + 1);
                Patch::new((w, h), &mask)
            });
        }
        camera
    }

    /// Opens the header to the guides drawn there, and gives the guides to
    /// look for. A camera's stamp is measured across the recording and before
    /// and after the pop-up. A guide over one is refused, or in one window of
    /// a long recording left out there.
    pub fn open<'a>(
        &mut self,
        reference: Option<&[Frame]>,
        shot: &[Frame],
        guides: &'a [Guide],
        strict: bool,
    ) -> Result<Cow<'a, [Guide]>, String> {
        let (w, h) = (shot[0].w, shot[0].h);
        let strip = (0, 0, w, header_rows(h));
        let above = |g: &Guide| overlaps(g.rect(w, h), strip);
        if !guides.iter().any(above) {
            return Ok(Cow::Borrowed(guides));
        }
        let clear = shot
            .iter()
            .filter(|f| {
                let t = f.pts.seconds();
                !guides.iter().any(|g| above(g) && t >= g.start && t < g.end)
            })
            .collect::<Vec<_>>();
        self.read_stamp(shot, reference, clear);
        let mut guides = Cow::Borrowed(guides);
        for i in 0..guides.len() {
            let g = &guides[i];
            if !above(g) {
                continue;
            }
            let rect = g.rect(w, h);
            if let Some(&(l, t, r, b)) = self.stamp.iter().find(|line| overlaps(**line, rect)) {
                if strict {
                    let share = |n: usize, of: usize| n as f64 / of as f64;
                    return Err(format!(
                        "Guide {} covers the camera's own text at [{:.3}, {:.3}, {:.3}, {:.3}] (a clock ticks there or beside it). It's protected: keep the guide off it.",
                        i + 1, share(l, w), share(t, h), share(r, w), share(b, h)
                    ));
                }
                let g = &mut guides.to_mut()[i];
                (g.start, g.end) = (0., 0.);
                continue;
            }
            self.allow(patch::pad(rect, h / 30, (w, h)), [g.start, g.end]);
        }
        Ok(guides)
    }

    fn read_stamp<'a>(
        &mut self,
        shot: &'a [Frame],
        reference: Option<&'a [Frame]>,
        clear: Vec<&'a Frame>,
    ) {
        let (w, h) = (shot[0].w, shot[0].h);
        let strip = (0, 0, w, header_rows(h));
        let mut seen = Vec::new();
        if let Some(refs) = reference {
            // No caption stays for a third of a recording.
            seen.push((refs.iter().collect::<Vec<_>>(), 3));
        }
        if clear.len() >= 4 {
            seen.push((clear, 2));
        }
        if seen.is_empty() {
            seen.push((shot.iter().collect(), 2));
        }
        let pad = (h / 135).max(2);
        let clock = timestamp(shot).and_then(|points| patch::bounds(&points, w));
        let mut clocks = clock.into_iter().collect::<Vec<_>>();
        let mut stay = clocks.clone();
        for (frames, most) in &seen {
            let points = stable(frames, strip, 160, *most);
            for line in lines(&points, (w, h)) {
                if ticks(frames, &points, line) {
                    clocks.push(line);
                }
                stay.push(line);
            }
        }
        // A camera writes all its lines in one size.
        let tall = |(_, t, _, b): Rect| b - t;
        self.stamp = stay
            .into_iter()
            .filter(|&line| {
                clocks.iter().any(|&clock| {
                    2 * tall(line) <= 3 * tall(clock) && 2 * tall(clock) <= 3 * tall(line)
                })
            })
            .map(|line| patch::pad(line, pad, (w, h)))
            .collect();
    }

    /// No timed guide means we can wait for evidence of captions before
    /// measuring the stamp. Prefer independent keyframes to window edges
    /// visible through the lettering in a single shot.
    pub fn caption(
        &mut self,
        shot: &[Frame],
        reference: Option<&[Frame]>,
        bounds: Rect,
        span: [f64; 2],
    ) -> Option<Rect> {
        if self.open.is_empty() && self.stamp.is_empty() {
            self.read_stamp(shot, reference, vec![]);
        }
        if self.stamp.iter().any(|&line| overlaps(line, bounds)) {
            return None;
        }
        let (w, h) = (shot[0].w, shot[0].h);
        // A full stop can be one letter beyond the last strong strokes.
        // Leave less room above the lettering, where the clock may be.
        let (l, _, r, _) = patch::pad(bounds, h / 18, (w, h));
        let (_, t, _, b) = patch::pad(bounds, h / 36, (w, h));
        let search = (l, t, r, b);
        self.allow(search, span);
        Some(search)
    }

    // The repair's soft edge and a shadow reach past the lettering.
    fn allow(&mut self, (l, t, r, b): Rect, span: [f64; 2]) {
        let even = (l & !1, t & !1, (r + 1) & !1, (b + 1) & !1);
        self.open.push((even, span));
    }

    pub fn save(&mut self, f: &Frame) -> Vec<(usize, u8, [u8; 2])> {
        // The feather around an otherwise valid guide can cross into the
        // header. Restore both planes before any explicit timestamp repair.
        let n = header_rows(f.h) / 2 * f.w;
        self.header.clear();
        self.header.extend_from_slice(&f.y[..2 * n]);
        self.header.extend_from_slice(&f.uv[..n]);
        let mut out = vec![];
        for &(l, t, r, b) in &self.bottom {
            for y in t..b {
                for x in l..r {
                    let p = y * f.w + x;
                    if ink(f, p)
                        || (x > 0 && ink(f, p - 1))
                        || (x + 1 < f.w && ink(f, p + 1))
                        || (y > 0 && ink(f, p - f.w))
                        || (y + 1 < f.h && ink(f, p + f.w))
                    {
                        let c = (y / 2) * f.w + (x & !1);
                        out.push((p, f.y[p], [f.uv[c], f.uv[c + 1]]));
                    }
                }
            }
        }
        out
    }
    pub fn restore(
        &mut self,
        f: &mut Frame,
        points: &[(usize, u8, [u8; 2])],
        explicit: Option<&mut crate::Repair>,
    ) -> Result<bool, String> {
        let n = self.header.len() / 3;
        let at = f.pts.seconds();
        let within = |(l, t, r, b): Rect, x: usize, y: usize| x >= l && x < r && y >= t && y < b;
        let open = self
            .open
            .iter()
            .filter(|(_, span)| at >= span[0] && at < span[1])
            .map(|&(rect, _)| rect)
            .collect::<Vec<_>>();
        if open.is_empty() {
            f.y[..2 * n].copy_from_slice(&self.header[..2 * n]);
            f.uv[..n].copy_from_slice(&self.header[2 * n..]);
        } else {
            // What the caption or guide repaired up there stays. It's then the header to
            // go back to, should a drawn fill reach in as well.
            let w = f.w;
            let repaired = |x: usize, y: usize| {
                open.iter().any(|&r| within(r, x, y))
                    && !self.stamp.iter().any(|&r| within(r, x, y))
            };
            for (p, saved) in self.header[..2 * n].iter_mut().enumerate() {
                if repaired(p % w, p / w) {
                    *saved = f.y[p];
                } else {
                    f.y[p] = *saved;
                }
            }
            for (p, saved) in self.header[2 * n..].iter_mut().enumerate() {
                if repaired(p % w, p / w * 2) {
                    *saved = f.uv[p];
                } else {
                    f.uv[p] = *saved;
                }
            }
        }
        if let Some(repair) = explicit {
            // A manually drawn fill can target the upper left. Guard the
            // camera clock and ID even if the box's feather overlaps them.
            if repair.has_explicit() {
                repair.explicit(f)?;
                let left = (f.w / 2) & !1;
                for (plane, saved) in [
                    (&mut f.y[..2 * n], &self.header[..2 * n]),
                    (&mut f.uv[..n], &self.header[2 * n..]),
                ] {
                    for (row, before) in plane.chunks_exact_mut(f.w).zip(saved.chunks_exact(f.w)) {
                        row[left..].copy_from_slice(&before[left..]);
                    }
                }
            }
        }
        for &(p, y, c) in points {
            f.y[p] = y;
            let i = (p / f.w / 2) * f.w + ((p % f.w) & !1);
            f.uv[i..i + 2].copy_from_slice(&c);
        }
        if let Some(top) = &mut self.top {
            if 3 * hits(f, &self.anchors) >= self.anchors.len() {
                top.apply(f)?;
                return Ok(true);
            }
        }
        Ok(false)
    }
}
