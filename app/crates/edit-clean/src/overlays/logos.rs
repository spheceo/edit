//! Vote for stationary, signed colour edges on independent source samples.
//! A candidate must also be present in the requested excerpt. Re-check its
//! signature at render time so that a cutaway without the mark is a no-op.
//! Solid ink has little temporal variance. The rest needs an inverse blend.

use super::{
    alpha::Layer,
    clock,
    patch::{self, Patch},
    Guide, Target,
};
use crate::{
    mask::{overlaps, Rect},
    Frame,
};

#[derive(Clone, Copy)]
struct Probe {
    i: usize,
    j: usize,
    uv: bool,
    sign: i32,
}

impl Probe {
    fn vote(self, f: &Frame) -> i32 {
        let plane = if self.uv { &f.uv } else { &f.y };
        (i32::from(plane[self.i]) - i32::from(plane[self.j])).clamp(-12, 12) * self.sign
    }
}

fn visible(probes: &[Probe], f: &Frame) -> bool {
    probes.len() >= 12 && probes.iter().map(|p| p.vote(f)).sum::<i32>() >= 2 * probes.len() as i32
}

fn edge(frames: &[Frame], x: usize, y: usize, s: usize) -> Option<Probe> {
    let w = frames[0].w;
    let p = y * w + x;
    let c = y / 2 * w + (x & !1);
    let mut best = None;
    let mut threshold = frames.len() as i32 * 13 / 2;
    for (dy, dc) in [(s, s), (w * s, w * (s / 2))] {
        for (i, j, uv) in [
            (p, p + dy, false),
            (c, c + dc, true),
            (c + 1, c + dc + 1, true),
        ] {
            let mut probe = Probe { i, j, uv, sign: 1 };
            let strength = frames.iter().map(|f| probe.vote(f)).sum::<i32>();
            if strength.abs() > threshold {
                threshold = strength.abs();
                probe.sign = strength.signum();
                best = Some(probe);
            }
        }
    }
    best
}

fn candidates(reference: Option<&[Frame]>, shot: &[Frame]) -> Vec<Rect> {
    let refs = reference.unwrap_or(shot);
    let (w, h) = (refs[0].w, refs[0].h);
    let s = (h / 270).max(2) & !1;
    let cell = s * 4;
    let (cols, rows) = (w.div_ceil(cell), h.div_ceil(cell));
    let mut votes = vec![0u8; cols * rows];
    for y in (h / 5..h - s).step_by(s) {
        for x in (s..w - s).step_by(s) {
            if let Some(p) = edge(refs, x, y, s) {
                // On a standalone clip a long caption can dominate the
                // average. Only group edges found throughout the clip.
                if reference.is_none()
                    && shot.chunks(shot.len().div_ceil(3)).any(|group| {
                        group.iter().map(|f| p.vote(f)).sum::<i32>() < group.len() as i32 * 7
                    })
                {
                    continue;
                }
                if shot.iter().step_by(4).map(|f| p.vote(f)).sum::<i32>()
                    >= shot.len().div_ceil(4) as i32 * 4
                {
                    votes[y / cell * cols + x / cell] += 1;
                }
            }
        }
    }
    let mut result = vec![];
    for seed in 0..votes.len() {
        if votes[seed] < 3 {
            continue;
        }
        let mut todo = vec![seed];
        let mut b = (w, h, 0, 0);
        let mut count = 0;
        while let Some(i) = todo.pop() {
            if votes[i] < 2 {
                continue;
            }
            count += u32::from(votes[i]);
            votes[i] = 0;
            let (x, y) = (i % cols, i / cols);
            b = (
                b.0.min(x * cell),
                b.1.min(y * cell),
                b.2.max(((x + 1) * cell).min(w)),
                b.3.max(((y + 1) * cell).min(h)),
            );
            for yy in y.saturating_sub(2)..=(y + 2).min(rows - 1) {
                for xx in x.saturating_sub(3)..=(x + 3).min(cols - 1) {
                    if votes[yy * cols + xx] >= 2 {
                        todo.push(yy * cols + xx);
                    }
                }
            }
        }
        let (bw, bh) = (b.2 - b.0, b.3 - b.1);
        if count >= 30
            && bw >= cell * 3
            && bh >= cell * 2
            && bh <= h / 4
            && bw * bh <= w * h / 8
            && !clock::protected(b, (w, h))
        {
            result.push(b);
        }
    }
    result
}

fn signature(refs: &[Frame], rect: Rect) -> Vec<Probe> {
    let (w, h) = (refs[0].w, refs[0].h);
    let step = (h / 270).max(2) & !1;
    let mut probes = vec![];
    for y in (rect.1..rect.3.min(h - step)).step_by(step) {
        for x in (rect.0..rect.2.min(w - step)).step_by(step) {
            if let Some(p) = edge(refs, x, y, step) {
                probes.push(p);
            }
        }
    }
    probes
}

// A sign, coat or car may linger near one spot. A graphic stays on the
// same pixels. Compare its edge alignment with a small shift in each
// direction. Only necessary when the excerpt is our sole reference.
fn registered(frames: &[Frame], probes: &[Probe]) -> bool {
    if probes.is_empty() {
        return false;
    }
    let stride = probes.len().div_ceil(200);
    let points = probes.iter().step_by(stride);
    let n = points.len() as i32;
    // New words can stay centred on the same baseline. At least a
    // quarter of the measured edges must retain their own polarity
    // and contrast, independent of the line's overall alignment.
    let fixed = points
        .clone()
        .filter(|p| frames.iter().map(|f| p.vote(f)).sum::<i32>() >= 10 * frames.len() as i32)
        .count();
    if fixed * 4 < points.len() {
        return false;
    }
    let aligned = frames
        .iter()
        .filter(|f| {
            let score = |x: isize, y: isize| {
                points
                    .clone()
                    .map(|p| {
                        let data = if p.uv { &f.uv } else { &f.y };
                        let off = x + f.w as isize * if p.uv { y / 2 } else { y };
                        let at = |i: usize| {
                            let col = (i % f.w).checked_add_signed(x)?;
                            if col >= f.w {
                                return None;
                            }
                            data.get(i.checked_add_signed(off)?)
                        };
                        match (at(p.i), at(p.j)) {
                            (Some(&a), Some(&b)) => {
                                (i32::from(a) - i32::from(b)).clamp(-40, 40) * p.sign
                            }
                            _ => 0,
                        }
                    })
                    .sum::<i32>()
            };
            let center = score(0, 0);
            center >= 7 * n
                && [(2, 0), (-2, 0), (0, 2), (0, -2)]
                    .into_iter()
                    .all(|(x, y)| score(x, y) < center)
        })
        .count();
    aligned * 6 >= frames.len() * 5
}

pub(super) fn changing(refs: &[Frame], rect: Rect) -> bool {
    // Even on a locked interview the picture can contain strong stationary
    // edges. Refuse to learn a plate unless the surrounding footage changes.
    let (w, h) = (refs[0].w, refs[0].h);
    let (l, t, r, b) = patch::pad(rect, h / 25, (w, h));
    let mut total = 0;
    let mut varied = 0;
    for y in (t..b).step_by(8) {
        for x in (l..r).step_by(8) {
            let i = y * w + x;
            let mut ys = [0; 64];
            for (a, f) in ys.iter_mut().zip(refs) {
                *a = f.y[i];
            }
            let v = &mut ys[..refs.len()];
            v.sort_unstable();
            let cut = v.len() / 6;
            total += 1;
            if v[v.len() - 1 - cut] - v[cut] > 25 {
                varied += 1;
            }
        }
    }
    varied * 6 > total
}

fn solid(refs: &[Frame], shot: &[&Frame], rect: Rect, local: bool) -> Option<Vec<usize>> {
    let (w, h) = (refs[0].w, refs[0].h);
    let margin = if local { h / 180 } else { h / 48 };
    let (l, t, r, b) = patch::pad(rect, margin, (w, h));
    let mut mask = vec![];
    let mut ink = vec![];
    let mut ys = [0u8; 64];
    for y in (t..b).step_by(2) {
        for x in (l..r).step_by(2) {
            let i = y * w + x;
            let c = y / 2 * w + (x & !1);
            for (dst, f) in ys.iter_mut().zip(refs) {
                *dst = f.y[i];
            }
            let values = &mut ys[..refs.len()];
            values.sort_unstable();
            let cut = refs.len().div_ceil(8);
            let spread = values[values.len() - 1 - cut] - values[cut];
            if spread >= 22 {
                continue;
            }
            let median = values[values.len() / 2];
            let mut u = 0i32;
            let mut v = 0i32;
            let mut n = 0;
            for f in refs {
                if f.y[i].abs_diff(median) < 14 {
                    u += i32::from(f.uv[c]);
                    v += i32::from(f.uv[c + 1]);
                    n += 1;
                }
            }
            let (u, v) = ((u / n) as u8, (v / n) as u8);
            if median < 145
                && u.abs_diff(128).max(v.abs_diff(128)) < 24
                && (spread >= 6 || median <= 23)
            {
                continue;
            }
            let samples = shot.iter().step_by(3);
            let needed = samples.len().div_ceil(2);
            if samples
                .filter(|f| {
                    f.y[i].abs_diff(median) < 17
                        && f.uv[c].abs_diff(u) < 17
                        && f.uv[c + 1].abs_diff(v) < 17
                })
                .count()
                >= needed
            {
                mask.push(i);
                if local && (median >= 168 || u.abs_diff(128).max(v.abs_diff(128)) >= 38) {
                    ink.push(i);
                }
            }
        }
    }
    if local {
        // A neighbouring emblem can be nearly stationary over ten
        // seconds. Keep just the bright or saturated strokes unless
        // there is evidence of a solid backing across most of the box.
        let area = (r - l) * (b - t);
        if ink.len() * 256 < area {
            return None;
        }
        if mask.len() * 8 < area {
            mask = ink;
        }
    }
    if mask.len() * 160 < (r - l) * (b - t) {
        return None;
    }
    // Avoid growing lone compression specks into little floating patches.
    let mut support = vec![0usize; w.div_ceil(12) * h.div_ceil(12)];
    let mut columns = vec![0usize; w.div_ceil(12)];
    let cell = |i: usize| i / w / 12 * w.div_ceil(12) + i % w / 12;
    for &i in &mask {
        support[cell(i)] += 1;
        columns[i % w / 12] += 1;
    }
    mask.retain(|&i| {
        let col = i % w / 12;
        let nearby = &columns[col.saturating_sub(1)..(col + 2).min(columns.len())];
        support[cell(i)] >= 2 && nearby.iter().any(|&n| n >= (h / 75).clamp(4, 16))
    });
    let border = (h / 210).max(4);
    Some(patch::expand(&mask, (w, h), border, border + 1))
}

#[derive(Clone)]
enum Method {
    Solid(Patch),
    Blend(Box<Layer>),
}

#[derive(Clone)]
pub(super) struct Logo {
    pub rect: Rect,
    pub span: [f64; 2],
    probes: Vec<Probe>,
    method: Method,
}

impl Logo {
    pub fn block(&self) -> Option<Rect> {
        match &self.method {
            Method::Solid(p) => p.block(),
            Method::Blend(_) => None,
        }
    }
    pub fn method(&self) -> &'static str {
        match self.method {
            Method::Solid(_) => "strokes",
            Method::Blend(_) => "inverse-blend",
        }
    }
    pub fn apply(
        &mut self,
        f: &mut Frame,
        plates: &[Rect],
        motion: Option<&super::motion::Motion>,
        nearby: &[std::sync::Arc<super::motion::View>],
    ) -> Result<(), String> {
        let at = f.pts.seconds();
        if at < self.span[0] || at >= self.span[1] || !visible(&self.probes, f) {
            return Ok(());
        }
        match &mut self.method {
            Method::Solid(p) => {
                p.apply(f)?;
                if let Some(motion) = motion {
                    motion.apply(f, nearby, |x, y| p.covers(x, y));
                } else {
                    p.texture(f, plates);
                }
            }
            Method::Blend(a) => a.apply(f),
        }
        Ok(())
    }
}

pub(super) fn locate(
    reference: Option<&[Frame]>,
    shot: &[Frame],
    guides: &[Guide],
    duration: f64,
) -> Result<Vec<Logo>, String> {
    let (w, h) = (shot[0].w, shot[0].h);
    let mut result = vec![];
    let mut marks = candidates(reference, shot)
        .into_iter()
        .map(|r| (r, [0., duration], false))
        .collect::<Vec<_>>();
    for g in guides.iter().filter(|g| g.kind == Target::Logo) {
        let rect = g.rect(w, h);
        if marks.iter().any(|(r, span, guided)| {
            *guided && overlaps(*r, rect) && span[0] < g.end && span[1] > g.start
        }) {
            return Err("Combine overlapping logo guides for the same time range".into());
        }
        marks.retain(|(r, _, guided)| *guided || !overlaps(*r, rect));
        marks.push((rect, [g.start, g.end], true));
    }
    let mut area = 0;
    for (rect, span, guided) in marks {
        let local = shot.partition_point(|f| f.pts.seconds() < span[0])
            ..shot.partition_point(|f| f.pts.seconds() < span[1]);
        let current = &shot[local];
        if current.is_empty() {
            if guided {
                return Err("The logo guide falls between samples. Try a shorter excerpt or a longer guide.".into());
            }
            continue;
        }
        let mut samples = reference.unwrap_or(shot);
        let mut local = reference.is_none();
        let mut probes = signature(samples, rect);
        if guided && current.len() >= 4 && !current.iter().any(|f| visible(&probes, f)) {
            local = true;
            samples = current;
            probes = signature(samples, rect);
        }
        // A cutaway or end card without the logo is evidence of absence,
        // and must not count against the opaque strokes of a visible mark.
        let shown: Vec<_> = current.iter().filter(|f| visible(&probes, f)).collect();
        if shown.is_empty()
            || !changing(samples, rect)
            || (local && !guided && !registered(samples, &probes))
        {
            if guided {
                return Err("Couldn't verify a fixed mark inside the timed guide. Try the same section of the longer original.".into());
            }
            continue;
        }
        // Bound retained blend tables and brush geometry across all guides.
        let (l, t, r, b) = patch::pad(rect, h / 24, (w, h));
        area += (r - l) * (b - t);
        if area > 5_000_000 {
            return Err(
                "Too many large logo masks. Try a shorter preview or tighter guides.".into(),
            );
        }
        if let Some(points) = solid(samples, &shown, rect, local) {
            if let Some(p) = Patch::new((w, h), &points) {
                result.push(Logo {
                    rect: p.rect,
                    span,
                    probes,
                    method: Method::Solid(p),
                });
            } else if guided {
                return Err("Couldn't isolate the logo strokes inside the timed guide".into());
            }
        } else {
            result.push(Logo {
                rect,
                span,
                probes,
                method: Method::Blend(Box::new(Layer::new(samples, rect))),
            });
        }
    }
    Ok(result)
}
