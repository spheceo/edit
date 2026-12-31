//! Each block covers four 2×2 chroma cells. Keep red and blue in separate
//! 16-bit halves so one multiply-add handles both. The luma coefficients
//! and the rounding before and after chroma subsampling match the scalar path.
use super::{U_709, V_709, Y_709};

/// Return the number of luma pixels written in each row. Any mixed
/// alpha block, and the tail of an odd crop, go to the scalar blender.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn opaque_rows<const BGRA: bool>(
    rows: [&[u8]; 2],
    luma: [&mut [u8]; 2],
    u: &mut [u8],
    v: &mut [u8],
) -> usize {
    use bytemuck::cast;
    use std::arch::x86_64::*;
    let [top, bottom] = rows.map(|r| r.as_chunks::<32>().0);
    let [yt, yb] = luma.map(|r| r.as_chunks_mut::<8>().0);
    let cells = top.iter().zip(bottom).zip(yt.iter_mut().zip(yb)).zip(
        u.as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(v.as_chunks_mut::<4>().0),
    );
    let rb_weights = |[red, _, blue]: [i32; 3]| {
        let (red, blue) = (red as i16, blue as i16);
        let pair = if BGRA { [blue, red] } else { [red, blue] };
        cast::<_, i32>(pair)
    };
    let split = |p| {
        (
            _mm256_and_si256(p, _mm256_set1_epi32(0x00ff00ff)),
            _mm256_and_si256(_mm256_srli_epi32(p, 8), _mm256_set1_epi32(255)),
        )
    };
    let luma = |(rb, g)| {
        let rb = _mm256_madd_epi16(rb, _mm256_set1_epi32(rb_weights(Y_709)));
        let g = _mm256_mullo_epi32(g, _mm256_set1_epi32(Y_709[1]));
        let sum = _mm256_add_epi32(
            _mm256_add_epi32(rb, g),
            _mm256_set1_epi32((16 << 16) + 32768),
        );
        let y = _mm256_srli_epi32(sum, 16);
        let halves = _mm_packus_epi32(_mm256_castsi256_si128(y), _mm256_extracti128_si256(y, 1));
        _mm_cvtsi128_si64(_mm_packus_epi16(halves, halves)).to_ne_bytes()
    };
    let alpha = _mm256_set1_epi32(-1 << 24);
    let mut written = 0;
    for (((&a, &b), (first, second)), (cb, cr)) in cells {
        let (a, b) = (cast(a), cast(b));
        if _mm256_testc_si256(_mm256_and_si256(a, b), alpha) == 0 {
            break;
        }
        let (a, b) = (split(a), split(b));
        *first = luma(a);
        *second = luma(b);
        let sums = _mm256_hadd_epi32(_mm256_add_epi32(a.0, b.0), _mm256_add_epi32(a.1, b.1));
        // Horizontal adds interleave the RB and G pairs in each 128-bit
        // lane. Move all four RB values before the four green values.
        let sums = _mm256_permute4x64_epi64(sums, 0xd8);
        let mean = _mm256_srli_epi16(_mm256_add_epi16(sums, _mm256_set1_epi16(2)), 2);
        let rb = _mm256_castsi256_si128(mean);
        let g = _mm256_extracti128_si256(mean, 1);
        let chroma = |weights: [i32; 3]| {
            let rb = _mm_madd_epi16(rb, _mm_set1_epi32(rb_weights(weights)));
            let g = _mm_madd_epi16(g, _mm_set1_epi32(weights[1]));
            let sum = _mm_add_epi32(_mm_add_epi32(rb, g), _mm_set1_epi32((128 << 16) + 32768));
            _mm_srli_epi32(sum, 16)
        };
        let both = _mm_packus_epi32(chroma(U_709), chroma(V_709));
        [*cb, *cr] = cast(_mm_cvtsi128_si64(_mm_packus_epi16(both, both)));
        written += 8;
    }
    written
}
