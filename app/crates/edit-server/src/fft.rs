//! Windowed power spectra for effect audio and source detail. Only the
//! input and the legacy phase rounding differ. Share the read-only tables,
//! never a frame's samples, between workers.

use std::sync::LazyLock;

pub const AUDIO_SIZE: usize = 1024;
/// Source detail uses the middle 512 pixels along each axis.
pub const IMAGE_SIZE: usize = 512;
pub static AUDIO: LazyLock<Spectrum<AUDIO_SIZE>> = LazyLock::new(|| Spectrum::new(Signal::Audio));
pub static IMAGE: LazyLock<Spectrum<IMAGE_SIZE>> = LazyLock::new(|| Spectrum::new(Signal::Image));

#[derive(Clone, Copy)]
enum Signal {
    Audio,
    Image,
}

pub struct Spectrum<const N: usize> {
    signal: Signal,
    window: [f64; N],
    stages: Vec<Vec<(f64, f64)>>,
}

#[allow(clippy::cast_precision_loss)]
impl<const N: usize> Spectrum<N> {
    fn new(signal: Signal) -> Self {
        assert!(N > 1 && N.is_power_of_two());
        let window = std::array::from_fn(|i| {
            0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / (N - 1) as f64).cos()
        });
        let stages = (0..N.ilog2())
            .map(|level| {
                let half = 1usize << level;
                let angle = -std::f64::consts::PI / half as f64;
                let (wr, wi) = (angle.cos(), angle.sin());
                let (mut re, mut im) = (1.0, 0.0);
                (0..half)
                    .map(|k| match signal {
                        Signal::Audio => ((angle * k as f64).cos(), (angle * k as f64).sin()),
                        Signal::Image => {
                            let phase = (re, im);
                            (re, im) = (re * wr - im * wi, re * wi + im * wr);
                            phase
                        }
                    })
                    .collect()
            })
            .collect();
        Self {
            signal,
            window,
            stages,
        }
    }

    /// A real radix-2 FFT. Remove the mean brightness before applying the
    /// Hann window, keeping the original sound levels intact.
    pub fn power(&self, values: [f64; N]) -> [f64; N] {
        let mean = match self.signal {
            Signal::Audio => 0.0,
            Signal::Image => values.iter().sum::<f64>() / N as f64,
        };
        let mut data = [(0.0, 0.0); N];
        for (i, (value, weight)) in values.iter().zip(&self.window).enumerate() {
            let reversed = i.reverse_bits() >> (usize::BITS - N.ilog2());
            if let Some(sample) = data.get_mut(reversed) {
                sample.0 = (value - mean) * weight;
            }
        }
        for phases in &self.stages {
            for pair in data.chunks_exact_mut(2 * phases.len()) {
                let (low, high) = pair.split_at_mut(phases.len());
                for ((a, b), &(wr, wi)) in low.iter_mut().zip(high).zip(phases) {
                    let (r, i) = (b.0 * wr - b.1 * wi, b.0 * wi + b.1 * wr);
                    *b = (a.0 - r, a.1 - i);
                    *a = (a.0 + r, a.1 + i);
                }
            }
        }
        data.map(|(r, i)| r * r + i * i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    #[test]
    #[allow(clippy::cast_precision_loss)]
    fn both_windows_match_the_direct_fourier_transform() {
        for signal in [Signal::Audio, Signal::Image] {
            let fft = Spectrum::<8>::new(signal);
            for samples in [[0.; 8], [1.; 8], [1., 3., 7., 2., -4., 0., 0.25, 8.]] {
                let mean = match signal {
                    Signal::Audio => 0.,
                    Signal::Image => samples.iter().sum::<f64>() / 8.,
                };
                for (k, got) in fft.power(samples).into_iter().enumerate() {
                    let (mut re, mut im) = (0., 0.);
                    for (i, &x) in samples.iter().enumerate() {
                        let angle = TAU * i as f64;
                        let windowed = (x - mean) * (1. - (angle / 7.).cos()) / 2.;
                        let phase = angle * k as f64 / 8.;
                        re += windowed * phase.cos();
                        im -= windowed * phase.sin();
                    }
                    assert!((got - (re * re + im * im)).abs() < 1e-10, "bin {k}");
                }
            }
        }
    }
}
