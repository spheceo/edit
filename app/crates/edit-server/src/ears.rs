//! Speech heard in one ear only, put in both (ears.ts, stereo_pass.ts; the team, Nov 6: "we only have audio in the
//! left ear"). The side of a source that carries its sound is measured, and its clips' `channel` plays that side in
//! both ears, in the preview and the export alike. A source with a voice on each side (a 911 call) is mixed into both.
//!
//! `fix` runs when an agent's turn ends (turn_end.rs) and in `finish_edit`, on footage and recordings alone: music and
//! effects keep their sides, and so does a clip whose side was said ("stereo" included).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use edit_core::{ClipContent, Media, MediaKind, Project, SoundChannel};
use parking_lot::Mutex;

use crate::App;

/// Shorter sounds the agent made or brought in are effects, not speech (seconds).
const SHORTEST_RECORDING: f64 = 5.0;
/// A side this much quieter than the other (dB) isn't heard: the louder one is the sound.
const QUIETER_DB: f64 = 12.0;
/// Seconds of a source measured at most, from its clips' own stretches.
const MOST_SECONDS: f64 = 600.0;
/// The rate the sound is read at: a voice's loudness, not its detail.
const RATE: usize = 8000;
/// Moments compared (samples a side): 50 ms.
const MOMENT: usize = RATE / 20;
/// A moment quieter than this (dBFS) on both sides is silence; one this much louder on a side is that side's.
const HEARD_DB: f64 = -45.0;
const SIDED_DB: f64 = 9.0;
/// Each side its own for this share of the moments heard: a voice on each.
const SPLIT_SHARE: f64 = 0.1;
/// The longest a source may take to read.
const READ_TIME: Duration = Duration::from_secs(300);

/// Stretches of a source, [from, seconds].
pub type Spans = Vec<(f64, f64)>;

/// Whether a source is speech to hear in both ears: footage's sound, or a recording that isn't music or an effect.
pub fn speech(media: &Media) -> bool {
    match media.kind {
        MediaKind::Video => media.has_audio,
        MediaKind::Audio => {
            media.library.is_none()
                && !media.path.contains("effect-sounds")
                && media.duration >= SHORTEST_RECORDING
        }
        MediaKind::Image => false,
    }
}

/// The stretches of each source played by sound clips with no side said.
#[allow(clippy::cast_precision_loss)]
pub fn unsided(project: &Project) -> BTreeMap<String, Spans> {
    let mut out: BTreeMap<String, Spans> = BTreeMap::new();
    for clip in &project.clips {
        if let ClipContent::Audio {
            media,
            source_in,
            speed,
            channel: None,
            ..
        } = &clip.content
        {
            let seconds = clip.duration as f64 / project.fps() * speed;
            out.entry(media.clone())
                .or_default()
                .push((*source_in, seconds));
        }
    }
    out
}

fn db(power: f64) -> f64 {
    10.0 * power.max(1e-12).log10()
}

/// The side of interleaved stereo samples (at `RATE`) that's heard; `Both` for a voice on each, None when both sides
/// carry the same or nothing is heard.
#[allow(clippy::cast_precision_loss)]
pub fn side_of(samples: &[f32]) -> Option<SoundChannel> {
    let (mut left, mut right) = (0.0, 0.0);
    let (mut heard, mut lefts, mut rights) = (0u32, 0u32, 0u32);
    for moment in samples.chunks(MOMENT * 2) {
        let (mut l, mut r) = (0.0, 0.0);
        for [a, b] in moment.as_chunks::<2>().0 {
            l += f64::from(*a).powi(2);
            r += f64::from(*b).powi(2);
        }
        (left, right) = (left + l, right + r);
        let size = (moment.len() / 2).max(1) as f64;
        let (l, r) = (db(l / size), db(r / size));
        if l.max(r) < HEARD_DB {
            continue;
        }
        heard += 1;
        lefts += u32::from(l - r >= SIDED_DB);
        rights += u32::from(r - l >= SIDED_DB);
    }
    let size = (samples.len() / 2).max(1) as f64;
    let (l, r) = (left / size, right / size);
    if l <= 0.0 && r <= 0.0 {
        return None;
    }
    // Measured on the power itself: a silent side is infinitely quieter, not -120 dB.
    let louder = |a: f64, b: f64| b <= 0.0 || 10.0 * (a / b).log10() >= QUIETER_DB;
    if louder(l, r) {
        return Some(SoundChannel::Left);
    }
    if louder(r, l) {
        return Some(SoundChannel::Right);
    }
    let share = |own: u32| f64::from(own) / f64::from(heard.max(1));
    (share(lefts) >= SPLIT_SHARE && share(rights) >= SPLIT_SHARE).then_some(SoundChannel::Both)
}

/// The side of `input` that carries its sound over `spans`, measured once a source and stretches.
pub async fn live_side(input: &str, spans: &[(f64, f64)]) -> Result<Option<SoundChannel>, String> {
    static KNOWN: LazyLock<Mutex<HashMap<String, Option<SoundChannel>>>> =
        LazyLock::new(Mutex::default);
    let key = format!("{input}|{spans:?}");
    if let Some(known) = KNOWN.lock().get(&key) {
        return Ok(*known);
    }
    // Read from the first stretch to the last it hears, never the whole of a long file.
    let start = spans
        .iter()
        .map(|(from, _)| *from)
        .fold(f64::INFINITY, f64::min);
    let start = if start.is_finite() {
        start.max(0.0)
    } else {
        0.0
    };
    let (mut parts, mut total, mut until) = (Vec::new(), 0.0, 0.0_f64);
    for (from, seconds) in spans {
        if total >= MOST_SECONDS {
            break;
        }
        let (from, take) = (from - start, seconds.min(MOST_SECONDS - total));
        parts.push(format!("between(t,{from:.3},{:.3})", from + take));
        until = until.max(from + take + 1.0);
        total += take;
    }
    let mut filter = format!("aresample={RATE}");
    if parts.is_empty() {
        until = MOST_SECONDS;
    } else {
        filter = format!("aselect='{}',{filter}", parts.join("+"));
    }
    let path = Path::new(input);
    let mut command = tokio::process::Command::new(edit_engine::util::ffmpeg());
    command.args(["-hide_banner", "-nostdin", "-loglevel", "error"]);
    if edit_engine::util::is_url(path) {
        command.args(["-protocol_whitelist", edit_engine::util::protocols(path)]);
        command.args(edit_engine::util::url_args(path));
    }
    command
        .args(["-ss", &format!("{start:.3}"), "-t", &format!("{until:.3}")])
        .args(["-i", input, "-map", "0:a:0", "-vn", "-af", &filter])
        .args(["-ac", "2", "-f", "f32le", "-"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let read = tokio::time::timeout(READ_TIME, command.output())
        .await
        .map_err(|_| format!("reading its sound took over {} s", READ_TIME.as_secs()))?
        .map_err(|error| format!("ffmpeg: {error}"))?;
    if !read.status.success() {
        let said = String::from_utf8_lossy(&read.stderr);
        return Err(said.lines().last().unwrap_or("ffmpeg failed").to_owned());
    }
    let side = crate::mcp::tools::common::blocking(move || {
        let samples: Vec<f32> = read
            .stdout
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes))
            .collect();
        Ok(side_of(&samples))
    })
    .await?;
    KNOWN.lock().insert(key, side);
    Ok(side)
}

/// The sides of the project's sources in `wanted` that aren't heard in both ears as they are; one that can't be
/// measured is logged and left.
pub async fn sides(
    app: &Arc<App>,
    project: &Project,
    wanted: &BTreeMap<String, Spans>,
) -> BTreeMap<String, Option<SoundChannel>> {
    let mut out = BTreeMap::new();
    for (id, spans) in wanted {
        let Some(media) = project.media(id) else {
            continue;
        };
        let Some(input) = crate::timeline_media::sound_input(&app.media, app.port(), media) else {
            continue;
        };
        match live_side(&input, spans).await {
            Ok(side) => {
                out.insert(id.clone(), side);
            }
            Err(error) => crate::diag::warn(
                "ears",
                &format!(
                    "{}: {}'s sides couldn't be measured: {error}",
                    project.id, media.name
                ),
            ),
        }
    }
    out
}

/// Puts the project's one-sided speech in both ears where no side was said; how many clips changed.
pub async fn fix(app: &Arc<App>, id: &str) -> Result<usize, String> {
    let Some(live) = app.store.get(id) else {
        return Ok(0);
    };
    let mut wanted = unsided(&live.project);
    wanted.retain(|id, _| live.project.media(id).is_some_and(speech));
    let found: BTreeMap<String, SoundChannel> = sides(app, &live.project, &wanted)
        .await
        .into_iter()
        .filter_map(|(id, side)| Some((id, side?)))
        .collect();
    if found.is_empty() {
        return Ok(0);
    }
    let (_, changed) = app.store.update(id, "ears", |edited| {
        let mut changed = 0;
        for clip in &mut edited.clips {
            if let ClipContent::Audio { media, channel, .. } = &mut clip.content {
                if let (None, Some(side)) = (&channel, found.get(media)) {
                    *channel = Some(*side);
                    changed += 1;
                }
            }
        }
        Ok(changed)
    })?;
    if changed > 0 {
        crate::diag::info(
            "ears",
            &format!("{id}: {changed} sound clip(s) put in both ears"),
        );
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two seconds of a voice at these levels on each side, half a second at a time.
    #[allow(clippy::cast_precision_loss)]
    fn sound(sides: [(f32, f32); 4]) -> Vec<f32> {
        sides
            .iter()
            .flat_map(|(left, right)| {
                (0..RATE / 2).flat_map(move |at| {
                    let wave = (at as f32 * 0.35).sin();
                    [wave * left, wave * right]
                })
            })
            .collect()
    }

    #[test]
    fn the_side_thats_heard_is_told_from_the_sound() {
        assert_eq!(side_of(&sound([(0.3, 0.0); 4])), Some(SoundChannel::Left));
        assert_eq!(side_of(&sound([(0.01, 0.3); 4])), Some(SoundChannel::Right));
        // The same on each side, or a little apart: stereo, left as it is.
        assert_eq!(side_of(&sound([(0.3, 0.25); 4])), None);
        assert_eq!(side_of(&sound([(0.0, 0.0); 4])), None);
        // A voice on each side in turn: a call.
        let call = [(0.3, 0.0), (0.0, 0.3), (0.3, 0.0), (0.0, 0.3)];
        assert_eq!(side_of(&sound(call)), Some(SoundChannel::Both));
    }

    #[tokio::test]
    async fn the_side_with_the_sound_is_measured_from_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("left.wav");
        let made = std::process::Command::new(edit_engine::util::ffmpeg())
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("aevalsrc='0.3*sin(2*PI*440*t)|0':s=48000:d=3")
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        let path = path.to_string_lossy();
        assert_eq!(live_side(&path, &[]).await, Ok(Some(SoundChannel::Left)));
        assert_eq!(
            live_side(&path, &[(1.0, 1.0)]).await,
            Ok(Some(SoundChannel::Left))
        );
        assert!(live_side("/nowhere/at/all.wav", &[]).await.is_err());
    }
}
