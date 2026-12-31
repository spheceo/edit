//! Whether one sound is in a recording, and when: an export's typing under its narration, say.
//!
//! The sound is looked for by itself. Lining the whole mix up first followed its loudest sound, so
//! narration 21 ms early made typing that was exactly in place read as missing, and 73 good stretches of
//! typing kept a finished video off its review link (#317 to #322). Second differences bring out a sound's
//! attacks over the voice and music around it, and what the recording gives at every other offset is the
//! measure of chance: a sound too faint to tell from that is `Unsure`, never missing.

use crate::mix::RATE;
use rustfft::{num_complex::Complex32, FftPlanner};

/// How far either way it's looked for: 150 ms.
const REACH: usize = RATE * 3 / 20;
/// Offsets this near the best one are the sound itself: 2 ms.
const NEAR: usize = RATE / 500;
/// The stretches a sound found is then followed through: 250 ms.
const STRETCH: usize = RATE / 4;
/// How far a stretch may sit from the sound's own offset: 25 ms. Exports made before the mixer's seeks were exact
/// (mix.rs `SEEK_EARLY`) play each clip up to 22 ms early, each by its own amount.
const DRIFT: usize = RATE / 40;
/// Times chance the best offset must stand at to be the sound.
const FOUND: f32 = 8.0;
/// Times chance the sound would stand at if it were there, for its absence to say it's missing.
const TELLING: f32 = 16.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Placed {
    /// Too faint under the rest to tell.
    Unsure,
    Missing,
    There {
        /// How far after its place it plays (frames; negative: before).
        late: i64,
        /// Its level in the recording, against its own (all of it at that one offset).
        level: f64,
        /// Part of it is gone.
        cut: bool,
    },
}

/// Both ears together, each sample against its neighbours'.
fn attacks(samples: &[f32], frames: usize) -> Vec<f32> {
    let (mut before, mut last) = (0.0, 0.0);
    samples
        .as_chunks::<2>()
        .0
        .iter()
        .take(frames)
        .map(|[left, right]| {
            let now = left + right;
            let out = now - 2.0 * last + before;
            (before, last) = (last, now);
            out
        })
        .collect()
}

/// `sound` against `recording` (which has `REACH` more frames on either side) at every offset.
fn at_offsets(planner: &mut FftPlanner<f32>, recording: &[f32], sound: &[f32]) -> Vec<f32> {
    let size = (recording.len() + 1).next_power_of_two();
    let spectrum = |planner: &mut FftPlanner<f32>, samples: &[f32]| {
        let mut out: Vec<_> = samples
            .iter()
            .map(|one| Complex32::new(*one, 0.0))
            .collect();
        out.resize(size, Complex32::default());
        planner.plan_fft_forward(size).process(&mut out);
        out
    };
    let mut both = spectrum(planner, recording);
    for (a, b) in both.iter_mut().zip(spectrum(planner, sound)) {
        *a *= b.conj();
    }
    planner.plan_fft_inverse(size).process(&mut both);
    both.iter()
        .take(2 * REACH + 1)
        .map(|one| one.re / size as f32)
        .collect()
}

/// The offset in `[from, to)` where `all` is highest, and what it is there.
fn highest(all: &[f32], from: usize, to: usize) -> (usize, f32) {
    let within = all.iter().copied().enumerate().take(to).skip(from);
    within
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap_or_default()
}

/// What `all` comes to by chance: its spread away from the offset `best`.
fn chance(all: &[f32], best: usize) -> f32 {
    let (mut sum, mut count) = (0.0_f64, 0_usize);
    for (at, one) in all.iter().enumerate() {
        if at.abs_diff(best) > NEAR {
            sum += f64::from(*one).powi(2);
            count += 1;
        }
    }
    (sum / count.max(1) as f64).sqrt() as f32
}

/// Looks for `sound` in `recording`, both 48 kHz stereo from the same moment. `gain` is about how much louder
/// the recording is than the mix it was made from.
pub fn find(recording: &[f32], sound: &[f32], gain: f64) -> Placed {
    let frames = recording.len().min(sound.len()) / 2;
    let sound = attacks(sound, frames);
    let mut heard = vec![0.0; REACH];
    heard.extend(attacks(recording, frames));
    heard.resize(frames + 2 * REACH, 0.0);
    let energy = |some: &[f32]| some.iter().map(|one| one * one).sum::<f32>();
    let whole = energy(&sound);
    if whole <= 0.0 {
        return Placed::Unsure;
    }
    let mut planner = FftPlanner::new();
    let all = at_offsets(&mut planner, &heard, &sound);
    let (mut best, peak) = highest(&all, 0, all.len());
    let noise = chance(&all, best);
    // Each stretch by itself: a match at its start can't vouch for its last word.
    let stretches: Vec<(f32, Vec<f32>)> = sound
        .chunks(STRETCH)
        .enumerate()
        .filter_map(|(index, some)| {
            let own = energy(some);
            if own < whole * 1e-4 {
                return None;
            }
            let from = index * STRETCH;
            let there = heard.get(from..from + some.len() + 2 * REACH)?;
            Some((own, at_offsets(&mut planner, there, some)))
        })
        .collect();
    let want = gain as f32;
    // The highest near offset `at`, as shares of the stretch's own level: its level there, and chance's.
    let near = |(own, all): &(f32, Vec<f32>), at: usize| {
        let (at, level) = highest(all, at.saturating_sub(DRIFT), at + DRIFT + 1);
        (level / own, chance(all, at) / own)
    };
    // Stands over chance, and at no less than a quarter of the level it was mixed at.
    let clear = |(level, noise): (f32, f32)| level > FOUND * noise && level > want * 0.25;
    if !clear((peak / whole, noise / whole)) {
        // Clips that each play early by their own amount don't add up at one offset, though each is there: most of
        // the sound has to be, about one place, so a stretch that matches by chance isn't enough.
        let agree = |at: usize| -> f32 {
            let there = stretches.iter().filter(|one| clear(near(one, at)));
            there.map(|(own, _)| own).sum()
        };
        let place = stretches
            .iter()
            .map(|(_, all)| highest(all, 0, all.len()).0)
            .map(|at| (at, agree(at)))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        match place {
            Some((at, agreed)) if agreed > whole * 0.5 => best = at,
            _ if want * whole >= TELLING * noise => return Placed::Missing,
            _ => return Placed::Unsure,
        }
    }
    let levels: Vec<_> = stretches.iter().map(|one| near(one, best)).collect();
    // Measured against the stretches heard clearly (a faint one's level is mostly chance), or the whole where none is.
    let most = levels
        .iter()
        .filter(|one| clear(**one))
        .map(|one| one.0)
        .fold(peak / whole, f32::max);
    Placed::There {
        late: best as i64 - REACH as i64,
        level: f64::from(peak / whole),
        cut: levels.iter().any(|(level, _)| *level < most * 0.25),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keystrokes: a short burst of noise every 90 ms, over `[from, to)` seconds of two.
    fn keys(from: f64, to: f64) -> Vec<f32> {
        let mut seed = 7_u32;
        (0..RATE * 2)
            .flat_map(|frame| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (seed >> 8) as f32 / 8_388_608.0 - 1.0;
                let at = frame as f64 / RATE as f64;
                let into = (at % 0.09) as f32;
                let on = at >= from && at < to;
                let one = if on {
                    noise * 0.05 * (-into * 200.0).exp()
                } else {
                    0.0
                };
                [one, one]
            })
            .collect()
    }

    /// A voice far louder than the keys, `early` frames before its place.
    fn voice(early: usize) -> Vec<f32> {
        (early..RATE * 2 + early)
            .flat_map(|frame| {
                let at = frame as f32 / RATE as f32;
                let one = (1..12)
                    .map(|n| (std::f32::consts::TAU * (110.0 + 15.0 * at) * n as f32 * at).sin())
                    .sum::<f32>()
                    * 0.04;
                [one, one]
            })
            .collect()
    }

    fn recorded(voice: &[f32], keys: &[f32], late: usize) -> Vec<f32> {
        let moved = std::iter::repeat_n(&0.0, late * 2).chain(keys);
        voice
            .iter()
            .zip(moved)
            .map(|(a, b)| (a + b) * 2.0)
            .collect()
    }

    #[test]
    fn a_quiet_sound_is_found_whatever_the_loud_one_over_it_does() {
        let sound = keys(0.0, 1.9);
        for early in [0, 110, 1069] {
            let Placed::There { late, level, cut } =
                find(&recorded(&voice(early), &sound, 0), &sound, 2.0)
            else {
                panic!("the keys are there, the voice {early} frames early");
            };
            assert_eq!((late, cut), (0, false));
            assert!((level - 2.0).abs() < 0.2, "{level}");
        }
    }

    /// v2 of a video was exported while the mixer's seeks were still off, each clip by its own few milliseconds.
    #[test]
    fn clips_each_early_by_their_own_amount_are_all_there() {
        let sound = keys(0.0, 1.9);
        let mut drifted = vec![0.0; sound.len()];
        for (clip, early) in [0, 1069, 380, 710].into_iter().enumerate() {
            let (from, to) = (clip * RATE / 2, (clip + 1) * RATE / 2);
            for frame in from.max(early)..to {
                for ear in 0..2 {
                    drifted[(frame - early) * 2 + ear] = sound[frame * 2 + ear];
                }
            }
        }
        let found = find(&recorded(&voice(0), &drifted, 0), &sound, 2.0);
        assert!(
            matches!(
                found,
                Placed::There {
                    late: -1200..=0,
                    cut: false,
                    ..
                }
            ),
            "{found:?}"
        );
    }

    #[test]
    fn a_sound_gone_cut_short_or_late_is_told() {
        let sound = keys(0.0, 1.9);
        let voice = voice(1069);
        let nothing = vec![0.0; sound.len()];
        assert_eq!(
            find(&recorded(&voice, &nothing, 0), &sound, 2.0),
            Placed::Missing
        );
        assert!(matches!(
            find(&recorded(&voice, &keys(0.0, 1.0), 0), &sound, 2.0),
            Placed::There {
                late: 0,
                cut: true,
                ..
            }
        ));
        assert!(matches!(
            find(&recorded(&voice, &sound, RATE / 10), &sound, 2.0),
            Placed::There { late: 4800, .. }
        ));
    }

    #[test]
    fn a_sound_too_faint_to_tell_is_not_called_missing() {
        // Keys 60 dB under a loud hiss.
        let mut seed = 99_u32;
        let hiss: Vec<f32> = (0..RATE * 4)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((seed >> 8) as f32 / 8_388_608.0 - 1.0) * 0.5
            })
            .collect();
        let faint: Vec<f32> = keys(0.0, 1.9).iter().map(|one| one * 0.01).collect();
        assert_eq!(find(&hiss, &faint, 1.0), Placed::Unsure);
        assert_eq!(find(&voice(0), &vec![0.0; RATE * 4], 1.0), Placed::Unsure);
    }
}
