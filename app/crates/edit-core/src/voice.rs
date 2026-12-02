//! A voice-over's polish (#32, a review note: "for your VO, do you think
//! there's any way to make it sound more crisp?"): a small fixed chain run
//! on a clip's sound as it's mixed, never on a copy of its file, so its
//! words, mutes and re-voicing still point at the recording. The export's
//! mix, the kept sound behind smooth playback and Edit.app's player run it
//! in `edit_engine::mix`; the page's player runs this same code through the
//! browser engine (`edit_wasm::polish_voice`). Everything is per sample and
//! causal, so a stretch sounds the same however it's read in pieces; one
//! started partway through a clip is run from up to [`POLISH_PREROLL`]
//! seconds before it first, so its filters and levels are where they'd be.
//!
//! `crisp`: a high-pass at 90 Hz (rumble, plosives), a gentle cut at 280 Hz
//! (boxiness), presence at 4.2 kHz, air above 9.5 kHz, a de-esser on the
//! "s" band, light compression, then its loudness (K-weighted, as LUFS)
//! held where it was, so the voice is clearer and no louder.

use serde::{Deserialize, Serialize};

/// A named polish for a voice on an audio clip.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum VoicePolish {
    /// Clearer speech: less mud and rumble, more presence and air, sibilance tamed, lightly compressed.
    Crisp,
}

/// Seconds of a clip's own sound run through the chain before a stretch that
/// starts partway into it, so its filters and levels have settled.
pub const POLISH_PREROLL: f64 = 4.0;

/// A biquad (RBJ's cookbook), transposed direct form II, one per channel.
#[derive(Clone, Copy, Debug, Default)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z: [[f64; 2]; 2],
}

impl Biquad {
    fn new(b: [f64; 3], a: [f64; 3]) -> Self {
        let a0 = a[0];
        Self {
            b0: b[0] / a0,
            b1: b[1] / a0,
            b2: b[2] / a0,
            a1: a[1] / a0,
            a2: a[2] / a0,
            z: [[0.0; 2]; 2],
        }
    }

    fn omega(rate: f64, hz: f64) -> (f64, f64) {
        let w = 2.0 * std::f64::consts::PI * (hz / rate).min(0.49);
        (w.cos(), w.sin())
    }

    fn high_pass(rate: f64, hz: f64, q: f64) -> Self {
        let (cos, sin) = Self::omega(rate, hz);
        let alpha = sin / (2.0 * q);
        Self::new(
            [(1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0],
            [1.0 + alpha, -2.0 * cos, 1.0 - alpha],
        )
    }

    fn band_pass(rate: f64, hz: f64, q: f64) -> Self {
        let (cos, sin) = Self::omega(rate, hz);
        let alpha = sin / (2.0 * q);
        Self::new([alpha, 0.0, -alpha], [1.0 + alpha, -2.0 * cos, 1.0 - alpha])
    }

    fn peaking(rate: f64, hz: f64, q: f64, db: f64) -> Self {
        let (cos, sin) = Self::omega(rate, hz);
        let alpha = sin / (2.0 * q);
        let a = 10_f64.powf(db / 40.0);
        Self::new(
            [1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a],
            [1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a],
        )
    }

    fn high_shelf(rate: f64, hz: f64, q: f64, db: f64) -> Self {
        let (cos, sin) = Self::omega(rate, hz);
        let alpha = sin / (2.0 * q);
        let a = 10_f64.powf(db / 40.0);
        let root = 2.0 * a.sqrt() * alpha;
        Self::new(
            [
                a * ((a + 1.0) + (a - 1.0) * cos + root),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                a * ((a + 1.0) + (a - 1.0) * cos - root),
            ],
            [
                (a + 1.0) - (a - 1.0) * cos + root,
                2.0 * ((a - 1.0) - (a + 1.0) * cos),
                (a + 1.0) - (a - 1.0) * cos - root,
            ],
        )
    }

    fn run(&mut self, channel: usize, x: f64) -> f64 {
        let [left, right] = &mut self.z;
        let [z0, z1] = if channel == 0 { left } else { right };
        let y = self.b0 * x + *z0;
        *z0 = self.b1 * x - self.a1 * y + *z1;
        *z1 = self.b2 * x - self.a2 * y;
        y
    }
}

/// One-pole smoothing coefficient for a time constant in seconds.
fn coefficient(rate: f64, seconds: f64) -> f64 {
    (-1.0 / (rate * seconds)).exp()
}

/// BS.1770's K-weighting (as pyloudnorm designs it at any rate).
fn k_weighting(rate: f64) -> [Biquad; 2] {
    [
        Biquad::high_shelf(
            rate,
            1_681.974_450_955_533,
            0.707_175_236_955_419_6,
            3.999_843_853_973_347,
        ),
        Biquad::high_pass(rate, 38.135_470_876_024_44, 0.500_327_037_323_877_3),
    ]
}

/// The level a block is gated out under (mean square, K-weighted): silence and breaths leave the loudness where it was.
const GATE: f64 = 1e-6;
/// How far the loudness keeper may turn the voice up or down (dB).
const MOST_MAKEUP_DB: f64 = 6.0;

/// A voice's polish running over one clip's sound (stereo, interleaved).
#[derive(Clone, Debug)]
pub struct Polisher {
    eq: Vec<Biquad>,
    sibilance: Biquad,
    weigh_in: [Biquad; 2],
    weigh_out: [Biquad; 2],
    // The de-esser: the "s" band's envelope against the whole voice's.
    ess_attack: f64,
    ess_release: f64,
    ess: f64,
    whole: f64,
    // The compressor: a peak envelope (dB of reduction), stereo-linked.
    attack: f64,
    release: f64,
    reduction: f64,
    threshold: f64,
    ratio: f64,
    knee: f64,
    // The loudness keeper: K-weighted power in and out over blocks, and its gain ramping between them.
    block: usize,
    filled: usize,
    power_in: f64,
    power_out: f64,
    sum_in: f64,
    sum_out: f64,
    keep: f64,
    level_in: Option<f64>,
    level_out: f64,
    gain: f64,
    target: f64,
    step: f64,
}

impl Polisher {
    pub fn new(preset: VoicePolish, rate: f64) -> Self {
        let rate = rate.max(8_000.0);
        let eq = match preset {
            VoicePolish::Crisp => vec![
                Biquad::high_pass(rate, 90.0, std::f64::consts::FRAC_1_SQRT_2),
                Biquad::peaking(rate, 280.0, 1.0, -2.5),
                Biquad::peaking(rate, 4_200.0, 0.9, 3.5),
                Biquad::high_shelf(rate, 9_500.0, std::f64::consts::FRAC_1_SQRT_2, 2.5),
            ],
        };
        let block = (rate / 100.0).round().max(1.0) as usize;
        Self {
            eq,
            sibilance: Biquad::band_pass(rate, 6_500.0, 1.4),
            weigh_in: k_weighting(rate),
            weigh_out: k_weighting(rate),
            ess_attack: coefficient(rate, 0.001),
            ess_release: coefficient(rate, 0.06),
            ess: 0.0,
            whole: 0.0,
            attack: coefficient(rate, 0.005),
            release: coefficient(rate, 0.12),
            reduction: 0.0,
            threshold: -20.0,
            ratio: 2.5,
            knee: 6.0,
            block,
            filled: 0,
            power_in: 0.0,
            power_out: 0.0,
            sum_in: 0.0,
            sum_out: 0.0,
            keep: coefficient(100.0, 1.0),
            level_in: None,
            level_out: 0.0,
            gain: 1.0,
            target: 1.0,
            step: 0.0,
        }
    }

    /// Polishes `samples` (interleaved stereo) in place.
    pub fn process(&mut self, samples: &mut [f32]) {
        for frame in samples.as_chunks_mut::<2>().0 {
            let [left, right] = *frame;
            let (l, r) = self.frame(f64::from(left), f64::from(right));
            *frame = [l as f32, r as f32];
        }
    }

    /// Polishes two channels in place (the page's planar PCM); `right` None: a mono sound, heard in both.
    pub fn process_planar(&mut self, left: &mut [f32], mut right: Option<&mut [f32]>) {
        for index in 0..left.len() {
            let Some(l) = left.get(index).copied() else {
                break;
            };
            let r = right
                .as_deref()
                .and_then(|right| right.get(index).copied())
                .unwrap_or(l);
            let (out_l, out_r) = self.frame(f64::from(l), f64::from(r));
            if let Some(slot) = left.get_mut(index) {
                *slot = out_l as f32;
            }
            if let Some(slot) = right.as_deref_mut().and_then(|right| right.get_mut(index)) {
                *slot = out_r as f32;
            }
        }
    }

    fn frame(&mut self, l: f64, r: f64) -> (f64, f64) {
        // What it sounded like coming in (K-weighted), for the loudness keeper.
        let weigh = |filters: &mut [Biquad; 2], channel: usize, x: f64| {
            filters
                .iter_mut()
                .fold(x, |x, filter| filter.run(channel, x))
        };
        let (kl, kr) = (
            weigh(&mut self.weigh_in, 0, l),
            weigh(&mut self.weigh_in, 1, r),
        );
        self.power_in += kl * kl + kr * kr;
        // EQ.
        let mut out = [l, r];
        for (channel, value) in out.iter_mut().enumerate() {
            *value = self
                .eq
                .iter_mut()
                .fold(*value, |x, filter| filter.run(channel, x));
        }
        // De-ess: the band around 6.5 kHz turned down while it carries more than its share of the voice.
        let band = [self.sibilance.run(0, out[0]), self.sibilance.run(1, out[1])];
        let follow = |env: f64, x: f64, attack: f64, release: f64| {
            let k = if x > env { attack } else { release };
            x + (env - x) * k
        };
        self.ess = follow(
            self.ess,
            band[0].abs().max(band[1].abs()),
            self.ess_attack,
            self.ess_release,
        );
        self.whole = follow(
            self.whole,
            out[0].abs().max(out[1].abs()),
            self.ess_attack,
            self.ess_release,
        );
        if self.whole > 1e-6 {
            let over = 20.0 * (self.ess / self.whole).max(1e-9).log10() + 8.0;
            if over > 0.0 {
                let cut = 10_f64.powf(-(over * 0.6).min(8.0) / 20.0);
                for (value, band) in out.iter_mut().zip(band) {
                    *value -= band * (1.0 - cut);
                }
            }
        }
        // Compress, with a soft knee.
        let peak = out[0].abs().max(out[1].abs()).max(1e-9);
        let level = 20.0 * peak.log10();
        let over = level - self.threshold;
        let wanted = if over <= -self.knee / 2.0 {
            0.0
        } else if over >= self.knee / 2.0 {
            over * (1.0 - 1.0 / self.ratio)
        } else {
            let x = over + self.knee / 2.0;
            (1.0 - 1.0 / self.ratio) * x * x / (2.0 * self.knee)
        };
        let k = if wanted > self.reduction {
            self.attack
        } else {
            self.release
        };
        self.reduction = wanted + (self.reduction - wanted) * k;
        let squeeze = 10_f64.powf(-self.reduction / 20.0);
        for value in &mut out {
            *value *= squeeze;
        }
        // Keep the loudness: K-weighted power in and out over 10 ms blocks,
        // tracked over about a second while there's voice; the gain
        // ramps to their ratio over the next block.
        let (ol, or) = (
            weigh(&mut self.weigh_out, 0, out[0]),
            weigh(&mut self.weigh_out, 1, out[1]),
        );
        self.power_out += ol * ol + or * or;
        self.filled += 1;
        if self.filled >= self.block {
            let blocks = self.block as f64;
            self.sum_in = self.power_in / blocks;
            self.sum_out = self.power_out / blocks;
            self.power_in = 0.0;
            self.power_out = 0.0;
            self.filled = 0;
            if self.sum_in > GATE && self.sum_out > 0.0 {
                match self.level_in {
                    None => {
                        self.level_in = Some(self.sum_in);
                        self.level_out = self.sum_out;
                    }
                    Some(level) => {
                        self.level_in = Some(self.sum_in + (level - self.sum_in) * self.keep);
                        self.level_out = self.sum_out + (self.level_out - self.sum_out) * self.keep;
                    }
                }
                if let Some(level) = self.level_in {
                    let most = 10_f64.powf(MOST_MAKEUP_DB / 20.0);
                    self.target = (level / self.level_out.max(1e-12))
                        .sqrt()
                        .clamp(1.0 / most, most);
                }
            }
            self.step = (self.target - self.gain) / blocks;
        }
        self.gain += self.step;
        if (self.step > 0.0 && self.gain > self.target)
            || (self.step < 0.0 && self.gain < self.target)
        {
            self.gain = self.target;
        }
        (out[0] * self.gain, out[1] * self.gain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f64 = 48_000.0;

    /// A voice-like test sound: a 140 Hz buzz with harmonics, syllables on and off, and an "s" burst of noise.
    fn voice(seconds: f64) -> Vec<f32> {
        let frames = (seconds * RATE) as usize;
        let mut seed = 1_u32;
        let mut out = Vec::with_capacity(frames * 2);
        for index in 0..frames {
            let t = index as f64 / RATE;
            let syllable = (t * 4.0).fract() < 0.7;
            let mut x = 0.0;
            if syllable {
                for harmonic in 1..30 {
                    let h = f64::from(harmonic);
                    x += (2.0 * std::f64::consts::PI * 140.0 * h * t).sin() / h;
                }
                x *= 0.08;
            }
            if (t * 4.0).fract() > 0.75 && (t * 4.0).fract() < 0.85 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                x += (f64::from(seed >> 8) / f64::from(1_u32 << 24) - 0.5) * 0.3;
            }
            out.push(x as f32);
            out.push(x as f32);
        }
        out
    }

    fn k_power(samples: &[f32]) -> f64 {
        let mut filters = k_weighting(RATE);
        let mut sum = 0.0;
        for frame in samples.as_chunks::<2>().0 {
            let x = filters
                .iter_mut()
                .fold(f64::from(frame[0]), |x, f| f.run(0, x));
            sum += x * x;
        }
        sum / (samples.len() / 2) as f64
    }

    #[test]
    fn crisp_keeps_the_loudness_and_reads_the_same_in_any_pieces() {
        let sound = voice(8.0);
        let mut whole = sound.clone();
        Polisher::new(VoicePolish::Crisp, RATE).process(&mut whole);
        // Loudness held within half a dB over the last six seconds.
        let from = (2.0 * RATE) as usize * 2;
        let change = 10.0 * (k_power(&whole[from..]) / k_power(&sound[from..])).log10();
        assert!(change.abs() < 0.5, "loudness moved {change:.2} dB");
        // Read in odd pieces: the same samples.
        let mut pieces = sound.clone();
        let mut polisher = Polisher::new(VoicePolish::Crisp, RATE);
        for chunk in pieces.chunks_mut(2 * 777) {
            polisher.process(chunk);
        }
        assert_eq!(pieces, whole);
        // Planar is the same as interleaved.
        let mut left: Vec<f32> = sound.iter().step_by(2).copied().collect();
        let mut right = left.clone();
        Polisher::new(VoicePolish::Crisp, RATE).process_planar(&mut left, Some(&mut right));
        let interleaved: Vec<f32> = whole.iter().step_by(2).copied().collect();
        assert_eq!(left, interleaved);
    }

    #[test]
    fn started_partway_after_its_preroll_it_matches_the_whole() {
        let sound = voice(10.0);
        let mut whole = sound.clone();
        Polisher::new(VoicePolish::Crisp, RATE).process(&mut whole);
        let start = (6.0 * RATE) as usize;
        let pre = (POLISH_PREROLL * RATE) as usize;
        let mut part = sound[(start - pre) * 2..].to_vec();
        Polisher::new(VoicePolish::Crisp, RATE).process(&mut part);
        let worst = part[pre * 2..]
            .iter()
            .zip(&whole[start * 2..])
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        assert!(worst < 0.002, "worst difference {worst}");
    }

    #[test]
    fn crisp_cuts_rumble_and_lifts_presence() {
        let tone = |hz: f64| -> Vec<f32> {
            (0..(RATE as usize))
                .flat_map(|index| {
                    let x = (0.05 * (2.0 * std::f64::consts::PI * hz * index as f64 / RATE).sin())
                        as f32;
                    [x, x]
                })
                .collect()
        };
        let level = |hz: f64| {
            let mut eq: Vec<Biquad> = Polisher::new(VoicePolish::Crisp, RATE).eq;
            let input = tone(hz);
            let out: Vec<f64> = input
                .as_chunks::<2>()
                .0
                .iter()
                .map(|frame| eq.iter_mut().fold(f64::from(frame[0]), |x, f| f.run(0, x)))
                .collect();
            let tail = &out[out.len() / 2..];
            let rms = (tail.iter().map(|x| x * x).sum::<f64>() / tail.len() as f64).sqrt();
            20.0 * (rms / (0.05 / std::f64::consts::SQRT_2)).log10()
        };
        assert!(level(40.0) < -10.0);
        assert!(level(280.0) < -2.0);
        assert!(level(4_200.0) > 3.0);
        assert!(level(12_000.0) > 2.0);
        assert!(level(1_000.0).abs() < 1.0);
    }
}
