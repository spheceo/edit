//! Optional pre-encoder true-peak margin experiment for the offline kit.
//! Tune only at loud transients in the already limited 48 kHz stereo mix.
//! This is a predictor. Check the *decoded* continuous AAC independently.
#[cfg(test)]
use super::UNIT;
use super::{pipe, Command, PathBuf, CONTEXT, PAIR, PREFIX};

pub struct Kernel {
    taps: [[f32; 32]; 3],
    norm: f32,
}
fn floats(src: &[u8]) -> Vec<f32> {
    assert!(src.len() % 8 == 0);
    let out: Vec<_> = src
        .chunks_exact(4)
        .map(|a| f32::from_le_bytes(a.try_into().unwrap()))
        .collect();
    assert!(out.iter().all(|v| v.is_finite()));
    out
}
pub fn up(exe: &PathBuf, data: &[u8]) -> Vec<u8> {
    pipe(
        Command::new(exe).args(PREFIX).args([
            "-af",
            "aresample=192000:osf=flt",
            "-ar",
            "192000",
            "-ac",
            "2",
            "-c:a",
            "pcm_f32le",
            "-f",
            "f32le",
            "pipe:1",
        ]),
        data,
    )
}
impl Kernel {
    // Calibrate against the supplied executable with a single impulse.
    // Require the filter length and phase convention that were validated.
    pub fn new(exe: &PathBuf) -> Self {
        let mut data = [0u8; 256 * 8];
        for ch in [0, 4] {
            data[128 * 8 + ch..128 * 8 + ch + 4].copy_from_slice(&1f32.to_le_bytes());
        }
        let resp = floats(&up(exe, &data));
        assert_eq!(resp.len(), 256 * 8);
        let mut taps = [[0f32; 32]; 3];
        for (t, b) in resp.chunks_exact(8).enumerate() {
            for p in 0..4 {
                let v = b[p * 2];
                assert_eq!(v, b[p * 2 + 1]);
                if p == 0 {
                    assert_eq!(v, if t == 128 { 1. } else { 0. });
                } else if (112..=143).contains(&t) {
                    taps[p - 1][143 - t] = v;
                } else {
                    assert_eq!(v, 0.);
                }
            }
        }
        let mut norm = 1f32;
        for phase in &taps {
            assert!((phase.iter().sum::<f32>() - 1.).abs() < 0.002);
            norm = norm.max(phase.iter().map(|x| x.abs()).sum::<f32>());
        }
        assert!(norm < 2.5);
        Self {
            taps,
            norm: norm + 0.0001,
        }
    }
    #[inline]
    pub fn between(&self, src: &[f32]) -> f32 {
        let mut peak = src[30].abs().max(src[31].abs());
        let samples: &[f32; 64] = src[..64].try_into().unwrap();
        for phase in &self.taps {
            let mut acc = [0f32; 8];
            for k in 0..8 {
                for j in 0..8 {
                    acc[j] += samples[8 * k + j] * phase[4 * k + j / 2];
                }
            }
            let l = (acc[0] + acc[4]) + (acc[2] + acc[6]);
            let r = (acc[1] + acc[5]) + (acc[3] + acc[7]);
            peak = peak.max(l.abs()).max(r.abs());
        }
        peak
    }
    // A norm bound skips quiet regions. Include every contributing sample
    // in the bound. Keep both channels on the same gain envelope.
    pub fn shape(&self, data: &mut [u8], ceiling: f32, span: usize) -> (usize, usize, f32, f32) {
        assert!(
            data.len() > CONTEXT * 2 * PAIR && data.len() % PAIR == 0 && span > 4 && span <= 512
        );
        assert!((0.6..=0.90).contains(&ceiling));
        let src = floats(data);
        let stop = src.len() / 2 - CONTEXT / 2;
        let mut gain: Vec<f32> = vec![1.0; src.len() / 2];
        let mut n = 0;
        let mut high = 0f32;
        for i in (CONTEXT / 2..stop).step_by(32) {
            let end = stop.min(i + 32);
            let window = &src[(i - 15) * 2..(end + 16) * 2];
            if window.iter().all(|x| x.abs() < ceiling / self.norm) {
                continue;
            }
            for j in i..end {
                let value = self.between(&src[(j - 15) * 2..]);
                if !(value > ceiling) {
                    continue;
                }
                n += 1;
                high = high.max(value);
                let dip = 1. - ceiling / value;
                for k in j - span..=j + span * 2 {
                    let x = k.abs_diff(j) as f32 / (if k < j { span } else { span * 2 }) as f32;
                    let y = 1. - dip * (1. - x * x * (3. - 2. * x));
                    gain[k] = gain[k].min(y);
                }
            }
        }
        let mut changed = 0;
        let mut low = 1f32;
        for (j, &g) in gain.iter().enumerate() {
            if g >= 1. {
                continue;
            }
            assert!(g > 0. && g.is_finite());
            low = low.min(g);
            changed += 1;
            for ch in 0..2 {
                let p = 2 * j + ch;
                data[p * 4..p * 4 + 4].copy_from_slice(&(src[p] * g).to_le_bytes());
            }
        }
        (n, changed, high, low)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn exe() -> PathBuf {
        PathBuf::from(std::env::var_os("STUDY_RELEASE_FFMPEG").unwrap())
    }
    #[test]
    fn probe_agrees_on_asymmetric_stereo_and_both_phase_directions() {
        let ff = exe();
        let k = Kernel::new(&ff);
        let mut state = 21984721u32;
        let mut raw = vec![];
        for _ in 0..(10 * UNIT) * 2 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            raw.extend(((state as i32 as f32) * 3.1e-10).to_le_bytes());
        }
        let x = floats(&raw);
        let actual = floats(&up(&ff, &raw));
        for i in 16..x.len() / 2 - 16 {
            let a = k.between(&x[(i - 15) * 2..]);
            let b = actual[i * 8..i * 8 + 8]
                .iter()
                .map(|v| v.abs())
                .fold(0f32, f32::max);
            assert!((a - b).abs() < 1.5e-6, "{i} {a} {b}");
        }
    }
    #[test]
    fn quiet_samples_do_not_change() {
        let k = Kernel::new(&exe());
        let original = 0.27f32.to_le_bytes().repeat(12 * UNIT);
        let mut raw = original.clone();
        assert_eq!(k.shape(&mut raw, 0.84, 64), (0, 0, 0., 1.));
        assert_eq!(original, raw);
    }
    #[test]
    fn attenuated_true_peak_keeps_both_channels_together() {
        let ff = exe();
        let k = Kernel::new(&ff);
        let mut raw = vec![0; 8 * UNIT * PAIR];
        let mid = 4 * UNIT;
        for t in [mid, mid + 1] {
            raw[t * 8..t * 8 + 4].copy_from_slice(&0.78f32.to_le_bytes());
            raw[t * 8 + 4..t * 8 + 8].copy_from_slice(&(-0.39f32).to_le_bytes());
        }
        let (hits, changed, high, low) = k.shape(&mut raw, 0.84, 64);
        assert!(hits > 0 && high > 0.96 && low < 0.90 && changed < 240);
        let x = floats(&raw);
        assert_eq!(x[2 * mid] * -0.5, x[2 * mid + 1]);
        let peak = floats(&up(&ff, &raw))
            .into_iter()
            .map(f32::abs)
            .fold(0f32, f32::max);
        assert!((peak - 0.84).abs() < 0.001);
    }
}
