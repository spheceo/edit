//! Bilinear horizontal sampling shared by 4:2:0 planes and RGBA or BGRA.
//! A row uses the same source offsets and weights as the one above it.
//! Prepare them once per image, including the optional red/blue swap.

#[derive(Default)]
pub(super) struct Horizontal {
    taps: Vec<(usize, u16)>,
    #[cfg(target_arch = "x86_64")]
    blocks: Vec<Block>,
}

impl Horizontal {
    pub(super) fn prepare<const CHANNELS: usize>(
        &mut self,
        width: usize,
        positions: impl Iterator<Item = f32>,
        bgra: bool,
    ) {
        self.taps.clear();
        let last = width.saturating_sub(1);
        for x in positions {
            let x = (x * width as f32 - 0.5).clamp(0.0, last as f32);
            let left = (x as usize).min(last.saturating_sub(1));
            let weight = ((x - left as f32) * 256.0) as u16;
            for channel in 0..CHANNELS {
                let index = if bgra && channel < 3 {
                    2 - channel
                } else {
                    channel
                };
                self.taps.push((left * CHANNELS + index, weight));
            }
        }
        #[cfg(target_arch = "x86_64")]
        self.plan_blocks(width * CHANNELS, CHANNELS);
    }

    pub(super) fn row<const CHANNELS: usize>(&self, src: &[u8], dst: &mut [u8], opacity: i32) {
        #[cfg(not(target_arch = "x86_64"))]
        let start = 0;
        #[cfg(target_arch = "x86_64")]
        let start = if !self.blocks.is_empty() {
            // SAFETY: plan_blocks only produces entries on a CPU with SSSE3.
            unsafe { draw_blocks(&self.blocks, src, dst, opacity) }
        } else {
            0
        };
        let Some(taps) = self.taps.get(start..) else {
            return;
        };
        let Some(out) = dst.get_mut(start..) else {
            return;
        };
        for (pixel, &(left, weight)) in out.iter_mut().zip(taps) {
            let Some(&a) = src.get(left) else {
                continue;
            };
            // A two-pixel-wide 4:2:0 image has just one chroma sample.
            let b = src.get(left + CHANNELS).copied().unwrap_or(a);
            let w = i32::from(weight);
            let value = (i32::from(a) * (256 - w) + i32::from(b) * w + 128) >> 8;
            *pixel = if opacity >= 256 {
                value as u8
            } else {
                ((value * opacity + i32::from(*pixel) * (256 - opacity) + 128) >> 8) as u8
            };
        }
    }
}

// Each shuffle gathers eight left/right sample pairs from one 16-byte
// window. Wider reductions and partial blocks use the same scalar weights.
#[cfg(target_arch = "x86_64")]
struct Block {
    start: usize,
    offsets: [[u8; 8]; 2],
    weights: [u16; 8],
}

#[cfg(target_arch = "x86_64")]
impl Horizontal {
    fn plan_blocks(&mut self, bytes: usize, stride: usize) {
        self.blocks.clear();
        if bytes < 16 || !std::is_x86_feature_detected!("ssse3") {
            return;
        }
        for taps in self.taps.as_chunks::<8>().0 {
            let [(first, _), ..] = *taps;
            let start = (first / stride * stride).min(bytes - 16);
            let mut left = [0; 8];
            let mut weights = [0u16; 8];
            for ((off, w), &(index, weight)) in left.iter_mut().zip(weights.iter_mut()).zip(taps) {
                let delta = index.wrapping_sub(start);
                if delta >= 16 - stride {
                    return;
                }
                *off = delta as u8;
                *w = weight;
            }
            let right = left.map(|x| x + stride as u8);
            self.blocks.push(Block {
                start,
                offsets: [left, right],
                weights,
            });
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn draw_blocks(blocks: &[Block], src: &[u8], dst: &mut [u8], opacity: i32) -> usize {
    use bytemuck::cast;
    use std::arch::x86_64::*;

    let mut count = 0;
    let zero = _mm_setzero_si128();
    // The final sum fits in 16 bits (255 * 256 + 128). Wraparound of
    // (b - a) * w cancels exactly with a * 256, including negative deltas.
    let blend = |a, b, w| {
        let delta = _mm_mullo_epi16(_mm_sub_epi16(b, a), w);
        let sum = _mm_add_epi16(
            _mm_slli_epi16(a, 8),
            _mm_add_epi16(delta, _mm_set1_epi16(128)),
        );
        _mm_srli_epi16(sum, 8)
    };
    for (block, out) in blocks.iter().zip(dst.as_chunks_mut::<8>().0) {
        let Some(&window) = src.get(block.start..).and_then(|s| s.first_chunk::<16>()) else {
            break;
        };
        let pair = _mm_shuffle_epi8(cast(window), cast(block.offsets));
        let w = cast(block.weights);
        let value = blend(
            _mm_unpacklo_epi8(pair, zero),
            _mm_unpackhi_epi8(pair, zero),
            w,
        );
        let value = if opacity < 256 {
            let previous = _mm_cvtsi64_si128(i64::from_ne_bytes(*out));
            blend(
                _mm_unpacklo_epi8(previous, zero),
                value,
                _mm_set1_epi16(opacity as i16),
            )
        } else {
            value
        };
        *out = _mm_cvtsi128_si64(_mm_packus_epi16(value, zero)).to_ne_bytes();
        count += 8;
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sample_matches_scalar_bilinear_including_tails_and_swaps() {
        fn check<const CHANNELS: usize>(bgra: bool) {
            let mut plan = Horizontal::default();
            for (width, output) in [
                (1, 19),
                (3, 17),
                (16, 15),
                (17, 16),
                (31, 77),
                (108, 63),
                (1280, 1920),
                (1920, 1919),
            ] {
                let source: Vec<u8> = (0..width * CHANNELS)
                    .map(|i| (i * 37 + i / 7) as u8)
                    .collect();
                let positions = (0..output).map(|x| (x as f32 + 0.5) / output as f32);
                plan.prepare::<CHANNELS>(width, positions.clone(), bgra);
                #[cfg(target_arch = "x86_64")]
                if width == 1280 && std::is_x86_feature_detected!("ssse3") {
                    assert_eq!(plan.blocks.len(), output * CHANNELS / 8);
                }
                for alpha in [0, 1, 128, 255, 256] {
                    let mut result = vec![47; output * CHANNELS];
                    plan.row::<CHANNELS>(&source, &mut result, alpha);
                    for (pixel, u) in result
                        .as_chunks::<CHANNELS>()
                        .0
                        .iter()
                        .zip(positions.clone())
                    {
                        let x = (u * width as f32 - 0.5).clamp(0.0, (width - 1) as f32);
                        let left = x as usize;
                        let right = (left + 1).min(width - 1);
                        let w = ((x - left as f32) * 256.0) as i32;
                        for (channel, &actual) in pixel.iter().enumerate() {
                            let c = if bgra && channel < 3 {
                                2 - channel
                            } else {
                                channel
                            };
                            let read = |i: usize| i32::from(*source.get(i * CHANNELS + c).unwrap());
                            let sample = (read(left) * (256 - w) + read(right) * w + 128) >> 8;
                            let expected = (sample * alpha + 47 * (256 - alpha) + 128) >> 8;
                            assert_eq!(
                                i32::from(actual),
                                expected,
                                "{width} to {output} at {x}, channel {channel}, bgra {bgra}"
                            );
                        }
                    }
                }
            }
        }
        check::<1>(false);
        check::<4>(false);
        check::<4>(true);
    }
}
