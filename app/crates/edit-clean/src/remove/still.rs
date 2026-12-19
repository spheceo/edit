//! What `Method::Auto` does first: fill an overlay from what's really behind it, and work out a
//! fill only when the scene has changed.
//!
//! Most of the niche's footage is a still camera (interrogation rooms, parked dashcams) or holds
//! still for long stretches. There the scene behind an overlay is the same from one frame to the
//! next, so working it out again for every frame (what a neural model run per frame did, at
//! 0.05–0.5× realtime on an M1, #62) is wasted work, and the result boils.
//!
//! - **The plate.** Every frame, each pixel near an overlay that no overlay covers (or is about
//!   to: `LEAD` either side of a subtitle, whose detected start and end can be half a scan off)
//!   is kept. Behind a subtitle that is the scene just before it came on: the real pixels, not a
//!   guess. A ring around each overlay is kept with the same rule, so the plate's ring is from
//!   the same moment as what it holds.
//! - **Is it still true?** The overlay is split into upright strips. A strip's plate is used while
//!   the ring around that strip in this frame matches the plate's ring. Where it doesn't (someone
//!   leant into the subtitle band, the camera moved), that strip is filled instead.
//! - **A fill, made once.** Strips with no true plate (a solid logo is never seen behind) are
//!   filled once (the caller's best fill: texture where there's surface detail around a
//!   subtitle band, the model elsewhere) and that fill is reused while the ring around it holds
//!   still: one fill for a whole still shot instead of 30 a second.
//! - **Moving scenes.** Where a strip's ring keeps changing (a bodycam on the move, a hand moving
//!   across the band), or a fill made to keep is out of date again within a few frames, the
//!   caller fills those strips (and only those) every frame with an instant fill, smooth or
//!   texture, until the ring holds still for a while. On a 4-minute 1080p clip the model ran on
//!   57–304 frames of 7200 (Dec 3).
//! - **Never stale, never seamed** (the first Mac trial on real footage, Dec 3, left hard-edged
//!   blocks, a patch of wall over a chair that had moved, a bright patch from the shot before):
//!   a cut drops every plate and kept fill; plate pixels older than `PLATE_MAX_AGE` count as
//!   unseen and kept fills are remade after `KEPT_MAX_AGE`; where the overlay is letters, the
//!   scene seen between them must match the plate too; a plate or kept fill is shifted to the
//!   ring's luma as it is now (exposure drift); and strips filled from different sources
//!   cross-fade over half a strip instead of meeting at a hard edge.
//!
//! The caller (`pipeline.rs`) owns the fills; this module keeps the plate, the fills made once,
//! and says per strip which to use.

use std::collections::HashMap;

use crate::mask::{grow, Rect};
use crate::Frame;

/// Seconds either side of a subtitle's detected span when the plate under it isn't renewed:
/// spans are found at 1–2 scans a second and stretched half a scan each way, so the text can
/// come on up to half a second before its span says.
pub(crate) const LEAD: f64 = 0.75;
/// A strip's ring matches when its mean luma difference is under this…
/// (7 / 10% / 26 let a stale patch through on dark and flat scenes, where a chair or an arm
/// moving behind the band shifts few ring points by little, Dec 3 Mac trial.)
const RING_MAD: f32 = 4.5;
/// …and fewer than this share of its points differ by more than `RING_BIG`.
const RING_BIG_SHARE: f32 = 0.04;
const RING_BIG: i32 = 18;
/// A plate pixel older than this is treated as never seen: behind back-to-back subtitles the
/// scene is never seen again, and a long-held plate drifts from what's really there.
const PLATE_MAX_AGE: f64 = 4.0;
/// A fill made once is made again after this long even if the ring still matches.
const KEPT_MAX_AGE: u32 = 240;
/// A cut: the frame's luma (sampled on a coarse grid) changed by this much on average, or this
/// share of the samples changed by more than `CUT_BIG`. Everything kept is from another shot.
const CUT_MAD: f32 = 18.0;
const CUT_BIG: i32 = 40;
const CUT_BIG_SHARE: f32 = 0.35;
/// Grid step for the cut check.
const CUT_STEP: usize = 12;
/// Largest luma shift a plate or a kept fill is brought into line with the ring around it by
/// (exposure drift, a light turned on); more than that and it's a different scene.
const MAX_SHIFT: f32 = 14.0;
/// Frames back the ring is compared with to tell a moving scene from a still one (a slow pan
/// moves little from one frame to the next, but a lot over a quarter of a second).
const MOTION_LAG: usize = 8;
/// A region is moving once its ring changed in this many of the last 16 frames, and still again
/// once it hasn't in the last 16.
const MOVING_ENTER: u32 = 3;
/// A fill made to keep that's out of date within this many frames means the scene is moving.
const CHURN_FRAMES: u32 = 6;
/// Regions unused this long are dropped.
const REGION_TTL: f64 = 3.0;

/// The plate and the fills made once, for one pipeline's frames (in time order).
pub(crate) struct Still {
    w: usize,
    h: usize,
    /// Timed overlays: (from, to, guarded box), already widened by `LEAD` and the ring.
    timed: Vec<(f64, f64, Rect)>,
    /// Static overlays' guarded boxes: never renewed.
    statics: Vec<Rect>,
    /// The parts of the frame kept: the subtitle bands (each a union of guarded boxes that
    /// overlap). Static overlays are never seen behind, so nothing is kept for them.
    bands: Vec<Rect>,
    plate_y: Vec<u8>,
    plate_uv: Vec<u8>,
    /// When each luma pixel of the bands was last seen (frame-sized; never: -inf).
    seen: Vec<f32>,
    /// Luma on the cut-check grid from the last frame observed.
    cut_grid: Vec<u8>,
    /// Seconds of the frame being decided, for plate age.
    now_t: f64,
    regions: HashMap<(usize, Rect), Region>,
    ring_px: usize,
    strip_px: usize,
}

/// Which source a strip is filled from this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    /// The real scene, kept from before the overlay came on.
    Plate,
    /// The fill made once and kept (still valid).
    Kept,
    /// Needs a fill this frame.
    Fill,
}

/// What [`Still::decide`] found for a region this frame.
pub(crate) struct Decision {
    pub(crate) strips: Vec<Source>,
    /// Per strip: the ring around it keeps changing, so a `Fill` there is an instant one made
    /// every frame, not one made to keep.
    pub(crate) moving: Vec<bool>,
    /// Per strip: luma to add to the plate / the kept fill so it meets the ring as it is now.
    plate_shift: Vec<f32>,
    kept_shift: Vec<f32>,
}

impl Decision {
    /// A strip needs a fill made once and kept.
    pub(crate) fn needs_kept_fill(&self) -> bool {
        (0..self.strips.len()).any(|s| self.strips[s] == Source::Fill && !self.moving[s])
    }

    /// A strip needs an instant fill this frame.
    pub(crate) fn needs_instant_fill(&self) -> bool {
        (0..self.strips.len()).any(|s| self.strips[s] == Source::Fill && self.moving[s])
    }

    /// The fill made once now covers the strips that needed it.
    pub(crate) fn kept_made(&mut self) {
        for s in 0..self.strips.len() {
            if self.strips[s] == Source::Fill && !self.moving[s] {
                self.strips[s] = Source::Kept;
            }
        }
        // Made from this very frame: it meets the ring as it is.
        self.kept_shift.iter_mut().for_each(|v| *v = 0.0);
    }
}

struct Region {
    /// Rect-sized: the overlay's pixels `paste` was made from (text is masked letter by letter,
    /// so it changes with the words).
    hole: Vec<bool>,
    /// Rect-sized: what's filled, grown a little to take the overlay's soft edge.
    paste: Vec<bool>,
    /// Rect-sized feather weight (0..=255) for `paste`.
    alpha: Vec<u8>,
    strips: usize,
    /// Ring sample points: (frame luma index, strip).
    ring: Vec<(usize, u16)>,
    /// Ring luma `MOTION_LAG` frames back, newest last.
    history: Vec<Vec<u8>>,
    /// Per strip, a bit per frame: its ring had changed since `MOTION_LAG` frames back.
    motion: Vec<u32>,
    moving: Vec<bool>,
    kept: Option<Kept>,
    /// Frames since `kept` was made.
    since_kept: u32,
    last_t: f64,
}

/// A fill made once: rect-sized luma, rect-sized interleaved chroma (half height), and the ring
/// luma when it was made.
struct Kept {
    y: Vec<u8>,
    uv: Vec<u8>,
    ring: Vec<u8>,
}

impl Still {
    /// `timed`: (start, end, box) per subtitle span; `statics`: static overlays' boxes; both in
    /// frame pixels at `(w, h)`.
    /// `any`: there are overlays to fill even if none has a plate (only hand-drawn boxes).
    pub(crate) fn new(
        (w, h): (usize, usize),
        timed: &[(f64, f64, Rect)],
        statics: &[Rect],
        any: bool,
    ) -> Option<Self> {
        if w < 16 || h < 16 || !(any || !timed.is_empty() || !statics.is_empty()) {
            return None;
        }
        let ring_px = (h / 90).max(4);
        let strip_px = (h / 22).max(16);
        // Guarded boxes take in the ring, and room for a subtitle's plate (its dark box) found
        // per frame around the detected text.
        let guard = |r: Rect, extra: usize| -> Rect {
            let g = ring_px + 4 + extra;
            (
                r.0.saturating_sub(g) & !1,
                r.1.saturating_sub(g) & !1,
                ((r.2 + g + 1) & !1).min(w),
                ((r.3 + g + 1) & !1).min(h),
            )
        };
        let timed: Vec<(f64, f64, Rect)> = timed
            .iter()
            .map(|&(s, e, r)| (s - LEAD, e + LEAD, guard(r, (r.3 - r.1) * 3 / 4)))
            .collect();
        let statics: Vec<Rect> = statics.iter().map(|&r| guard(r, 4)).collect();
        let mut bands: Vec<Rect> = vec![];
        for &(_, _, r) in &timed {
            let mut b = r;
            while let Some(k) = bands.iter().position(|&o| crate::mask::touches(o, b)) {
                b = crate::mask::union(b, bands.swap_remove(k));
            }
            bands.push(b);
        }
        Some(Self {
            w,
            h,
            timed,
            statics,
            bands,
            plate_y: vec![0; w * h],
            plate_uv: vec![128; w * (h / 2)],
            seen: vec![f32::NEG_INFINITY; w * h],
            cut_grid: vec![],
            now_t: 0.0,
            regions: HashMap::new(),
            ring_px,
            strip_px,
        })
    }

    /// Whether `f` is the first frame of a new shot (against the last frame observed).
    fn is_cut(&mut self, f: &Frame) -> bool {
        let grid: Vec<u8> = (CUT_STEP / 2..self.h)
            .step_by(CUT_STEP)
            .flat_map(|y| {
                (CUT_STEP / 2..self.w)
                    .step_by(CUT_STEP)
                    .map(move |x| y * f.w + x)
            })
            .map(|i| f.y[i])
            .collect();
        let prev = std::mem::replace(&mut self.cut_grid, grid);
        if prev.len() != self.cut_grid.len() || prev.is_empty() {
            return false;
        }
        let (mut sum, mut big) = (0u64, 0usize);
        for (a, b) in prev.iter().zip(&self.cut_grid) {
            let d = (i32::from(*a) - i32::from(*b)).abs();
            sum += d as u64;
            big += usize::from(d > CUT_BIG);
        }
        let n = prev.len() as f32;
        sum as f32 / n > CUT_MAD || big as f32 > CUT_BIG_SHARE * n
    }

    fn seen_at(&self, i: usize) -> bool {
        self.now_t - f64::from(self.seen[i]) <= PLATE_MAX_AGE
    }

    /// Per column of `rect`: the weight of the plate and of the kept fill, and the luma shift
    /// each gets. Where neighbouring strips are filled from different sources the weights
    /// cross-fade over half a strip either side, so no seam is left between them (hard-edged
    /// blocks where strips switched, Dec 3). Where the caller didn't fill a column, what
    /// would have been its share goes to the other two.
    fn column_weights(&self, rect: Rect, d: &Decision, has_kept: bool) -> Vec<[f32; 5]> {
        let (x0, x1) = (rect.0, rect.2);
        let n = x1 - x0;
        let strips = d.strips.len();
        let strip = |x: usize| (x / self.strip_px).min(strips - 1);
        let filled: Option<(usize, usize)> = d.needs_instant_fill().then(|| {
            self.fill_columns(rect, d)
                .map_or((0, n), |(a, b)| (a - x0, b - x0))
        });
        let ind = |src: Source| -> Vec<f32> {
            (0..n)
                .map(|x| f32::from(u8::from(d.strips[strip(x)] == src)))
                .collect()
        };
        let r = (self.strip_px / 2).max(1);
        let bp = box_blur(&ind(Source::Plate), r);
        let bk = if has_kept {
            box_blur(&ind(Source::Kept), r)
        } else {
            vec![0.0; n]
        };
        let sp = box_blur(
            &(0..n).map(|x| d.plate_shift[strip(x)]).collect::<Vec<_>>(),
            r,
        );
        let sk = box_blur(
            &(0..n).map(|x| d.kept_shift[strip(x)]).collect::<Vec<_>>(),
            r,
        );
        (0..n)
            .map(|x| {
                let (mut p, mut k) = (bp[x], bk[x]);
                let is_filled = filled.is_some_and(|(a, b)| x >= a && x < b);
                if !is_filled && p + k > 0.0 {
                    let s = p + k;
                    p /= s;
                    k /= s;
                }
                let f = if is_filled {
                    (1.0 - p - k).max(0.0)
                } else {
                    0.0
                };
                [p, k, sp[x], sk[x], f]
            })
            .collect()
    }

    /// Keep this frame's unguarded pixels around the overlays. Frames must come in time order.
    pub(crate) fn observe(&mut self, f: &Frame) {
        if f.w != self.w || f.h != self.h {
            return;
        }
        let t = f.pts.seconds();
        if self.is_cut(f) {
            // Nothing kept from the last shot is behind anything in this one.
            // (A fast pan can read as one every frame: what's moving stays known, so those
            // strips keep getting instant fills, not a fill made to keep every frame.)
            self.seen.fill(f32::NEG_INFINITY);
            for r in self.regions.values_mut() {
                r.kept = None;
            }
        }
        let guarded: Vec<Rect> = self
            .timed
            .iter()
            .filter(|g| g.0 <= t && t <= g.1)
            .map(|g| g.2)
            .chain(self.statics.iter().copied())
            .collect();
        let w = self.w;
        let mut cuts: Vec<(usize, usize)> = Vec::with_capacity(guarded.len());
        for (x0, y0, x1, y1) in self.bands.clone() {
            for y in y0..y1 {
                cuts.clear();
                cuts.extend(
                    guarded
                        .iter()
                        .filter(|g| g.1 <= y && y < g.3)
                        .map(|g| (g.0.max(x0), g.2.min(x1))),
                );
                cuts.sort_unstable();
                let mut x = x0;
                let copy = |a: usize, b: usize, s: &mut Self| {
                    if a >= b {
                        return;
                    }
                    let row = y * w;
                    s.plate_y[row + a..row + b].copy_from_slice(&f.y[row + a..row + b]);
                    s.seen[row + a..row + b].fill(t as f32);
                    if y % 2 == 0 {
                        let c = (y / 2) * w;
                        s.plate_uv[c + a..c + b].copy_from_slice(&f.uv[c + a..c + b]);
                    }
                };
                for &(a, b) in &cuts {
                    copy(x, a.max(x), self);
                    x = x.max(b);
                }
                copy(x, x1, self);
            }
        }
        self.regions.retain(|_, r| t - r.last_t < REGION_TTL);
    }

    /// Say per strip how to fill `rect` of overlay `key` in `f` (the original frame), whose
    /// overlay pixels are `hole` (rect-sized).
    pub(crate) fn decide(
        &mut self,
        key: usize,
        rect: Rect,
        hole: &[bool],
        letters: Option<&[bool]>,
        f: &Frame,
    ) -> Decision {
        let t = f.pts.seconds();
        self.now_t = t;
        let (ring_px, strip_px) = (self.ring_px, self.strip_px);
        let (w, h) = (self.w, self.h);
        let region = self
            .regions
            .entry((key, rect))
            .or_insert_with(|| Region::new(rect, hole, w, h, ring_px, strip_px));
        region.last_t = t;
        if region.hole != hole {
            region.set_hole(rect, hole);
        }
        let now: Vec<u8> = region.ring.iter().map(|&(i, _)| f.y[i]).collect();

        // Moving, per strip: its ring changed since `MOTION_LAG` frames back.
        // (Against the oldest kept until there are `MOTION_LAG`, so a region that starts
        // moving is known to within a few frames.)
        let warm = region.history.len() >= MOTION_LAG;
        let changed = match region.history.first() {
            Some(then) => strip_mismatch(&region.ring, then, &now, region.strips),
            None => vec![false; region.strips],
        };
        for (s, &moved) in changed.iter().enumerate() {
            region.motion[s] = (region.motion[s] << 1) | u32::from(moved);
            let recent = (region.motion[s] & 0xFFFF).count_ones();
            if !region.moving[s] && recent >= MOVING_ENTER {
                region.moving[s] = true;
            } else if region.moving[s] && recent == 0 && warm {
                region.moving[s] = false;
            }
        }
        region.history.push(now.clone());
        if region.history.len() > MOTION_LAG {
            region.history.remove(0);
        }

        // The plate, per strip: every pixel seen lately, and its ring as it is now (after the
        // luma shift that brings it in line, so exposure drift alone doesn't refuse it).
        let (seen, now_t) = (&self.seen, self.now_t);
        let fresh = |i: usize| now_t - f64::from(seen[i]) <= PLATE_MAX_AGE;
        let plate_ring: Vec<u8> = region.ring.iter().map(|&(i, _)| self.plate_y[i]).collect();
        let plate_shift = strip_shift(&region.ring, &plate_ring, &now, region.strips);
        let mut plate_ok =
            strip_mismatch_shifted(&region.ring, &plate_ring, &now, region.strips, &plate_shift)
                .into_iter()
                .map(|bad| !bad)
                .collect::<Vec<bool>>();
        for &(i, s) in &region.ring {
            if !fresh(i) {
                plate_ok[s as usize] = false;
            }
        }
        let (rx0, ry0, rx1, ry1) = rect;
        let rw = rx1 - rx0;
        // A strip whose ring already failed needs no pixel checks. Stop at the first
        // unseen pixel in the paste mask for the remaining strips.
        for (s, ok) in plate_ok.iter_mut().enumerate().filter(|(_, ok)| **ok) {
            let from = s * strip_px;
            let to = (from + strip_px).min(rw);
            *ok = (ry0..ry1).enumerate().all(|(ly, y)| {
                let row = ly * rw;
                let frame_row = y * w + rx0;
                region.paste[row + from..row + to]
                    .iter()
                    .enumerate()
                    .all(|(lx, &p)| !p || fresh(frame_row + from + lx))
            });
        }
        // Where the overlay is letters, the scene between them is in view: the plate must match
        // it too (a ring can hold still while what's behind the band changes, Dec 3).
        if let Some(letters) = letters.filter(|l| l.len() == region.paste.len()) {
            let strips = region.strips;
            let (mut sum, mut big, mut n) =
                (vec![0u64; strips], vec![0u32; strips], vec![0u32; strips]);
            let rh = region.paste.len() / rw;
            for ly in (0..rh).step_by(2) {
                for lx in (0..rw).step_by(2) {
                    let k = ly * rw + lx;
                    // Clear of the letters' grown edge, too.
                    if region.paste[k] && !letters[k] {
                        let i = (ry0 + ly) * w + rx0 + lx;
                        if !fresh(i) {
                            continue;
                        }
                        let s = (lx / strip_px).min(strips - 1);
                        let d = (i32::from(self.plate_y[i]) + plate_shift[s].round() as i32
                            - i32::from(f.y[i]))
                        .abs();
                        sum[s] += d as u64;
                        big[s] += u32::from(d > RING_BIG);
                        n[s] += 1;
                    }
                }
            }
            for s in 0..strips {
                if n[s] >= 16
                    && (sum[s] as f32 / n[s] as f32 > RING_MAD
                        || big[s] as f32 > RING_BIG_SHARE * n[s] as f32)
                {
                    plate_ok[s] = false;
                }
            }
        }
        region.since_kept = region.since_kept.saturating_add(1);
        let (kept_ok, kept_shift): (Vec<bool>, Vec<f32>) = match &region.kept {
            Some(kept) if region.since_kept <= KEPT_MAX_AGE => {
                let shift = strip_shift(&region.ring, &kept.ring, &now, region.strips);
                let ok =
                    strip_mismatch_shifted(&region.ring, &kept.ring, &now, region.strips, &shift)
                        .into_iter()
                        .map(|bad| !bad)
                        .collect();
                (ok, shift)
            }
            _ => (vec![false; region.strips], vec![0.0; region.strips]),
        };
        // A fill made to keep that's out of date again within a few frames is in a moving
        // scene: fill those strips instantly instead of making one to keep every frame.
        let churn = region.since_kept < CHURN_FRAMES;
        let strips: Vec<Source> = (0..region.strips)
            .map(|s| {
                if plate_ok[s] {
                    Source::Plate
                } else if kept_ok[s] && !region.moving[s] {
                    Source::Kept
                } else {
                    Source::Fill
                }
            })
            .collect();
        let moving = (0..region.strips)
            .map(|s| region.moving[s] || (churn && strips[s] == Source::Fill))
            .collect();
        Decision {
            strips,
            moving,
            plate_shift,
            kept_shift,
        }
    }

    /// Keep `rect` of `filled` (a frame whose overlay was just filled) as the fill made once for
    /// `key`, with `f`'s ring (the original frame) to know when it's out of date.
    pub(crate) fn keep(&mut self, key: usize, rect: Rect, filled: &Frame, f: &Frame) {
        let Some(region) = self.regions.get_mut(&(key, rect)) else {
            return;
        };
        let (x0, y0, x1, y1) = rect;
        let w = self.w;
        let y = (y0..y1)
            .flat_map(|r| &filled.y[r * w + x0..r * w + x1])
            .copied()
            .collect();
        let uv = (y0 / 2..y1 / 2)
            .flat_map(|r| &filled.uv[r * w + x0..r * w + x1])
            .copied()
            .collect();
        let ring = region.ring.iter().map(|&(i, _)| f.y[i]).collect();
        region.kept = Some(Kept { y, uv, ring });
        region.since_kept = 0;
    }

    /// Write the plate or the kept fill into `out` for every strip marked so in `decision`
    /// (strips marked `Fill` are left as the caller filled them).
    pub(crate) fn paste(&self, key: usize, rect: Rect, decision: &Decision, out: &mut Frame) {
        if decision.strips.iter().all(|&src| src == Source::Fill) {
            return;
        }
        let Some(region) = self.regions.get(&(key, rect)) else {
            return;
        };
        let (x0, y0, x1, y1) = rect;
        let (rw, w) = (x1 - x0, self.w);
        let cols = self.column_weights(rect, decision, region.kept.is_some());
        // `now` is the caller's fill where it made one (weight `wf`), never the overlay itself;
        // a plate pixel not seen lately gives its share to the others.
        let blend = |now: f32, plate: Option<f32>, kept: Option<f32>, [wp, wk, wn]: [f32; 3]| {
            let wp = if plate.is_some() { wp } else { 0.0 };
            let wk = if kept.is_some() { wk } else { 0.0 };
            let s = wp + wk + wn;
            if s <= 0.0 {
                return now;
            }
            (now * wn + plate.unwrap_or(0.0) * wp + kept.unwrap_or(0.0) * wk) / s
        };
        for y in y0..y1 {
            for x in x0..x1 {
                let k = (y - y0) * rw + (x - x0);
                let a = region.alpha[k];
                let [wp, wk, sp, sk, wf] = cols[x - x0];
                if a == 0 || wp + wk <= 0.0 {
                    continue;
                }
                let i = y * w + x;
                let plate = self.seen_at(i).then(|| f32::from(self.plate_y[i]) + sp);
                let kept = region.kept.as_ref().map(|kp| f32::from(kp.y[k]) + sk);
                let now = f32::from(out.y[i]);
                let src = blend(now, plate, kept, [wp, wk, wf]);
                let af = f32::from(a) / 255.0;
                out.y[i] = (now + (src - now) * af).round().clamp(0.0, 255.0) as u8;
            }
        }
        for cy in y0 / 2..y1 / 2 {
            for cx in (x0..x1).step_by(2) {
                let (ly, lx) = (cy * 2 - y0, cx - x0);
                let a = [
                    region.alpha[ly * rw + lx],
                    region.alpha[ly * rw + lx + 1],
                    region.alpha[(ly + 1).min(y1 - y0 - 1) * rw + lx],
                    region.alpha[(ly + 1).min(y1 - y0 - 1) * rw + lx + 1],
                ]
                .into_iter()
                .max()
                .unwrap_or(0);
                if a == 0 {
                    continue;
                }
                let [wp, wk, _, _, wf] = cols[cx - x0];
                if wp + wk <= 0.0 {
                    continue;
                }
                let c = cy * w + cx;
                let kc = (cy - y0 / 2) * rw + (cx - x0);
                let seen = self.seen_at(cy * 2 * w + cx);
                let af = f32::from(a) / 255.0;
                for o in 0..2 {
                    let plate = seen.then(|| f32::from(self.plate_uv[c + o]));
                    let kept = region.kept.as_ref().map(|kp| f32::from(kp.uv[kc + o]));
                    let now = f32::from(out.uv[c + o]);
                    let src = blend(now, plate, kept, [wp, wk, wf]);
                    out.uv[c + o] = (now + (src - now) * af).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }

    /// The columns of `rect` an instant fill has to cover for `decision`: its `Fill` strips,
    /// and a strip either side (what's next to them is still overlay, so the fill's own edge,
    /// coloured by it, lands on strips the plate covers after). `None` when it's all of `rect`.
    pub(crate) fn fill_columns(&self, rect: Rect, decision: &Decision) -> Option<(usize, usize)> {
        let first = decision.strips.iter().position(|&s| s == Source::Fill)?;
        let last = decision.strips.iter().rposition(|&s| s == Source::Fill)?;
        let x0 = (rect.0 + first.saturating_sub(1) * self.strip_px) & !1;
        let x1 = ((rect.0 + (last + 2) * self.strip_px + 1) & !1).min(rect.2);
        (x0 > rect.0 || x1 < rect.2).then_some((x0.max(rect.0), x1))
    }

    pub(crate) fn frame_size(&self) -> (usize, usize) {
        (self.w, self.h)
    }

    /// The same overlays with nothing seen yet (a new stretch of video).
    pub(crate) fn emptied(&self) -> Self {
        Self {
            plate_y: vec![0; self.w * self.h],
            plate_uv: vec![128; self.w * (self.h / 2)],
            seen: vec![f32::NEG_INFINITY; self.w * self.h],
            cut_grid: vec![],
            regions: HashMap::new(),
            timed: self.timed.clone(),
            statics: self.statics.clone(),
            bands: self.bands.clone(),
            ..*self
        }
    }

    /// Seconds before `t` to have seen, so the scene behind each subtitle on (or about to be)
    /// at `t` was seen before it came on: back past every guard that runs into the next. At
    /// most `max`.
    pub(crate) fn history_wanted(&self, t: f64, max: f64) -> f64 {
        let mut from = t;
        loop {
            let earliest = self
                .timed
                .iter()
                .filter(|g| g.0 <= from && from <= g.1)
                .map(|g| g.0)
                .fold(f64::INFINITY, f64::min);
            if !earliest.is_finite() || earliest >= from {
                break;
            }
            from = earliest - 0.1;
            if t - from >= max {
                return max;
            }
        }
        (t - from).clamp(0.0, max)
    }
}

impl Region {
    fn new(rect: Rect, hole: &[bool], w: usize, h: usize, ring_px: usize, strip_px: usize) -> Self {
        let (x0, y0, x1, y1) = rect;
        let (rw, rh) = (x1 - x0, y1 - y0);
        let strips = rw.div_ceil(strip_px).max(1);
        let (paste, alpha) = paste_of(hole, rw, rh);
        // Ring: a band just outside the rect, every other pixel.
        let gap = 2;
        let (ox0, oy0) = (
            x0.saturating_sub(gap + ring_px),
            y0.saturating_sub(gap + ring_px),
        );
        let (ox1, oy1) = ((x1 + gap + ring_px).min(w), (y1 + gap + ring_px).min(h));
        let (ix0, iy0) = (x0.saturating_sub(gap), y0.saturating_sub(gap));
        let (ix1, iy1) = ((x1 + gap).min(w), (y1 + gap).min(h));
        let mut ring = vec![];
        for y in (oy0..oy1).step_by(2) {
            for x in (ox0..ox1).step_by(2) {
                if x >= ix0 && x < ix1 && y >= iy0 && y < iy1 {
                    continue;
                }
                let s = (x.clamp(x0, x1 - 1) - x0) / strip_px;
                ring.push((y * w + x, s.min(strips - 1) as u16));
            }
        }
        Self {
            hole: hole.to_vec(),
            paste,
            alpha,
            strips,
            ring,
            history: vec![],
            motion: vec![0; strips],
            moving: vec![false; strips],
            kept: None,
            since_kept: u32::MAX,
            last_t: f64::NEG_INFINITY,
        }
    }
}

impl Region {
    fn set_hole(&mut self, rect: Rect, hole: &[bool]) {
        let (rw, rh) = (rect.2 - rect.0, rect.3 - rect.1);
        (self.paste, self.alpha) = paste_of(hole, rw, rh);
        self.hole = hole.to_vec();
    }
}

/// What's filled for `hole` (rw by rh) and its feather: the overlay's soft edge (anti-aliasing,
/// a glow) taken in by growing it a little, its last pixels blended with the frame.
fn paste_of(hole: &[bool], rw: usize, rh: usize) -> (Vec<bool>, Vec<u8>) {
    const SOFT: usize = 2;
    let paste = if hole.len() == rw * rh {
        grow(hole, rw, rh, SOFT)
    } else {
        vec![true; rw * rh]
    };
    let alpha = feather(&paste, rw, rh, SOFT + 1);
    (paste, alpha)
}

/// Per strip: whether rings `a` and `b` (luma at `points`) differ by more than noise.
fn strip_mismatch(points: &[(usize, u16)], a: &[u8], b: &[u8], strips: usize) -> Vec<bool> {
    let mut sum = vec![0u32; strips];
    let mut big = vec![0u32; strips];
    let mut n = vec![0u32; strips];
    for (k, &(_, s)) in points.iter().enumerate() {
        let d = (i32::from(a[k]) - i32::from(b[k])).abs();
        let s = s as usize;
        sum[s] += d as u32;
        big[s] += u32::from(d > RING_BIG);
        n[s] += 1;
    }
    (0..strips)
        .map(|s| {
            // A strip with no ring of its own (the frame's edge) goes by its neighbours'.
            let (sm, bg, nn) = if n[s] > 0 {
                (sum[s], big[s], n[s])
            } else {
                (
                    sum.iter().sum(),
                    big.iter().sum(),
                    n.iter().sum::<u32>().max(1),
                )
            };
            let mad = sm as f32 / nn as f32;
            mad > RING_MAD || bg as f32 > RING_BIG_SHARE * nn as f32
        })
        .collect()
}

/// Per strip: the mean luma that brings ring `a` (a plate's or a kept fill's) to ring `b` (now),
/// at most `MAX_SHIFT` either way.
fn strip_shift(points: &[(usize, u16)], a: &[u8], b: &[u8], strips: usize) -> Vec<f32> {
    let mut sum = vec![0i64; strips];
    let mut n = vec![0i64; strips];
    for (k, &(_, s)) in points.iter().enumerate() {
        sum[s as usize] += i64::from(b[k]) - i64::from(a[k]);
        n[s as usize] += 1;
    }
    let (all, alln): (i64, i64) = (sum.iter().sum(), n.iter().sum());
    (0..strips)
        .map(|s| {
            let m = if n[s] > 0 {
                sum[s] as f32 / n[s] as f32
            } else {
                all as f32 / alln.max(1) as f32
            };
            m.clamp(-MAX_SHIFT, MAX_SHIFT)
        })
        .collect()
}

/// [`strip_mismatch`] after adding each strip's `shift` to `a`.
fn strip_mismatch_shifted(
    points: &[(usize, u16)],
    a: &[u8],
    b: &[u8],
    strips: usize,
    shift: &[f32],
) -> Vec<bool> {
    let shifted: Vec<u8> = points
        .iter()
        .zip(a)
        .map(|(&(_, s), &v)| (f32::from(v) + shift[s as usize]).round().clamp(0.0, 255.0) as u8)
        .collect();
    strip_mismatch(points, &shifted, b, strips)
}

/// Whether `b` is in another shot than `a` (frames the same size).
pub(crate) fn is_cut_between(a: &Frame, b: &Frame) -> bool {
    if a.w != b.w || a.h != b.h || a.y.len() < a.w * a.h || b.y.len() < b.w * b.h {
        return false;
    }
    let (mut sum, mut big, mut n) = (0u64, 0usize, 0usize);
    for y in (CUT_STEP / 2..a.h).step_by(CUT_STEP) {
        for x in (CUT_STEP / 2..a.w).step_by(CUT_STEP) {
            let i = y * a.w + x;
            let d = (i32::from(a.y[i]) - i32::from(b.y[i])).abs();
            sum += d as u64;
            big += usize::from(d > CUT_BIG);
            n += 1;
        }
    }
    n > 0 && (sum as f32 / n as f32 > CUT_MAD || big as f32 > CUT_BIG_SHARE * n as f32)
}

/// Mean over a window `r` either side (shrinking at the ends).
fn box_blur(v: &[f32], r: usize) -> Vec<f32> {
    let mut pre = Vec::with_capacity(v.len() + 1);
    pre.push(0.0f64);
    for &x in v {
        pre.push(pre[pre.len() - 1] + f64::from(x));
    }
    (0..v.len())
        .map(|i| {
            let (a, b) = (i.saturating_sub(r), (i + r + 1).min(v.len()));
            ((pre[b] - pre[a]) / (b - a) as f64) as f32
        })
        .collect()
}

/// 255 inside `mask` from `r` pixels in, ramping to 0 at its edge (w by h).
fn feather(mask: &[bool], w: usize, h: usize, r: usize) -> Vec<u8> {
    let mut out = vec![0u8; w * h];
    for y in 0..h {
        for x in 0..w {
            if !mask[y * w + x] {
                continue;
            }
            // Distance to the nearest pixel outside the mask, up to `r` (a box edge counts as
            // inside: what's beyond the rect is the frame, filled or not by other overlays).
            let mut d = r;
            'search: for dd in 1..=r {
                for (dx, dy) in [
                    (dd as isize, 0isize),
                    (-(dd as isize), 0),
                    (0, dd as isize),
                    (0, -(dd as isize)),
                ] {
                    let (nx, ny) = (x as isize + dx, y as isize + dy);
                    if nx < 0 || ny < 0 || nx >= w as isize || ny >= h as isize {
                        continue;
                    }
                    if !mask[ny as usize * w + nx as usize] {
                        d = dd - 1;
                        break 'search;
                    }
                }
            }
            out[y * w + x] = ((d + 1) * 255 / (r + 1)).min(255) as u8;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Time;

    fn frame(w: usize, h: usize, t: f64, fill: u8) -> Frame {
        Frame {
            pts: Time {
                value: (t * 1000.0).round() as i64,
                scale: 1000,
            },
            w,
            h,
            y: vec![fill; w * h],
            uv: vec![128; w * h / 2],
        }
    }

    /// A scene with texture (so a wrong fill shows), and white text in `rect` while it's on.
    fn scene(t: f64, text: Option<Rect>) -> Frame {
        let (w, h) = (320, 180);
        let mut f = frame(w, h, t, 0);
        for y in 0..h {
            for x in 0..w {
                f.y[y * w + x] = (60 + (x * 7 + y * 3) % 50) as u8;
            }
        }
        if let Some((x0, y0, x1, y1)) = text {
            for y in y0..y1 {
                for x in (x0..x1).filter(|x| x % 3 != 0) {
                    f.y[y * w + x] = 235;
                }
            }
        }
        f
    }

    #[test]
    fn a_still_shot_is_filled_with_what_was_behind_the_subtitle() {
        let text = (100, 140, 220, 156);
        let mut still = Still::new((320, 180), &[(2.0, 4.0, text)], &[], false).unwrap();
        let mut last = None;
        for i in 0..150 {
            let t = i as f64 / 30.0;
            let on = (2.0..=4.0).contains(&t);
            let f = scene(t, on.then_some(text));
            still.observe(&f);
            if on {
                let hole = vec![true; 120 * 16];
                let d = still.decide(1, text, &hole, None, &f);
                assert!(!d.moving.contains(&true));
                assert!(
                    d.strips.iter().all(|&s| s == Source::Plate),
                    "{:?}",
                    d.strips
                );
                let mut out = f.clone();
                still.paste(1, text, &d, &mut out);
                last = Some(out);
            }
        }
        let out = last.unwrap();
        let clean = scene(4.0, None);
        assert_eq!(out.y, clean.y, "the plate is the scene itself");
    }

    #[test]
    fn a_strip_whose_ring_changed_asks_for_a_fill_and_a_kept_fill_is_reused() {
        let text = (100, 140, 220, 156);
        let mut still = Still::new((320, 180), &[(1.0, 5.0, text)], &[], false).unwrap();
        let hole = vec![true; 120 * 16];
        for i in 0..20 {
            still.observe(&scene(i as f64 / 30.0, None));
        }
        // Something bright sits over the left of the band from 2 s on.
        let lean = |mut f: Frame| {
            for y in 120..180 {
                for x in 90..140 {
                    f.y[y * 320 + x] = 200;
                }
            }
            f
        };
        let mut fills = 0;
        for i in 60..120 {
            let t = i as f64 / 30.0;
            let f = lean(scene(t, Some(text)));
            still.observe(&f);
            let d = still.decide(1, text, &hole, None, &f);
            assert_eq!(d.strips[d.strips.len() - 1], Source::Plate);
            if d.needs_kept_fill() {
                fills += 1;
                still.keep(1, text, &f, &f);
            } else {
                assert!(d.strips.contains(&Source::Kept));
            }
        }
        assert_eq!(fills, 1, "one fill for a still change, kept after");
    }

    #[test]
    fn a_moving_scene_is_filled_every_frame() {
        let rect = (20, 20, 80, 40);
        let mut still = Still::new((320, 180), &[], &[rect], false).unwrap();
        let hole = vec![true; 60 * 20];
        let mut moving_seen = false;
        for i in 0..60 {
            let t = i as f64 / 30.0;
            let mut f = scene(t, None);
            // Pan: shift the texture with time.
            for y in 0..180 {
                for x in 0..320 {
                    f.y[y * 320 + x] = (60 + ((x + i * 4) * 7 + y * 3) % 50) as u8;
                }
            }
            still.observe(&f);
            let d = still.decide(7, rect, &hole, None, &f);
            assert!(
                d.strips.iter().all(|&s| s != Source::Plate),
                "a logo has no plate"
            );
            moving_seen |= d.moving.iter().all(|&m| m);
            if d.needs_kept_fill() {
                still.keep(7, rect, &f, &f);
            }
        }
        assert!(moving_seen);
    }
}
