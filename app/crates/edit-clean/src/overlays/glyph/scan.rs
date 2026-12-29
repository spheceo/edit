//! Reject impossible columns in bulk before the expensive per-pixel tests.
//! Each bit corresponds to one luma sample. This is only a necessary test:
//! every survivor still goes through color, contrast and the cross-frame check.
use crate::Frame;

#[derive(Default, Clone, Copy)]
struct Block {
    dark: u64,
    neutral: u64,
    white: u64,
    colored: u64,
    bright: u64,
}

// Set the high bit of each byte >= K, independently. Adding (128 - low
// seven bits of K) to seven bits cannot carry into the next byte.
#[inline]
fn at_least<const K: u8>(bytes: u64) -> u64 {
    const MSB: u64 = 0x8080_8080_8080_8080;
    let threshold = u64::from_le_bytes([128 - (K & 127); 8]);
    let set = (bytes & !MSB).wrapping_add(threshold);
    (if K < 128 { set | bytes } else { set & bytes }) & MSB
}

// Both U and V must be in range for the two pixels sharing this pair.
#[inline]
fn pair(raw: u64) -> u64 {
    let both = (raw & (raw >> 8)) & 0x0080_0080_0080_0080;
    both | (both << 8)
}

// Pack the eight high bits into one byte in increasing x order.
#[inline]
fn pack(bits: u64) -> u64 {
    ((bits >> 7).wrapping_mul(0x0102_0408_1020_4080)) >> 56
}

impl Block {
    fn new(y: &[u8], uv: &[u8]) -> Self {
        let mut v = Self::default();
        let mut add = |offset: usize, a: u64, b: u64| {
            // color accepts a distance from 128 below 26 as neutral.
            // A coloured centre must be at least 32 away. A coloured
            // flank can use a tighter test, never a looser one.
            let neutral = pair(at_least::<103>(b) & !at_least::<154>(b));
            let mild = pair(at_least::<97>(b) & !at_least::<160>(b));
            v.dark |= pack(!at_least::<112>(a) & 0x8080_8080_8080_8080) << offset;
            v.neutral |= pack(neutral) << offset;
            v.white |= pack(at_least::<158>(a) & neutral) << offset;
            v.colored |= pack(at_least::<40>(a) & !mild) << offset;
            v.bright |= pack(at_least::<197>(a) & neutral) << offset;
        };
        let (luma, tail_y) = y.as_chunks::<8>();
        let (chroma, tail_uv) = uv.as_chunks::<8>();
        for (i, (&l, &c)) in luma.iter().zip(chroma).enumerate() {
            add(8 * i, u64::from_le_bytes(l), u64::from_le_bytes(c));
        }
        if !tail_y.is_empty() {
            let mut l = [0u8; 8];
            let mut c = [0u8; 8];
            l[..tail_y.len()].copy_from_slice(tail_y);
            c[..tail_uv.len()].copy_from_slice(tail_uv);
            add(8 * luma.len(), u64::from_le_bytes(l), u64::from_le_bytes(c));
        }
        v
    }
}

// A valid stroke has a flank on both sides, 1..=5 steps away. Context
// from adjacent blocks covers words straddling a 64-pixel boundary.
fn flanks(before: u64, now: u64, after: u64, d: usize) -> u64 {
    let lo = before as u128 | ((now as u128) << 64);
    let hi = now as u128 | ((after as u128) << 64);
    let l = lo | (lo << d);
    let r = hi | (hi >> d);
    let a = (l | (l << (2 * d)) | (lo << (4 * d))) << d;
    let b = (r | (r >> (2 * d)) | (hi >> (4 * d))) >> d;
    (a >> 64) as u64 & b as u64
}

// Keep the scalar loop in the caller. Outlining it made narrow guides
// slower even though they never build the masks.
#[inline(always)]
pub(super) fn visit(
    f: &Frame,
    xs: std::ops::Range<usize>,
    ys: std::ops::Range<usize>,
    step: usize,
    mut test: impl FnMut(usize, usize),
) {
    let w = f.w;
    if xs.is_empty() {
        return;
    }
    let d = (f.h / 230).max(2);
    // A partial row is cheaper to visit directly. Only the stride-two path
    // uses the alternating mask. Keep the scalar walk for other resolutions.
    if step != 2 || !w.is_multiple_of(2) || d * 5 >= 64 || xs.len() < w / 3 {
        for y in ys.step_by(step) {
            for x in xs.clone().step_by(step) {
                test(x, y);
            }
        }
        return;
    }
    packed(f, xs, ys, d, test);
}

#[inline(never)]
fn packed(
    f: &Frame,
    xs: std::ops::Range<usize>,
    ys: std::ops::Range<usize>,
    d: usize,
    mut test: impl FnMut(usize, usize),
) {
    let w = f.w;
    let mut table = vec![Block::default(); 2 + w.div_ceil(64)];
    let phase = 0x5555_5555_5555_5555u64 << (xs.start & 1);
    for y in ys.step_by(2) {
        let row = &f.y[y * w..][..w];
        let uv = &f.uv[y / 2 * w..][..w];
        for (slot, (a, b)) in table[1..].iter_mut().zip(row.chunks(64).zip(uv.chunks(64))) {
            *slot = Block::new(a, b);
        }
        for i in xs.start / 64..xs.end.div_ceil(64) {
            let (l, c, r) = (table[i], table[i + 1], table[i + 2]);
            // Bright white crossbars can qualify on vertical contrast alone.
            let mut bits = c.bright;
            if c.white != 0 {
                bits |= c.white & flanks(l.dark, c.dark, r.dark, d);
            }
            if c.colored != 0 {
                bits |= c.colored & flanks(l.neutral, c.neutral, r.neutral, d);
            }
            bits &= phase;
            if i == xs.start / 64 {
                bits &= u64::MAX << (xs.start % 64);
            }
            if i == xs.end / 64 {
                bits &= !(u64::MAX << (xs.end % 64));
            }
            while bits != 0 {
                test(i * 64 + bits.trailing_zeros() as usize, y);
                bits &= bits - 1;
            }
        }
    }
}

#[cfg(test)]
mod tests;
