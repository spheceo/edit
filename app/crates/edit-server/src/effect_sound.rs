//! Sound effects made from their code (effects.ts `makeSound`, `make_sound`; Sphe, Nov 11: sound effects "stored
//! separately as code", made by the agent rather than taken from the house's). An effect folder's `sound.html` sets
//! `window.sound = { render(rate) }`, answering its samples (a Float32Array a channel, or an AudioBuffer); it's run in
//! the Chrome Edit drives, shut in as an effect's page is (`effects::serve`), while Edit waits as long as it's working
//! (`browser::settle`). Its samples are read out ten seconds at a time and written as a 16-bit stereo WAV at 48 kHz
//! beside the project's media (`effect-sounds/`), put among them in place of the one made before: the clips playing
//! it play the new sound.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use edit_core::MediaKind;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::browser::{self, Opening, Page, Settling, Stuck, WAITS};
use crate::effects::{self, hex, look};
use crate::App;

/// A sound's page.
pub const SOUND_ENTRY: &str = "sound.html";
const RATE: usize = 48_000;
/// Longer is a length gone wrong (milliseconds taken for seconds), not a sound: half an hour is 350 MB in the page.
const MOST_S: usize = 30 * 60;
/// Samples read out of the page a call: 10 s, under 3 MB of base64.
const PART: usize = 10 * RATE;
/// Where made sounds are kept, under the project's uploads.
const SOUNDS: &str = "effect-sounds";

/// What `make_sound` made: the media playing it and its length (s).
#[derive(Clone, Debug)]
pub struct Made {
    pub media: String,
    pub duration: f64,
}

/// Run in the page once it's loaded: the sound rendered while Edit waits (`window.__sound.done`).
fn render_script() -> String {
    format!(
        r#"(() => {{
  const made = (window.__sound = {{ done: null, channels: [] }});
  (async () => {{
    const sound = window.sound;
    if (!sound || typeof sound.render !== "function") return {{ error: "The page has no window.sound = {{ render(rate) }}." }};
    let channels = await sound.render({RATE});
    if (typeof AudioBuffer !== "undefined" && channels instanceof AudioBuffer) {{ const buffer = channels; channels = Array.from({{ length: buffer.numberOfChannels }}, (_, at) => buffer.getChannelData(at)); }}
    if (channels instanceof Float32Array) channels = [channels];
    if (!Array.isArray(channels) || channels.length === 0 || !channels.every((one) => one instanceof Float32Array)) return {{ error: "render(rate) must answer a Float32Array a channel (or an AudioBuffer)." }};
    if (channels[0].length === 0) return {{ error: "render(rate) answered no samples." }};
    if (channels[0].length > {most}) return {{ error: "A sound is at most {minutes} minutes (this is " + Math.round(channels[0].length / {RATE}) + " s): its length is in seconds of samples at the rate given." }};
    made.channels = channels.slice(0, 2);
    return {{ length: channels[0].length, count: made.channels.length }};
  }})().then((done) => {{ made.done = done; }}, (error) => {{ made.done = {{ error: "render(rate) failed: " + String((error && error.stack) || error) }}; }});
}})()"#,
        most = MOST_S * RATE,
        minutes = MOST_S / 60,
    )
}

/// Run in the page: channel `channel`'s samples `[from, to)` as base64 of their bytes.
fn part_script(channel: usize, from: usize, to: usize) -> String {
    format!(
        "(() => {{ const samples = window.__sound.channels[{channel}].subarray({from}, {to}); const bytes = new Uint8Array(samples.buffer, samples.byteOffset, samples.byteLength); let out = \"\"; for (let at = 0; at < bytes.length; at += 32768) out += String.fromCharCode.apply(null, bytes.subarray(at, at + 32768)); return btoa(out); }})()"
    )
}

fn token() -> String {
    let mut bytes = [0_u8; 6];
    let _ = getrandom::fill(&mut bytes);
    format!("{}-{}", crate::files::now_ms(), hex(&bytes))
}

/// The sound's samples, a channel each (one or two), as its page made them.
fn samples(
    app: &Arc<App>,
    page: &Page,
    project: &str,
    name: &str,
) -> Result<Vec<Vec<f32>>, String> {
    let token = token();
    let url = format!(
        "http://{}{}{SOUND_ENTRY}?sound={token}",
        look::page_host(app),
        app.effects.address_of(project, name)
    );
    let since = crate::files::now_ms();
    let missed = || app.effects.served.misses_since(project, name, since);
    browser::load(
        page,
        &url,
        &token,
        &Stuck {
            name,
            missed: &missed,
        },
        WAITS,
    )?;
    page.evaluate(&render_script(), Duration::from_secs(60))?;
    let stuck = |errors: &[String]| {
        format!(
            "{name}'s render(rate) never answered: its page got nowhere for {} s (no code running, nothing loading), waiting on a Promise nothing resolves{}",
            WAITS.quiet.as_secs(),
            if errors.is_empty() { String::new() } else { format!(": it said: {}", errors.join("; ")) }
        )
    };
    let done = browser::settle(
        page,
        "(() => ({ ...window.__edit.waiting(), done: window.__sound.done }))()",
        WAITS,
        &Settling {
            stuck: &stuck,
            endless: format!(
                "{name}'s render(rate) was still working after {} minutes: a loop that never ends, or work to make lighter",
                WAITS.working_most.as_secs() / 60
            ),
            unloaded: format!("{name}'s page didn't load in Chrome"),
        },
    )?;
    if let Some(error) = done.get("error").and_then(Value::as_str) {
        return Err(error.to_owned());
    }
    let length = done.get("length").and_then(Value::as_u64).unwrap_or(0) as usize;
    let count = done.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
    let mut channels = Vec::with_capacity(count);
    for channel in 0..count {
        let mut samples: Vec<f32> = Vec::with_capacity(length);
        let mut at = 0;
        while at < length {
            let to = length.min(at + PART);
            let part = page.evaluate(&part_script(channel, at, to), Duration::from_secs(60))?;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(part.as_str().unwrap_or_default())
                .map_err(|error| format!("its samples couldn't be read: {error}"))?;
            samples.extend(
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|four| f32::from_le_bytes(*four)),
            );
            at = to;
        }
        channels.push(samples);
    }
    Ok(channels)
}

/// 16-bit PCM, stereo, at the rate it was made (a single channel on both sides).
pub fn wav(channels: &[Vec<f32>]) -> Vec<u8> {
    let left = channels.first().map(Vec::as_slice).unwrap_or_default();
    let right = channels.get(1).map_or(left, Vec::as_slice);
    let frames = left.len();
    let data = u32::try_from(frames * 4).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(44 + frames * 4);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&(RATE as u32).to_le_bytes());
    out.extend_from_slice(&(RATE as u32 * 4).to_le_bytes());
    out.extend_from_slice(&4_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    let clamp = |value: f32| -> i16 {
        let value = if value.is_finite() {
            f64::from(value)
        } else {
            0.0
        };
        // As JavaScript's Math.round: halves up.
        (value * 32767.0 + 0.5).floor().clamp(-32768.0, 32767.0) as i16
    };
    for (at, value) in left.iter().enumerate() {
        out.extend_from_slice(&clamp(*value).to_le_bytes());
        out.extend_from_slice(&clamp(right.get(at).copied().unwrap_or(0.0)).to_le_bytes());
    }
    out
}

/// Makes effect `name`'s sound from its `sound.html` and puts it among the project's media (blocking: a browser).
pub fn make_sound(app: &Arc<App>, project: &str, name: &str) -> Result<Made, String> {
    let live = app.store.get(project).ok_or("no such project")?;
    let dir = effects::folder(&app.store, project, name)?;
    if !dir.join(SOUND_ENTRY).exists() {
        return Err(format!(
            "effects/{name}/ has no {SOUND_ENTRY}: write it, with window.sound = {{ render(rate) }} answering a Float32Array a channel (or an AudioBuffer)"
        ));
    }
    let page = browser::open(
        &app.effects.browsers,
        &Opening {
            profile: look::PROFILE,
            width: 640,
            height: 360,
            gpu: true,
            off_card: false,
            what: "Making a sound".to_owned(),
            webkit: false,
            spare: false,
        },
    )
    .map_err(|error| error.to_string())?;
    let channels = samples(app, &page, project, name).map_err(|error| format!("{name}: {error}"));
    drop(page);
    let wav = wav(&channels?);
    let folder = app.store.uploads_dir(project).join(SOUNDS);
    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    let out = folder.join(format!(
        "{name}-{}.wav",
        hex(Sha256::digest(&wav).get(..6).unwrap_or_default())
    ));
    crate::files::write_atomic(&out, &wav).map_err(|error| error.to_string())?;
    place(app, project, name, &live.project, &out)
}

/// The sound at `out` among project `project`'s media: in place of the one made before, else brought in as `name`.
fn place(
    app: &Arc<App>,
    project: &str,
    name: &str,
    before: &edit_core::Project,
    out: &Path,
) -> Result<Made, String> {
    let probe = edit_engine::media::probe(out)?;
    let path = out.to_string_lossy().into_owned();
    let earlier = before
        .media
        .iter()
        .find(|media| {
            media.kind == MediaKind::Audio && media.name == name && media.path.contains(SOUNDS)
        })
        .map(|media| media.id.clone());
    if let Some(id) = earlier {
        app.store.update(project, "agent", |edited| {
            if let Some(media) = edited.media.iter_mut().find(|one| one.id == id) {
                media.path.clone_from(&path);
                media.duration = probe.duration;
                media.has_audio = true;
                media.cloud = None;
            }
            Ok(())
        })?;
        app.media.ensure(&path, &probe, false);
        return Ok(Made {
            media: id,
            duration: probe.duration,
        });
    }
    let imported = crate::import::import_paths(app, project, &[path], false, "agent")?;
    let Some(id) = imported.added.first().cloned() else {
        return Err(imported.errors.join("; "));
    };
    app.store.update(project, "agent", |edited| {
        if let Some(media) = edited.media.iter_mut().find(|one| one.id == id) {
            media.name = name.to_owned();
        }
        Ok(())
    })?;
    Ok(Made {
        media: id,
        duration: probe.duration,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wav_is_16_bit_stereo_at_48k() {
        let made = wav(&[vec![0.0, 1.0, -1.0, 2.0, f32::NAN]]);
        assert_eq!(&made[..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes(made[4..8].try_into().unwrap()),
            36 + 5 * 4
        );
        assert_eq!(u16::from_le_bytes(made[22..24].try_into().unwrap()), 2);
        assert_eq!(u32::from_le_bytes(made[24..28].try_into().unwrap()), 48_000);
        assert_eq!(made.len(), 44 + 5 * 4);
        let sample =
            |at: usize| i16::from_le_bytes(made[44 + at * 2..46 + at * 2].try_into().unwrap());
        // Left then right, the one channel on both.
        assert_eq!((sample(0), sample(1)), (0, 0));
        assert_eq!((sample(2), sample(3)), (32767, 32767));
        assert_eq!(sample(4), -32767);
        assert_eq!(sample(6), 32767);
        assert_eq!(sample(8), 0);
        let two = wav(&[vec![0.5], vec![-0.5]]);
        assert_eq!(i16::from_le_bytes(two[44..46].try_into().unwrap()), 16384);
        assert_eq!(i16::from_le_bytes(two[46..48].try_into().unwrap()), -16383);
    }
}
