//! The export's sound, mixed here rather than by one FFmpeg graph with an
//! input per clip (which opened every clip's file and ran every stream the
//! whole length: minutes and gigabytes for an edit with hundreds of clips).
//!
//! Each heard clip is decoded for its own stretch only (AVFoundation on the
//! Mac; FFmpeg for other files, for clips at another speed (atempo) and on
//! other systems), its mutes, lowered stretches, volume and fades applied exactly as the FFmpeg
//! graph did (`edit_core::held_gain`'s cosine ramps on the source's clock,
//! afade's linear ramps on the clip's), and summed in a few seconds' window
//! at a time, so memory stays flat however long the edit is. Loudness
//! normalisation measures the whole mix (EBU R128) and applies one gain kept
//! under a -1 dBTP true peak. FFmpeg encodes the result once.

use crate::pcm;
#[cfg(target_os = "macos")]
use std::collections::HashMap;
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use edit_core::{
    crossfade_gain, held_gain, AudioSegment, Lowered, Mute, Polisher, SoundChannel, LOWER_SECONDS,
    MUTE_FADE_SECONDS, POLISH_PREROLL, RAISE_SECONDS,
};

pub const RATE: usize = 48_000;
/// Frames mixed at a time (4 s: 1.5 MB of stereo float).
const WINDOW: usize = RATE * 4;

/// Seconds before its stretch FFmpeg's decode of a sound starts (`decode_chain`).
const SEEK_EARLY: f64 = 0.25;

/// One heard clip cut to the export's span.
#[derive(Clone, Debug)]
pub struct Part {
    pub path: PathBuf,
    /// `start` is seconds into the span and `duration` what plays of it;
    /// `source_in` is where that starts in the source.
    pub segment: AudioSegment,
    /// Seconds of the clip already played before the span: fades run on the clip's own clock.
    pub elapsed: f64,
    /// The whole clip's length on the timeline.
    pub original: f64,
}

/// `segments` (timeline seconds) cut to the span `[offset, offset + seconds)`.
pub fn parts(
    segments: &[AudioSegment],
    path: impl Fn(&str) -> Option<PathBuf>,
    offset: f64,
    seconds: f64,
) -> Vec<Part> {
    segments
        .iter()
        .filter_map(|original| {
            let from = original.start.max(offset);
            let to = (original.start + original.duration).min(offset + seconds);
            if to <= from {
                return None;
            }
            let elapsed = from - original.start;
            let mut segment = original.clone();
            segment.source_in += elapsed * segment.speed;
            segment.start = (from - offset).max(0.0);
            segment.duration = to - from;
            Some(Part {
                path: path(&original.media)?,
                segment,
                elapsed,
                original: original.duration,
            })
        })
        .collect()
}

/// The gain of a clip's fades at `time` seconds into it (as FFmpeg's afade:
/// linear ramps from the clip's start and to its end); volume is applied apart.
///
/// This is the reference for a sound's fades: the preview's gain automation
/// (apps/web playback.ts) computes the same `time / fade` and
/// `(length - time) / fade` in seconds and multiplies them, as here. Picture
/// fades (`edit_core::eval`'s `fade_factor`) differ on purpose: they count
/// whole frames (`(local + 1) / (fade + 1)`) and take the lower of the two
/// where a fade in and a fade out overlap, rather than multiplying.
///
/// A cut's crossfade (`cross_in`, `cross_out`: `edit_core::audio_segments`)
/// takes the place of the clip's own fade at that end, on the equal-power
/// curve (`edit_core::crossfade_gain`) where a fade is linear.
fn fade_gain(segment: &AudioSegment, original: f64, time: f64) -> f32 {
    let mut gain = 1.0;
    if segment.cross_in > 0.0 {
        gain *= crossfade_gain(time / segment.cross_in);
    } else if segment.fade_in > 0.0 {
        gain *= (time / segment.fade_in).clamp(0.0, 1.0);
    }
    if segment.cross_out > 0.0 {
        gain *= crossfade_gain((original - time) / segment.cross_out);
    } else if segment.fade_out > 0.0 {
        gain *= ((original - time) / segment.fade_out).clamp(0.0, 1.0);
    }
    gain as f32
}

/// `,aeval=…` silencing a segment's mutes and lowering its lowered stretches
/// sample by sample, with `edit_core::held_gain`'s ramps; None without any in
/// the part it plays. Times are from the start of the decoded stretch.
pub(crate) fn mute_filter(segment: &AudioSegment) -> Option<String> {
    let fade = MUTE_FADE_SECONDS;
    let length = segment.duration * segment.speed;
    let gains: Vec<String> = segment
        .mutes
        .iter()
        .map(|mute| (mute.from - segment.source_in, mute.to - segment.source_in))
        .filter(|&(from, to)| to > -fade && from < length + fade)
        .map(|(from, to)| {
            format!("if(between(t,{:.6},{:.6}),(1-cos(PI*min(max(max(({from:.6})-t,t-({to:.6})),0)/{fade:.6},1)))/2,1)", from-fade, to+fade)
        })
        .collect();
    let lowered = segment
        .lowered
        .iter()
        .map(|part| (part.from - segment.source_in, part.to - segment.source_in, part.db))
        .filter(|&(from, to, _)| to > -RAISE_SECONDS && from < length + LOWER_SECONDS)
        .map(|(from, to, db)| {
            format!("if(between(t,{:.6},{:.6}),{db:.3}*(1-max(max((({from:.6})-t)/{LOWER_SECONDS:.6},(t-({to:.6}))/{RAISE_SECONDS:.6}),0)),0)", from-LOWER_SECONDS, to+RAISE_SECONDS)
        })
        .reduce(|all, next| format!("min({all},{next})"))
        .map(|db| format!("pow(10,{db}/20)"));
    let gain = gains
        .into_iter()
        .reduce(|all, next| format!("min({all},{next})"))
        .into_iter()
        .chain(lowered)
        .reduce(|muted, lowered| format!("{muted}*{lowered}"))?;
    // c=same keeps the stereo layout, which encoders (AAC) need named.
    Some(format!(",aeval=exprs='val(0)*{gain}|val(1)*{gain}':c=same"))
}

/// The FFmpeg chain decoding a stretch already sought to its `source_in`:
/// format, length, mutes and tempo (volume and fades are applied in the mix).
/// `early` is how many seconds before it the decode started. FFmpeg can drop
/// the first packet after a seek (an MP3 kept in a .mov: 26 ms), and what's
/// left was played from the start: narration ran up to 22 ms early from every
/// kept minute that began inside it. Cut by its timestamps, it can't.
fn decode_chain(segment: &AudioSegment, early: f64) -> String {
    let mut sought = segment.clone();
    sought.source_in = 0.0;
    for mute in &mut sought.mutes {
        mute.from -= segment.source_in;
        mute.to -= segment.source_in;
    }
    for part in &mut sought.lowered {
        part.from -= segment.source_in;
        part.to -= segment.source_in;
    }
    let mut chain = format!(
        "aformat=sample_fmts=flt:sample_rates=48000:channel_layouts=stereo,atrim=start={early:.6}:duration={:.6},asetpts=PTS-STARTPTS",
        segment.duration * segment.speed
    );
    // At normal speed the Rust reader applies the same sample ramps as
    // AVFoundation. A long list of aeval expressions evaluates every mute
    // for every sample, even minutes away from the nearest muted word.
    // Other speeds still mute before atempo, on the source's clock.
    if (segment.speed - 1.0).abs() > 1e-6 {
        if let Some(mute) = mute_filter(&sought) {
            chain.push_str(&mute);
        }
    }
    let mut tempo = segment.speed;
    while (tempo - 1.0).abs() > 1e-6 {
        let step = tempo.clamp(0.5, 2.0);
        chain.push_str(&format!(",atempo={step:.6}"));
        tempo /= step;
    }
    chain
}

trait Source {
    /// Fills `out` (interleaved stereo); returns the frames written, 0 at the end.
    fn read(&mut self, out: &mut [f32]) -> Result<usize, String>;
}

/// What a stretch is held down by: its clip's mutes and lowered stretches.
#[derive(Clone, Default)]
struct Held {
    mutes: Vec<Mute>,
    lowered: Vec<Lowered>,
}

impl Held {
    fn of(segment: &AudioSegment) -> Self {
        Self {
            mutes: segment.mutes.clone(),
            lowered: segment.lowered.clone(),
        }
    }
}

fn apply_held(out: &mut [f32], frames: usize, held: &Held, from: f64) {
    let to = from + frames as f64 / RATE as f64;
    let fade = MUTE_FADE_SECONDS;
    let mutes: Vec<Mute> = held
        .mutes
        .iter()
        .filter(|mute| mute.to + fade > from && mute.from - fade < to)
        .copied()
        .collect();
    let lowered: Vec<Lowered> = held
        .lowered
        .iter()
        .filter(|part| part.to + RAISE_SECONDS > from && part.from - LOWER_SECONDS < to)
        .copied()
        .collect();
    if !(mutes.is_empty() && lowered.is_empty()) {
        for (index, frame) in out
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .take(frames)
            .enumerate()
        {
            let gain = held_gain(&mutes, &lowered, from + index as f64 / RATE as f64) as f32;
            for sample in frame {
                *sample *= gain;
            }
        }
    }
}

/// A stretch decoded by AVFoundation, its mutes applied here on the source's clock.
#[cfg(target_os = "macos")]
struct NativeSource {
    reader: crate::mac_media::SoundReader,
    held: Held,
    /// Source seconds of the next frame.
    time: f64,
}

#[cfg(target_os = "macos")]
impl Source for NativeSource {
    fn read(&mut self, out: &mut [f32]) -> Result<usize, String> {
        let frames = self.reader.read(out)?;
        apply_held(out, frames, &self.held, self.time);
        self.time += frames as f64 / RATE as f64;
        Ok(frames)
    }
}

/// A stretch decoded by FFmpeg (other formats, other speeds, other systems).
/// Its end is checked: a decoder that failed (a missing or broken file) is an
/// error, never a stretch of silence in an export that looks fine.
struct FfmpegSource {
    child: crate::util::Watched,
    stdout: BufReader<ChildStdout>,
    /// FFmpeg's complaints, read as they come (so a full pipe never blocks it).
    stderr: Option<std::thread::JoinHandle<String>>,
    path: PathBuf,
    ended: bool,
    held: Held,
    time: f64,
}

impl FfmpegSource {
    fn open(path: &Path, segment: &AudioSegment) -> Result<Self, String> {
        let early = SEEK_EARLY.min(segment.source_in).max(0.0);
        let mut child = crate::util::quiet_ffmpeg()
            .args(["-nostdin", "-threads", "1"])
            .args(["-ss", &format!("{:.6}", segment.source_in - early)])
            .args([
                "-t",
                &format!("{:.6}", early + segment.duration * segment.speed + 0.05),
            ])
            .args(crate::util::input_args(path))
            .arg("-i")
            .arg(path)
            .args([
                "-vn",
                "-af",
                &decode_chain(segment, early),
                "-f",
                "f32le",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("ffmpeg: {error}"))?;
        let stdout = child.stdout.take().ok_or("ffmpeg stdout")?;
        let stderr = crate::util::drain_text(child.stderr.take());
        Ok(Self {
            child: crate::util::Watched::new(child),
            stdout: BufReader::with_capacity(1 << 16, stdout),
            stderr,
            path: path.to_owned(),
            ended: false,
            held: if (segment.speed - 1.0).abs() <= 1e-6 {
                Held::of(segment)
            } else {
                Held::default()
            },
            time: segment.source_in,
        })
    }

    /// At the end of its output: whether FFmpeg finished or failed.
    fn finish(&mut self) -> Result<(), String> {
        if self.ended {
            return Ok(());
        }
        self.ended = true;
        let status = self.child.wait().map_err(|error| error.to_string())?;
        if status.success() {
            return Ok(());
        }
        let stderr = crate::util::drained(self.stderr.take());
        if crate::util::is_url(&self.path) {
            if status.code().is_some() {
                crate::util::cloud_read_failed(&self.path);
            }
            // FFmpeg's diagnostic can contain the entire private input URL.
            return Err(format!(
                "could not decode the sound of cloud footage ({status})"
            ));
        }
        let status = status.to_string();
        let why = crate::util::last_line(&stderr, &status);
        Err(format!(
            "could not decode the sound of {}: {why}",
            self.path.display()
        ))
    }
}

impl Source for FfmpegSource {
    fn read(&mut self, out: &mut [f32]) -> Result<usize, String> {
        let filled =
            pcm::read(&mut self.stdout, out).map_err(|error| format!("decoding sound: {error}"))?;
        if filled < out.len() {
            self.finish()?;
        }
        let frames = filled / 2;
        apply_held(out, frames, &self.held, self.time);
        self.time += frames as f64 / RATE as f64;
        Ok(frames)
    }
}

/// A part's volume, sampled once a frame from its keyframes and ramped
/// linearly between (`AudioSegment::volume_at`), without solving the curve
/// for every sample.
struct Volume<'a> {
    segment: &'a AudioSegment,
    /// The frame (into the clip) the gains below are for, and its gain and the next frame's.
    below: f64,
    from: f32,
    to: f32,
}

impl<'a> Volume<'a> {
    fn new(segment: &'a AudioSegment) -> Self {
        let gain = segment.volume_at(0.0);
        Self {
            segment,
            below: f64::NAN,
            from: gain,
            to: gain,
        }
    }

    /// The gain `time` seconds into the segment (its clip's frames from `lead` on, as `AudioSegment::volume_at`).
    fn at(&mut self, time: f64) -> f32 {
        if self.segment.volume_keys.is_empty() {
            return self.from;
        }
        let frame = (time - self.segment.lead).max(0.0) * self.segment.fps;
        let below = frame.floor();
        if below != self.below {
            let gain = |frame: f64| 10_f32.powf(self.segment.volume_db_at(frame as f32) / 20.0);
            self.below = below;
            self.from = gain(below);
            self.to = gain(below + 1.0);
        }
        self.from + (self.to - self.from) * (frame - below) as f32
    }
}

/// A source with one of its sides, or both mixed, in both ears (an audio clip's `channel`).
struct OneSide {
    inner: Box<dyn Source>,
    side: SoundChannel,
}

impl Source for OneSide {
    fn read(&mut self, out: &mut [f32]) -> Result<usize, String> {
        let frames = self.inner.read(out)?;
        for frame in out.as_chunks_mut::<2>().0.iter_mut().take(frames) {
            let [left, right] = *frame;
            let kept = match self.side {
                SoundChannel::Left => left,
                SoundChannel::Right => right,
                // Equal power: a voice on one side loses 3 dB, one on both gains 3, never twice as loud.
                SoundChannel::Both => (left + right) * std::f32::consts::FRAC_1_SQRT_2,
                // Never made for it (`Sources::open`): its own sides as they are.
                SoundChannel::Stereo => return Ok(frames),
            };
            *frame = [kept, kept];
        }
        Ok(frames)
    }
}

/// A source with a voice's polish run over it (an audio clip's `voice`,
/// `edit_core::Polisher`), opened `skip` frames early on its own clip's
/// sound so the chain has settled where the part starts: a play from the
/// middle of a voice-over, or a kept block of it, sounds as the whole export does.
struct Polished {
    inner: Box<dyn Source>,
    polisher: Polisher,
    skip: usize,
}

impl Source for Polished {
    fn read(&mut self, out: &mut [f32]) -> Result<usize, String> {
        while self.skip > 0 {
            let wanted = self.skip.min(out.len() / 2);
            if wanted == 0 {
                break;
            }
            let buffer = out.get_mut(..wanted * 2).unwrap_or_default();
            let got = self.inner.read(buffer)?;
            if got == 0 {
                self.skip = 0;
                return Ok(0);
            }
            self.polisher
                .process(buffer.get_mut(..got * 2).unwrap_or_default());
            self.skip -= got;
        }
        let frames = self.inner.read(out)?;
        self.polisher
            .process(out.get_mut(..frames * 2).unwrap_or_default());
        Ok(frames)
    }
}

/// Whether AVFoundation's own seek can be trusted to land on the sample.
/// It can in a container with a sample index (MOV/MP4/M4A) and in uncompressed
/// sound (WAV/AIFF/CAF, where time is a byte count). In a standalone compressed
/// stream without one (FLAC, MP3 and the like) it estimates a byte offset:
/// music-removed FLAC, mostly silence with dialogue only where the edit plays,
/// compressed so unevenly that a seek to 31 minutes played its second
/// (#125). FFmpeg seeks those exactly, so they never take the native path.
#[cfg(any(target_os = "macos", test))]
fn native_seeks_sample_accurately(path: &Path) -> bool {
    let Some(extension) = path.extension().and_then(|one| one.to_str()) else {
        return false;
    };
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "mov" | "mp4" | "m4v" | "m4a" | "wav" | "aif" | "aiff" | "caf"
    )
}

/// Opens the decoder for a part: native at speed 1 where AVFoundation reads
/// the file and its seek is sample-accurate, FFmpeg otherwise, with only one
/// side heard when the clip says so.
struct Sources {
    // Read by the Mac's AVFoundation path only.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    native: bool,
    /// Each file's sound, opened once (None: AVFoundation can't read it).
    #[cfg(target_os = "macos")]
    sounds: HashMap<PathBuf, Option<crate::mac_media::Sound>>,
}

impl Sources {
    fn new(native: bool) -> Self {
        Self {
            native,
            #[cfg(target_os = "macos")]
            sounds: HashMap::new(),
        }
    }

    fn open(&mut self, part: &Part) -> Result<Box<dyn Source>, String> {
        let Some(preset) = part.segment.voice else {
            return self.sided(part);
        };
        // Up to POLISH_PREROLL seconds of the clip's own sound before the part, run and let go.
        let segment = &part.segment;
        let speed = segment.speed.max(1e-6);
        let pre = POLISH_PREROLL
            .min(part.elapsed)
            .min(segment.source_in / speed)
            .max(0.0);
        let skip = (pre * RATE as f64).floor() as usize;
        let pre = skip as f64 / RATE as f64;
        let mut earlier = part.clone();
        earlier.segment.source_in -= pre * speed;
        earlier.segment.start -= pre;
        earlier.segment.duration += pre;
        earlier.elapsed -= pre;
        Ok(Box::new(Polished {
            inner: self.sided(&earlier)?,
            polisher: Polisher::new(preset, RATE as f64),
            skip,
        }))
    }

    fn sided(&mut self, part: &Part) -> Result<Box<dyn Source>, String> {
        let inner = self.decoder(part)?;
        Ok(match part.segment.channel {
            None | Some(SoundChannel::Stereo) => inner,
            Some(side) => Box::new(OneSide { inner, side }),
        })
    }

    fn decoder(&mut self, part: &Part) -> Result<Box<dyn Source>, String> {
        let segment = &part.segment;
        #[cfg(target_os = "macos")]
        // AVFoundation only reads local files: a cloud original's URL is FFmpeg's.
        if self.native
            && (segment.speed - 1.0).abs() < 1e-9
            && !crate::util::is_url(&part.path)
            && native_seeks_sample_accurately(&part.path)
        {
            let sound = self.sounds.entry(part.path.clone()).or_insert_with(|| {
                crate::mac_media::Sound::open(&part.path)
                    .map_err(|error| {
                        crate::log::warn(
                            "export",
                            format!(
                                "native sound of {}: {error}; using FFmpeg",
                                part.path.display()
                            ),
                        );
                    })
                    .ok()
            });
            if let Some(sound) = sound {
                match sound.stretch(segment.source_in, segment.duration) {
                    Ok(reader) => {
                        return Ok(Box::new(NativeSource {
                            reader,
                            held: Held::of(segment),
                            time: segment.source_in,
                        }));
                    }
                    Err(error) => crate::log::warn(
                        "export",
                        format!(
                            "native sound of {} at {:.2}s: {error}; using FFmpeg",
                            part.path.display(),
                            segment.source_in
                        ),
                    ),
                }
            }
        }
        Ok(Box::new(FfmpegSource::open(&part.path, segment)?))
    }
}

struct Active {
    part: usize,
    source: Box<dyn Source>,
    /// Output frames the part covers, `[first, end)`, and the next one to mix.
    first: usize,
    end: usize,
    next: usize,
}

/// Mixes `parts` into `total` frames of 48 kHz stereo float, handing each
/// window to `sink` in order.
pub fn mix(
    parts: &[Part],
    total: usize,
    cancel: &AtomicBool,
    progress: impl FnMut(f32),
    sink: impl FnMut(&[f32]) -> Result<(), String>,
) -> Result<(), String> {
    // EDIT_FFMPEG_AUDIO=1 decodes everything with FFmpeg, for diagnosis.
    let native = std::env::var_os("EDIT_FFMPEG_AUDIO").is_none();
    mix_with(Sources::new(native), parts, total, cancel, progress, sink)
}

/// The mix for playing (Edit.app's player, `crate::player`): `window` frames
/// at a time to `sink`, which holds the mixer back while the speaker is full,
/// nothing logged. A seek or a stop sets `cancel`, and the mix ends: its
/// FFmpegs are killed then, as an export's are (`util::killed_on_cancel`),
/// since one waiting on a stream held the mix in its read past the cancel,
/// reading on beside the play that replaced it (the Nov 21 audit). A part
/// that won't open or decode is told to `broken` and is silent, and the rest
/// plays on: one file gone from this Mac silenced the whole play after it (the
/// Nov 20 audit). An export still fails on it (`mix`).
pub fn mix_live(
    parts: &[Part],
    total: usize,
    window: usize,
    cancel: &AtomicBool,
    sink: impl FnMut(&[f32]) -> Result<(), String>,
    mut broken: impl FnMut(&Part, &str),
) -> Result<(), String> {
    let native = std::env::var_os("EDIT_FFMPEG_AUDIO").is_none();
    crate::util::killed_on_cancel(cancel, || {
        mix_windows(
            Sources::new(native),
            parts,
            total,
            window.max(RATE / 100),
            cancel,
            |_| {},
            sink,
            Some(&mut broken),
        )
    })
    .map_err(|error| {
        if cancel.load(Ordering::Acquire) {
            "cancelled".to_owned()
        } else {
            error
        }
    })
}

/// A cancel kills the export's decoders, so a read that fails after it is
/// the cancel's doing: said as "cancelled", not as a sound that couldn't be
/// decoded (JJ's Mac, Nov 5: every smooth-playback render a newer edit
/// replaced was logged as "sound failed … signal: 9 (SIGKILL)").
fn mix_with(
    sources: Sources,
    parts: &[Part],
    total: usize,
    cancel: &AtomicBool,
    progress: impl FnMut(f32),
    sink: impl FnMut(&[f32]) -> Result<(), String>,
) -> Result<(), String> {
    mix_windows(sources, parts, total, WINDOW, cancel, progress, sink, None).map_err(|error| {
        if cancel.load(Ordering::Acquire) {
            "cancelled".to_owned()
        } else {
            error
        }
    })
}

/// What a play is told of a part that won't open or decode (`mix_live`).
type Broken<'a> = dyn FnMut(&Part, &str) + 'a;

#[allow(clippy::too_many_arguments)]
fn mix_windows(
    mut sources: Sources,
    parts: &[Part],
    total: usize,
    window_frames: usize,
    cancel: &AtomicBool,
    mut progress: impl FnMut(f32),
    mut sink: impl FnMut(&[f32]) -> Result<(), String>,
    // Playing: a part that fails is told here and left silent (and nothing is logged). An export: None, and it fails.
    mut broken: Option<&mut Broken>,
) -> Result<(), String> {
    let log = broken.is_none();
    let frame_of = |seconds: f64| ((seconds * RATE as f64).round().max(0.0) as usize).min(total);
    let mut order: Vec<usize> = (0..parts.len()).collect();
    order.sort_by(|a, b| {
        let start = |index: usize| parts.get(index).map_or(0.0, |part| part.segment.start);
        start(*a).total_cmp(&start(*b))
    });
    let mut waiting = order.into_iter().peekable();
    let mut active: Vec<Active> = Vec::new();
    let mut window = vec![0.0_f32; window_frames * 2];
    let mut scratch = vec![0.0_f32; window_frames * 2];
    let mut from = 0;
    let (mut opening, mut reading, mut opened) = (Duration::ZERO, Duration::ZERO, 0);
    while from < total {
        crate::util::check_cancel_flag(cancel)?;
        let to = (from + window_frames).min(total);
        while let Some(&index) = waiting.peek() {
            let Some(part) = parts.get(index) else {
                waiting.next();
                continue;
            };
            let first = frame_of(part.segment.start);
            if first >= to {
                break;
            }
            waiting.next();
            let end = frame_of(part.segment.start + part.segment.duration);
            if end > first {
                let started = Instant::now();
                let source = match (sources.open(part), broken.as_mut()) {
                    (Ok(source), _) => source,
                    (Err(error), Some(broken)) if !cancel.load(Ordering::Acquire) => {
                        broken(part, &error);
                        continue;
                    }
                    (Err(error), _) => return Err(error),
                };
                opening += started.elapsed();
                opened += 1;
                active.push(Active {
                    part: index,
                    source,
                    first,
                    end,
                    next: first,
                });
            }
        }
        let out = window.get_mut(..(to - from) * 2).unwrap_or_default();
        out.fill(0.0);
        for sound in &mut active {
            let (start, stop) = (sound.next.max(from), sound.end.min(to));
            if start >= stop {
                continue;
            }
            let Some(part) = parts.get(sound.part) else {
                continue;
            };
            let wanted = stop - start;
            let buffer = scratch.get_mut(..wanted * 2).unwrap_or_default();
            let mut got = 0;
            let started = Instant::now();
            let mut failed = false;
            while got < wanted {
                let n = match (
                    sound
                        .source
                        .read(buffer.get_mut(got * 2..).unwrap_or_default()),
                    broken.as_mut(),
                ) {
                    (Ok(n), _) => n,
                    (Err(error), Some(broken)) if !cancel.load(Ordering::Acquire) => {
                        broken(part, &error);
                        failed = true;
                        0
                    }
                    (Err(error), _) => return Err(error),
                };
                if n == 0 {
                    break;
                }
                got += n;
            }
            reading += started.elapsed();
            // A source that ends early (a clip past its file's end) is silent after.
            buffer.get_mut(got * 2..).unwrap_or_default().fill(0.0);
            let offset = start - from;
            let mut volume = Volume::new(&part.segment);
            for (index, (frame, mixed)) in buffer
                .as_chunks::<2>()
                .0
                .iter()
                .zip(
                    out.get_mut(offset * 2..)
                        .unwrap_or_default()
                        .as_chunks_mut::<2>()
                        .0
                        .iter_mut(),
                )
                .enumerate()
            {
                let time = part.elapsed + (start - sound.first + index) as f64 / RATE as f64;
                let gain = volume.at(time) * fade_gain(&part.segment, part.original, time);
                for (value, sample) in mixed.iter_mut().zip(frame) {
                    *value += sample * gain;
                }
            }
            // A part that failed mid-read is silent from there: what it gave is mixed, and it's let go.
            sound.next = if failed { sound.end } else { stop };
        }
        active.retain(|sound| sound.next < sound.end);
        sink(out)?;
        from = to;
        progress(from as f32 / total.max(1) as f32);
    }
    if log {
        crate::log::info(
            "export",
            format!(
                "mixed {opened} sounds: {} opening them, {} decoding",
                crate::log::human(opening),
                crate::log::human(reading)
            ),
        );
    }
    Ok(())
}

/// The gain (dB) bringing a mix measured at `integrated` LUFS with a true
/// peak of `peak` (linear) to `target`, held so the peak stays under the ceiling.
pub fn normalising_gain(integrated: f64, target: f64) -> f64 {
    if !integrated.is_finite() {
        return 0.0;
    }
    // Peaks are the limiter's job: capping the gain at the loudest one let a
    // single hit hold a whole video several LU under the target.
    (target - integrated).clamp(-30.0, 40.0)
}

/// Sample-peak ceiling the limiter holds (dBFS): under -1 dBTP with
/// room for peaks between samples and for the encoder.
const LIMIT_CEILING_DB: f32 = -2.0;
/// The limiter's look-ahead (and its attack): 5 ms.
const LIMIT_LOOK: usize = RATE / 200;
/// How quickly it lets go after a peak (time constant, seconds).
const LIMIT_RELEASE: f32 = 0.1;

/// A look-ahead peak limiter, streaming (constant memory however long the
/// mix): each frame's gain is the lowest any frame in the look-ahead needs,
/// averaged over the look-ahead (so it ramps down before a peak and every
/// peak still lands under the ceiling), recovering over ~100 ms. Delays the
/// sound by `LIMIT_LOOK - 1` frames, which `finish` gives back.
pub struct Limiter {
    ceiling: f32,
    release: f32,
    /// Frames waiting for their gain.
    delay: std::collections::VecDeque<[f32; 2]>,
    /// (frame, gain it needs), increasing gains: the window's minimum first.
    mins: std::collections::VecDeque<(usize, f32)>,
    /// The last LIMIT_LOOK window minimums, and their sum.
    boxed: std::collections::VecDeque<f32>,
    sum: f64,
    gain: f32,
    frame: usize,
    /// Frames turned down, and the deepest reduction (linear gain).
    pub limited: usize,
    pub deepest: f32,
}

impl Default for Limiter {
    fn default() -> Self {
        Self {
            ceiling: 10_f32.powf(LIMIT_CEILING_DB / 20.0),
            release: 1.0 - (-1.0 / (LIMIT_RELEASE * RATE as f32)).exp(),
            delay: std::collections::VecDeque::with_capacity(LIMIT_LOOK + 1),
            mins: std::collections::VecDeque::new(),
            boxed: std::collections::VecDeque::with_capacity(LIMIT_LOOK + 1),
            sum: 0.0,
            gain: 1.0,
            frame: 0,
            limited: 0,
            deepest: 1.0,
        }
    }
}

impl Limiter {
    /// Takes interleaved stereo frames, appends the limited ones ready so far to `out`.
    pub fn process(&mut self, samples: &[f32], out: &mut Vec<f32>) {
        for frame in samples.as_chunks::<2>().0 {
            self.push(*frame, out);
        }
    }

    /// The frames still held back (the look-ahead's worth).
    pub fn finish(&mut self, out: &mut Vec<f32>) {
        for _ in 1..LIMIT_LOOK {
            self.push([0.0, 0.0], out);
        }
    }

    fn push(&mut self, frame: [f32; 2], out: &mut Vec<f32>) {
        let [left, right] = frame;
        let peak = left.abs().max(right.abs());
        let needs = if peak > self.ceiling {
            self.ceiling / peak
        } else {
            1.0
        };
        // The lowest gain any frame in the trailing look-ahead needs.
        while self.mins.back().is_some_and(|(_, gain)| *gain >= needs) {
            self.mins.pop_back();
        }
        self.mins.push_back((self.frame, needs));
        while self
            .mins
            .front()
            .is_some_and(|(at, _)| *at + LIMIT_LOOK <= self.frame)
        {
            self.mins.pop_front();
        }
        let lowest = self.mins.front().map_or(1.0, |(_, gain)| *gain);
        // Averaged over the look-ahead: every average covering a peak's frame is at most its need.
        self.boxed.push_back(lowest);
        self.sum += f64::from(lowest);
        if self.boxed.len() > LIMIT_LOOK {
            self.sum -= f64::from(self.boxed.pop_front().unwrap_or(1.0));
        }
        self.delay.push_back(frame);
        self.frame += 1;
        if self.delay.len() < LIMIT_LOOK {
            return;
        }
        let smooth = (self.sum / LIMIT_LOOK as f64) as f32;
        // Down at once, back up gently.
        self.gain = smooth.min(self.gain + (1.0 - self.gain) * self.release);
        if self.gain < 0.999 {
            self.limited += 1;
            self.deepest = self.deepest.min(self.gain);
        }
        let [left, right] = self.delay.pop_front().unwrap_or([0.0, 0.0]);
        out.push(left * self.gain);
        out.push(right * self.gain);
    }
}

/// How the mix is encoded.
pub struct Encoding<'a> {
    /// FFmpeg's codec arguments for the format.
    pub codec: &'a [String],
    /// AAC at this bitrate through AudioToolbox instead, where there is one
    /// (an .m4a output; FFmpeg's own AAC encoder is several times slower).
    pub aac: Option<u32>,
}

trait Sink {
    fn write(&mut self, samples: &[f32]) -> Result<(), String>;
    fn finish(self: Box<Self>) -> Result<(), String>;
}

#[cfg(target_os = "macos")]
impl Sink for crate::mac_media::SoundWriter {
    fn write(&mut self, samples: &[f32]) -> Result<(), String> {
        crate::mac_media::SoundWriter::write(self, samples)
    }
    fn finish(mut self: Box<Self>) -> Result<(), String> {
        crate::mac_media::SoundWriter::finish(&mut self)
    }
}

struct FfmpegSink {
    child: crate::util::Watched,
    stdin: Option<BufWriter<std::process::ChildStdin>>,
    stderr: Option<std::thread::JoinHandle<String>>,
}

impl FfmpegSink {
    fn open(codec: &[String], output: &Path) -> Result<Self, String> {
        let mut child = crate::util::quiet_ffmpeg()
            .args(["-y", "-threads", "2"])
            .args([
                "-f", "f32le", "-ar", "48000", "-ac", "2", "-i", "pipe:0", "-vn",
            ])
            .args(codec)
            .arg(output)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("ffmpeg: {error}"))?;
        let stderr = crate::util::drain_text(child.stderr.take());
        let stdin = child.stdin.take().ok_or("the sound encoder has no input")?;
        Ok(Self {
            child: crate::util::Watched::new(child),
            stdin: Some(BufWriter::with_capacity(1 << 20, stdin)),
            stderr,
        })
    }
}

impl Sink for FfmpegSink {
    fn write(&mut self, samples: &[f32]) -> Result<(), String> {
        self.stdin
            .as_mut()
            .ok_or("the sound encoder is closed")?
            .write_all(&pcm::bytes(samples))
            .map_err(|_| "the sound encoder stopped early".to_owned())
    }

    fn finish(mut self: Box<Self>) -> Result<(), String> {
        if let Some(mut stdin) = self.stdin.take() {
            stdin
                .flush()
                .map_err(|_| "the sound encoder stopped early".to_owned())?;
        }
        let status = self.child.wait().map_err(|error| error.to_string())?;
        let stderr = crate::util::drained(self.stderr.take());
        if !status.success() {
            return Err(crate::util::last_line(&stderr, "sound encode failed").to_owned());
        }
        Ok(())
    }
}

fn open_sink(encoding: &Encoding, output: &Path) -> Result<Box<dyn Sink>, String> {
    #[cfg(target_os = "macos")]
    if let Some(bitrate) = encoding.aac {
        match crate::mac_media::SoundWriter::open(output, bitrate) {
            Ok(writer) => return Ok(Box::new(writer)),
            Err(error) => crate::log::warn(
                "export",
                format!("native sound encoder unavailable: {error}; using FFmpeg"),
            ),
        }
    }
    Ok(Box::new(FfmpegSink::open(encoding.codec, output)?))
}

/// Frames of a kept block (`render_kept`): a minute, in whole AAC frames.
pub const BLOCK_FRAMES: usize = 2813 * AAC_FRAME;
/// Samples in an AAC frame.
const AAC_FRAME: usize = 1024;
/// Frames of the neighbours' sound each block is encoded with on either side,
/// so the frames either side of a join are made from the same sound.
const CONTEXT: usize = 2 * AAC_FRAME;
/// FFmpeg's AAC encoder's own delay, in frames (one AAC frame).
const PRIMING: usize = AAC_FRAME;
/// The frame before the sound's first, kept so the first decodes whole, and skipped as the encoder's delay.
const LEAD_IN: usize = AAC_FRAME;
/// AudioToolbox's AAC encoder's delay (`aac_at`, as AVAssetWriter's): 2112
/// frames, so its blocks lead with 3008 frames of context, which brings the
/// block's own first frame to the start of an AAC frame (5 frames in).
const AT_PRIMING: usize = 2112;
const AT_CONTEXT: usize = 3008;
/// What drawing a mix means for its kept blocks and the export's sound key: bump it by hand when a change makes
/// an export sound different (the mixer, fades, mutes, the limiter, the loudness). See chunks.rs's `RENDER_VERSION`.
pub const SOUND_VERSION: u32 = 5;
/// A gating block of the loudness measure (BS.1770: 400 ms), and the step between them (100 ms).
const GATE: usize = RATE * 2 / 5;
const HOP: usize = RATE / 10;
/// Sound before a block mixed with it when it's brought to a loudness: a gating block's worth for the
/// measure, and more to settle the meter's filter and the limiter (whose release is 100 ms).
const LOUD_BEFORE: usize = GATE + HOP;
/// A mix measured within this of the last one's loudness (LU) keeps the last one's gain, so a small change in
/// a long edit leaves its other minutes as they were (each minute's encode is at its gain).
const GAIN_HOLD_LU: f64 = 0.1;

/// How a kept sound is made (`render_kept`).
#[derive(Clone, Copy, Debug)]
pub struct Kept {
    /// AAC at this many bits a second.
    pub bitrate: u32,
    /// Brought to this integrated loudness (LUFS) through the limiter, as `render` does.
    pub loudness: Option<f64>,
    /// AudioToolbox's AAC (the Mac's, through FFmpeg's `aac_at`): what a Mac's
    /// export was encoded with whole (AVAssetWriter), rather than FFmpeg's own.
    pub audiotoolbox: bool,
    /// Smooth playback's: encoded at a lower priority.
    pub background: bool,
}

impl Kept {
    /// FFmpeg's AAC at `bitrate`, as it is, behind the person's work (smooth playback's).
    pub fn plain(bitrate: u32) -> Self {
        Self {
            bitrate,
            loudness: None,
            audiotoolbox: false,
            background: true,
        }
    }

    /// Context before and after a block, and the encoder's delay.
    fn lead(&self) -> (usize, usize) {
        if self.audiotoolbox {
            (AT_CONTEXT, AT_PRIMING)
        } else {
            (CONTEXT, PRIMING)
        }
    }
}

/// Whether this FFmpeg has AudioToolbox's AAC encoder (a Mac's).
pub fn has_audiotoolbox() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !cfg!(target_os = "macos") {
        return false;
    }
    if let Some(found) = FOUND.get() {
        return *found;
    }
    let output = crate::util::watched_output(
        crate::util::ffmpeg_command()
            .args(["-hide_banner", "-encoders"])
            .stdin(Stdio::null()),
    );
    if crate::util::cancelled() {
        return false;
    }
    *FOUND.get_or_init(|| {
        output.is_ok_and(|output| {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .any(|line| line.split_whitespace().nth(1) == Some("aac_at"))
        })
    })
}

/// `parts` (seconds into a span) cut to `[offset, offset + seconds)` of it,
/// as [`parts`] cuts a timeline's: each one's start, length, source and
/// clock (`elapsed`, which its fades and volume read) moved to the cut.
pub fn cut(parts: &[Part], offset: f64, seconds: f64) -> Vec<Part> {
    parts
        .iter()
        .filter_map(|part| {
            let from = part.segment.start.max(offset);
            let to = (part.segment.start + part.segment.duration).min(offset + seconds);
            if to <= from {
                return None;
            }
            let into = from - part.segment.start;
            let mut segment = part.segment.clone();
            segment.source_in += into * segment.speed;
            segment.start = from - offset;
            segment.duration = to - from;
            Some(Part {
                path: part.path.clone(),
                segment,
                elapsed: part.elapsed + into,
                original: part.original,
            })
        })
        .collect()
}

/// What a block of the mix sounds like, as a name: its parts (files by
/// content, never by clip or media id, so a clip split or renamed that plays
/// the same is the same) and its length. A fade (or crossfade) that isn't
/// heard in the block isn't part of it, nor the clip's length when its fade
/// out isn't (Nov 30: a fade added at a clip's end made every minute of the
/// clip again).
fn block_key(parts: &[Part], frames: usize) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    "sound-block-v2".hash(&mut hasher);
    SOUND_VERSION.hash(&mut hasher);
    frames.hash(&mut hasher);
    for part in parts {
        crate::chunks::content_key(&part.path).hash(&mut hasher);
        let mut segment = part.segment.clone();
        segment.clip.clear();
        segment.media.clear();
        let fade_in = if segment.cross_in > 0.0 {
            segment.cross_in
        } else {
            segment.fade_in
        };
        let fade_out = if segment.cross_out > 0.0 {
            segment.cross_out
        } else {
            segment.fade_out
        };
        let hears_in = fade_in > 0.0 && part.elapsed < fade_in;
        let hears_out =
            fade_out > 0.0 && part.original - (part.elapsed + segment.duration) < fade_out;
        if !hears_in {
            segment.fade_in = 0.0;
            segment.cross_in = 0.0;
        }
        if !hears_out {
            segment.fade_out = 0.0;
            segment.cross_out = 0.0;
        }
        // Where in its clip it plays matters only to a fade, a volume curve or a voice's polish (its preroll) heard here.
        let clock =
            hears_in || hears_out || !segment.volume_keys.is_empty() || segment.voice.is_some();
        // A sound with no polish or lowered stretch is named as before there were any, so no block made then is made again.
        let said = format!("{segment:?}")
            .replace(", voice: None }", " }")
            .replace(", lowered: []", "");
        format!(
            "{said}|{}|{}",
            if clock { part.elapsed } else { 0.0 }.to_bits(),
            if hears_out { part.original } else { 0.0 }.to_bits()
        )
        .hash(&mut hasher);
    }
    format!("{:016x}", hasher.finish())
}

/// The AAC frames of an ADTS stream, each with its header.
fn adts_frames(stream: &[u8]) -> Result<Vec<&[u8]>, String> {
    let mut frames = Vec::new();
    let mut at = 0;
    while at + 7 <= stream.len() {
        let header = stream.get(at..at + 7).unwrap_or_default();
        if header.first() != Some(&0xff) || header.get(1).is_none_or(|byte| byte & 0xf0 != 0xf0) {
            return Err("the sound's encoder wrote something that isn't AAC".to_owned());
        }
        let byte = |index: usize| usize::from(header.get(index).copied().unwrap_or(0));
        let length = ((byte(3) & 0x03) << 11) | (byte(4) << 3) | (byte(5) >> 5);
        if length < 7 || at + length > stream.len() {
            return Err("the sound's encoder wrote a cut-short AAC frame".to_owned());
        }
        frames.push(stream.get(at..at + length).unwrap_or_default());
        at += length;
    }
    Ok(frames)
}

/// One block encoded (AAC, ADTS) from `window`, its sound with `before` and
/// `after` frames of its neighbours' either side: only the frames that play
/// the block itself are kept, so blocks encoded apart join frame to frame as
/// if encoded whole. The edit's first block (none before it) keeps the frame
/// before its own too: a decoder makes a frame's sound with the one before it,
/// so without it the sound's first 1024 samples came out silent (Nov 30). The
/// join marks that frame as the encoder's delay ([`LEAD_IN`]).
fn encode_block(
    window: &[f32],
    before: usize,
    after: usize,
    frames: usize,
    how: &Kept,
) -> Result<Vec<u8>, String> {
    let (context, priming) = how.lead();
    let mut command = if how.background && cfg!(unix) && Path::new("/usr/bin/nice").exists() {
        let mut nice = Command::new("/usr/bin/nice");
        nice.args(["-n", "10"]).arg(crate::util::ffmpeg());
        nice
    } else {
        crate::util::ffmpeg_command()
    };
    let mut child = command
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "f32le",
            "-ar",
            "48000",
            "-ac",
            "2",
            "-i",
            "pipe:0",
        ])
        .args([
            "-c:a",
            if how.audiotoolbox { "aac_at" } else { "aac" },
            "-b:a",
            &how.bitrate.to_string(),
            "-f",
            "adts",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("ffmpeg: {error}"))?;
    let mut stdin = child.stdin.take().ok_or("ffmpeg stdin")?;
    // Silence where a neighbour is missing (the edit's start and end), so every block starts `context` frames in.
    let (output, fed) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || -> std::io::Result<()> {
            stdin.write_all(&vec![0; context.saturating_sub(before) * 8])?;
            stdin.write_all(&pcm::bytes(window))?;
            stdin.write_all(&vec![0; context.saturating_sub(after) * 8])
        });
        let output = crate::util::Watched::new(child).output();
        (output, writer.join())
    });
    let output = output.map_err(|error| format!("ffmpeg: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "encoding the sound: {}",
            crate::util::last_line(&stderr, "ffmpeg failed")
        ));
    }
    fed.map_err(|_| "the sound's encoder input stopped".to_owned())?
        .map_err(|error| format!("encoding the sound: {error}"))?;
    let all = adts_frames(&output.stdout)?;
    let first = (priming + context) / AAC_FRAME - usize::from(before == 0);
    let count = frames.div_ceil(AAC_FRAME) + usize::from(before == 0);
    let kept = all.get(first..first + count).ok_or_else(|| {
        format!(
            "the sound's encoder made {} frames, not {}",
            all.len(),
            first + count
        )
    })?;
    Ok(kept.concat())
}

/// Mixes `parts` (`total` frames) and encodes it to `output` (AAC, as `how`
/// says), keeping the encoded sound in `blocks` a minute at a time, each
/// named by what plays in it and around it: a minute that sounds as it did
/// last time is used as it is, and the others are mixed and encoded four at
/// once. Smooth playback mixed and encoded a 92-minute edit's whole sound
/// again after every turn, 4 to 5 minutes on one core, though a turn trimmed
/// one clip, and the next turn threw it away (JJ's Mac, Nov 5: eleven times in
/// 17 minutes). Each minute is encoded with its neighbours' sound either side
/// and only its own frames kept, so the minutes join frame to frame. (A
/// change that moves what follows it, a trim, is heard differently from there
/// on, and those minutes are made again, four at a time.)
///
/// Nov 30: an export's own sound too, not only smooth playback's (a change
/// anywhere mixed and encoded the whole sound again, minutes of a long edit).
/// Brought to a loudness, each minute's measure (BS.1770's 400 ms gating
/// blocks that end in it, `<key>.loud`) is kept with it, so the whole mix's
/// loudness is known without mixing what didn't change; the gain is the last
/// sound's while the loudness moved under [`GAIN_HOLD_LU`] (`gain.json`), so
/// the unchanged minutes' encodes, made at that gain, are kept too. Each
/// minute goes through the limiter with half a second of the sound before it.
pub fn render_kept(
    parts: &[Part],
    total: usize,
    how: &Kept,
    output: &Path,
    blocks: &Path,
    cancel: &AtomicBool,
    progress: impl FnMut(f32),
) -> Result<(), String> {
    render_kept_in(
        BLOCK_FRAMES,
        parts,
        total,
        how,
        output,
        blocks,
        cancel,
        progress,
    )
}

/// One block of a kept sound: where it plays, its sound with its
/// neighbours' (`pre` frames before it, `after` after), and its key.
struct Block {
    from: usize,
    frames: usize,
    window: Vec<Part>,
    window_frames: usize,
    pre: usize,
    after: usize,
    key: String,
}

impl Block {
    /// Its loudness measure (`Measured`).
    fn measure_path(&self, blocks: &Path) -> PathBuf {
        blocks.join(format!("{}.loud", self.key))
    }

    /// Its mix, kept for this run between its measure and its encode.
    fn scratch_path(&self, blocks: &Path) -> PathBuf {
        blocks.join(format!("{}.{}.mix", self.key, std::process::id()))
    }

    /// Its encode at `gain` dB (none: the mix as it is).
    fn encoded_path(&self, blocks: &Path, how: &Kept, gain: Option<f64>) -> PathBuf {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (
            "aac-block-v3",
            how.bitrate,
            how.audiotoolbox,
            gain.map(f64::to_bits),
            &self.key,
        )
            .hash(&mut hasher);
        blocks.join(format!("{:016x}.aac", hasher.finish()))
    }
}

/// A block's loudness: the energies (mean square, K-weighted, both ears) of
/// the gating blocks that end in it, and its highest true peak (linear).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Measured {
    energies: Vec<f64>,
    peak: f64,
}

/// The loudness (LUFS) of a gating block's energy.
fn lufs(energy: f64) -> f64 {
    -0.691 + 10.0 * energy.log10()
}

/// The integrated loudness (LUFS) of gating blocks' energies, gated as BS.1770
/// says (absolute at −70 LUFS, then 10 LU under the mean of those).
fn integrated(energies: &[f64]) -> f64 {
    let mean = |list: &[f64]| list.iter().sum::<f64>() / list.len() as f64;
    let heard: Vec<f64> = energies
        .iter()
        .copied()
        .filter(|energy| lufs(*energy) > -70.0)
        .collect();
    if heard.is_empty() {
        return f64::NEG_INFINITY;
    }
    let gate = lufs(mean(&heard)) - 10.0;
    let loud: Vec<f64> = heard
        .into_iter()
        .filter(|energy| lufs(*energy) > gate)
        .collect();
    if loud.is_empty() {
        f64::NEG_INFINITY
    } else {
        lufs(mean(&loud))
    }
}

/// `window` (stereo, starting `pre` frames before a block at `from` of
/// `frames`) measured as [`Measured`]: each gating block ending in the block
/// (on the mix's 100 ms grid), read from the meter as it's fed.
fn measure(window: &[f32], block: &Block, true_peak: bool) -> Result<Measured, String> {
    // The first pass needs the true peak. After the limiter only the gating
    // energies feed the correction, so don't oversample the whole mix again.
    let mut mode = ebur128::Mode::M;
    if true_peak {
        mode |= ebur128::Mode::TRUE_PEAK;
    }
    let mut meter = ebur128::EbuR128::new(2, RATE as u32, mode)
        .map_err(|error| format!("loudness meter: {error}"))?;
    let Block {
        pre, from, frames, ..
    } = *block;
    let start = from - pre;
    let mut fed = start;
    let mut out = Measured::default();
    let mut end = (from / HOP + 1) * HOP;
    while end <= from + frames {
        let slice = window
            .get((fed - start) * 2..(end - start) * 2)
            .ok_or("the mix came out short")?;
        meter
            .add_frames_f32(slice)
            .map_err(|error| format!("loudness meter: {error}"))?;
        fed = end;
        if end >= GATE {
            let loudness = meter
                .loudness_momentary()
                .map_err(|error| format!("loudness: {error}"))?;
            out.energies.push(if loudness.is_finite() {
                10_f64.powf((loudness + 0.691) / 10.0)
            } else {
                0.0
            });
        }
        end += HOP;
    }
    if let Some(rest) = window.get((fed - start) * 2..) {
        meter
            .add_frames_f32(rest)
            .map_err(|error| format!("loudness meter: {error}"))?;
    }
    if true_peak {
        out.peak = (0..2)
            .filter_map(|channel| meter.true_peak(channel).ok())
            .fold(0.0_f64, f64::max);
    }
    Ok(out)
}

/// The gain a kept sound was last made at, for the loudness it measured then.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct LastGain {
    target: f64,
    measured: f64,
    gain: f64,
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn save_measurement(path: &Path, value: &impl serde::Serialize) -> Result<(), String> {
    let bytes = serde_json::to_vec(value).map_err(|error| error.to_string())?;
    crate::util::write_cache(path, &bytes).map_err(|error| error.to_string())
}

fn write_samples(path: &Path, samples: &[f32]) -> Result<(), String> {
    crate::util::write_cache(path, &pcm::bytes(samples)).map_err(|error| error.to_string())
}

/// `window` through a fresh limiter, in its own place: the limiter's output
/// trails its input by its look-ahead, so a second of it at a time is written
/// back behind what's read.
fn limit_in_place(window: &mut [f32]) {
    let mut limiter = Limiter::default();
    // Each block starts at unity. With no peak over the threshold anywhere
    // (including both overlaps), every sample's gain remains exactly one.
    if window.iter().all(|sample| sample.abs() <= limiter.ceiling) {
        return;
    }
    let mut out = Vec::with_capacity(RATE * 2 + LIMIT_LOOK * 2);
    let mut written = 0;
    let mut read = 0;
    while read < window.len() {
        let end = (read + RATE * 2).min(window.len());
        out.clear();
        limiter.process(window.get(read..end).unwrap_or_default(), &mut out);
        read = end;
        if let Some(into) = window.get_mut(written..written + out.len()) {
            into.copy_from_slice(&out);
        }
        written += out.len();
    }
    out.clear();
    limiter.finish(&mut out);
    let rest = out.len().min(window.len().saturating_sub(written));
    if let (Some(into), Some(from)) = (window.get_mut(written..written + rest), out.get(..rest)) {
        into.copy_from_slice(from);
    }
}

#[cfg(test)]
static TEST_MADE: parking_lot::Mutex<Vec<PathBuf>> = parking_lot::Mutex::new(Vec::new());
#[cfg(test)]
static TEST_ENCODED: parking_lot::Mutex<Vec<PathBuf>> = parking_lot::Mutex::new(Vec::new());
#[cfg(test)]
static TEST_PANIC_IN: parking_lot::Mutex<Option<PathBuf>> = parking_lot::Mutex::new(None);

/// Runs `work` on each of `todo`, a few at once, until one fails or `cancel`;
/// `progress` hears the share done. A worker's panic is its block's failure:
/// uncaught, its worker ended without a word and the wait, counting finished
/// blocks, went round for ever.
fn each_block(
    todo: &[&Block],
    blocks: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
    work: &(dyn Fn(&Block) -> Result<(), String> + Sync),
) -> Result<(), String> {
    if todo.is_empty() {
        return Ok(());
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let finished = std::sync::atomic::AtomicUsize::new(0);
    let failure = parking_lot::Mutex::new(None::<String>);
    let workers = std::thread::available_parallelism()
        .map_or(2, |count| count.get() / 3)
        .clamp(1, 4)
        .min(todo.len());
    // The export's decoders, so its Cancel ends the ones these workers start too.
    let decoders = crate::util::decoders();
    let _ = blocks;
    std::thread::scope(|scope| {
        let (running, ended) = crate::util::completion();
        for _ in 0..workers {
            let decoders = decoders.clone();
            let worker = running.clone();
            scope.spawn(|| {
                let _running = worker;
                crate::util::with_decoders(decoders, || loop {
                    if cancel.load(Ordering::Acquire) || failure.lock().is_some() {
                        return;
                    }
                    let Some(one) = todo.get(next.fetch_add(1, Ordering::AcqRel)) else {
                        return;
                    };
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        #[cfg(test)]
                        if TEST_PANIC_IN.lock().as_deref() == Some(blocks) {
                            panic!("a worker's panic");
                        }
                        work(one)
                    }))
                    .unwrap_or_else(|_| Err("the sound's mix stopped unexpectedly".to_owned()));
                    match result {
                        Ok(()) => {
                            finished.fetch_add(1, Ordering::AcqRel);
                        }
                        Err(error) => {
                            failure.lock().get_or_insert(error);
                        }
                    }
                })
            });
        }
        drop(running);
        while finished.load(Ordering::Acquire) < todo.len()
            && failure.lock().is_none()
            && !cancel.load(Ordering::Acquire)
        {
            progress(finished.load(Ordering::Acquire) as f32 / todo.len() as f32);
            if ended(Duration::from_millis(200)) {
                break;
            }
        }
    });
    crate::util::check_cancel_flag(cancel)?;
    match failure.into_inner() {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// `render_kept` in blocks of `block` frames (whole AAC frames).
#[allow(clippy::too_many_arguments)]
fn render_kept_in(
    block: usize,
    parts: &[Part],
    total: usize,
    how: &Kept,
    output: &Path,
    blocks: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(f32),
) -> Result<(), String> {
    use std::hash::{Hash, Hasher};
    let began = Instant::now();
    std::fs::create_dir_all(blocks).map_err(|error| error.to_string())?;
    let (context, _) = how.lead();
    let plan: Vec<Block> = (0..total.div_ceil(block))
        .map(|index| {
            let from = index * block;
            let frames = block.min(total - from);
            let pre = if how.loudness.is_some() {
                LOUD_BEFORE.max(context)
            } else {
                context
            }
            .min(from);
            let after = context.min(total - from - frames);
            let window_frames = pre + frames + after;
            let window = cut(
                parts,
                (from - pre) as f64 / RATE as f64,
                window_frames as f64 / RATE as f64,
            );
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            ("kept-v2", pre, after, block_key(&window, window_frames)).hash(&mut hasher);
            Block {
                from,
                frames,
                window,
                window_frames,
                pre,
                after,
                key: format!("{:016x}", hasher.finish()),
            }
        })
        .collect();
    // Each file made once: identical minutes (silence, a looped bed) are one block, and two workers writing one
    // `.partial` had one's rename fail under the other.
    let unique = |wanted: &dyn Fn(&Block) -> bool| -> Vec<&Block> {
        let mut seen = std::collections::HashSet::new();
        plan.iter()
            .filter(|one| wanted(one) && seen.insert(one.key.clone()))
            .collect()
    };
    let mix_block = |one: &Block| -> Result<Vec<f32>, String> {
        #[cfg(test)]
        TEST_MADE.lock().push(blocks.join(&one.key));
        // Mixed for its measure this run: read back, not mixed again.
        if let Ok(mut file) = std::fs::File::open(one.scratch_path(blocks)) {
            if file
                .metadata()
                .is_ok_and(|m| m.len() == (one.window_frames * 8) as u64)
            {
                let mut window = vec![0.0; one.window_frames * 2];
                if pcm::read(&mut file, &mut window).ok() == Some(window.len()) {
                    return Ok(window);
                }
            }
        }
        let mut window = Vec::with_capacity(one.window_frames * 2);
        mix(
            &one.window,
            one.window_frames,
            cancel,
            |_| {},
            |samples| {
                window.extend_from_slice(samples);
                Ok(())
            },
        )?;
        Ok(window)
    };
    let loud = how.loudness;
    let mut made_now = 0;
    let mut measured_now = 0;
    // Brought to a loudness: every minute's measure (kept, or mixed now and its mix kept for its encode).
    let mut gain = None;
    let mut held = false;
    let mut measured = f64::NEG_INFINITY;
    // The measure a held gain was set for (`gain.json`'s, kept as it is).
    let mut held_at = f64::NAN;
    let mut peak = 0.0_f64;
    let last_file = blocks.join("gain.json");
    // The float mixes are local to this run (23 MB per minute). Keep the
    // measurements and finished AAC for resume, release the mixes even if
    // cancelled or the encoder fails before a successful join.
    let mut scratch = Vec::new();
    if let Some(target) = loud {
        let todo = unique(&|one| read_json::<Measured>(&one.measure_path(blocks)).is_none());
        measured_now = todo.len();
        scratch.extend(
            todo.iter()
                .map(|one| crate::util::TempFileGuard::new(one.scratch_path(blocks))),
        );
        let share = if todo.is_empty() { 0.0 } else { 0.5 };
        each_block(
            &todo,
            blocks,
            cancel,
            &mut |done| progress(done * share),
            &|one| {
                let window = mix_block(one)?;
                let found = measure(&window, one, true)?;
                write_samples(&one.scratch_path(blocks), &window)?;
                save_measurement(&one.measure_path(blocks), &found)
            },
        )?;
        if measured_now > 0 {
            progress(share);
            crate::util::check_cancel_flag(cancel)?;
        }
        let mut energies = Vec::new();
        for one in &plan {
            let found: Measured = read_json(&one.measure_path(blocks))
                .ok_or("a minute of the sound's measure went missing")?;
            energies.extend(found.energies);
            peak = peak.max(found.peak);
        }
        measured = integrated(&energies);
        let last = read_json::<LastGain>(&last_file).filter(|last| {
            last.target == target && (last.measured - measured).abs() < GAIN_HOLD_LU
        });
        held = last.is_some();
        gain = Some(
            last.as_ref()
                .map_or_else(|| normalising_gain(measured, target), |last| last.gain),
        );
        // Held, it stays the measure the gain was set for: kept as the new one, small moves one way added up (0.8 LU
        // after ten edits) and the gain never moved.
        if let Some(last) = last {
            held_at = last.measured;
        }
    }
    let from_share = if measured_now > 0 { 0.5 } else { 0.0 };
    // A fresh foreground export already has every mix on disk. For
    // Linux software AAC, settle the limiter's gain before encoding a minute
    // that a correction would throw away. Keep incremental edits and
    // hardware encoding on their existing single-trip path.
    let fresh = cfg!(target_os = "linux")
        && !how.audiotoolbox
        && !how.background
        && measured_now > 0
        && !held
        && !last_file.exists()
        && measured_now == unique(&|_| true).len();
    let mut tries = 0;
    let mut settled = false;
    let mut progress_start = from_share;
    loop {
        let can_correct = !settled
            && !held
            && tries < 2
            && gain.is_some_and(|now| {
                20.0 * peak.max(1e-9).log10() + now > f64::from(LIMIT_CEILING_DB)
            });
        let checking = fresh && can_correct;
        let progress_end = if checking {
            progress_start + 0.05
        } else {
            0.95
        };
        let todo = unique(&|one| !one.encoded_path(blocks, how, gain).exists());
        if !checking {
            made_now += todo.len();
        }
        let factor = gain.map(|gain| 10_f64.powf(gain / 20.0) as f32);
        each_block(
            &todo,
            blocks,
            cancel,
            &mut |done| progress(progress_start + done * (progress_end - progress_start)),
            &|one| {
                let mut window = mix_block(one)?;
                let path = one.encoded_path(blocks, how, gain);
                if let Some(factor) = factor {
                    for sample in &mut window {
                        *sample *= factor;
                    }
                    limit_in_place(&mut window);
                    // A settled gain was just measured with this exact limiter.
                    if !settled {
                        let found = measure(&window, one, false)?;
                        save_measurement(&path.with_extension("lim"), &found)?;
                    }
                }
                if checking {
                    return Ok(());
                }
                // The encode's own context before the block (less than the measure's).
                let before = context.min(one.from);
                let skip = (one.pre - before) * 2;
                #[cfg(test)]
                TEST_ENCODED.lock().push(path.clone());
                let aac = encode_block(
                    window.get(skip..).unwrap_or_default(),
                    before,
                    one.after,
                    one.frames,
                    how,
                )?;
                crate::util::write_cache(&path, &aac).map_err(|error| error.to_string())
            },
        )?;
        // As `render` does: the limiter's cuts take a little loudness with them; measured after it and corrected
        // (not when it never touches the mix, nor when the gain is the last sound's, corrected then).
        let (Some(target), Some(now)) = (loud, gain) else {
            break;
        };
        if !can_correct {
            break;
        }
        if checking {
            progress_start = progress_end;
        }
        tries += 1;
        let mut energies = Vec::new();
        for one in &plan {
            let found: Measured =
                read_json(&one.encoded_path(blocks, how, gain).with_extension("lim"))
                    .ok_or("a minute of the sound's limited measure went missing")?;
            energies.extend(found.energies);
        }
        let after = integrated(&energies);
        if !after.is_finite() || (target - after).abs() < 0.2 {
            if checking {
                settled = true;
                continue;
            }
            break;
        }
        gain = Some((now + (target - after)).clamp(-30.0, 40.0));
    }
    drop(scratch);
    if let (Some(target), Some(gain)) = (loud, gain) {
        let last = LastGain {
            target,
            measured: if held { held_at } else { measured },
            gain,
        };
        save_measurement(&last_file, &last)?;
        crate::log::info(
            "export",
            format!(
                "loudness {measured:.1} LUFS, true peak {:.1} dBTP: {gain:+.1} dB to {target:.1} LUFS{}",
                20.0 * peak.max(1e-9).log10(),
                if held { " (the last sound's gain)" } else { "" }
            ),
        );
    }
    // The minutes' frames end to end, put in an .m4a as they are.
    let joined = output.with_extension("adts.partial");
    let made = (|| {
        let mut file = BufWriter::with_capacity(
            1 << 20,
            std::fs::File::create(&joined).map_err(|error| error.to_string())?,
        );
        for one in &plan {
            // Each block is bounded to one minute of AAC.
            crate::util::check_cancel()?;
            file.write_all(
                &std::fs::read(one.encoded_path(blocks, how, gain))
                    .map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())?;
        }
        file.flush().map_err(|error| error.to_string())?;

        crate::util::watched_output(
            crate::util::quiet_ffmpeg()
                .args([
                    "-y",
                    // The first block's frame before its own, the encoder's delay: an edit list skips it.
                    "-itsoffset",
                    &format!("-{:.9}", LEAD_IN as f64 / RATE as f64),
                    "-f",
                    "aac",
                    "-i",
                ])
                .arg(&joined)
                .args(["-c:a", "copy", "-f", "mp4", "-movflags", "+faststart"])
                .arg(output)
                .stdin(Stdio::null()),
        )
    })();
    std::fs::remove_file(&joined).ok();
    let made = made?;
    if !made.status.success() {
        let stderr = String::from_utf8_lossy(&made.stderr);
        return Err(format!(
            "putting the sound together: {}",
            crate::util::last_line(&stderr, "ffmpeg failed")
        ));
    }
    progress(1.0);
    crate::log::info(
        "export",
        format!(
            "the sound: {} of {} minutes as before, {} made now ({} measured) in {}",
            plan.len().saturating_sub(made_now),
            plan.len(),
            made_now,
            measured_now,
            crate::log::human(began.elapsed())
        ),
    );
    // What this sound no longer has goes (another edit's, a mix kept for this run, one cut short).
    let mut kept: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    kept.insert(last_file);
    for one in &plan {
        let encoded = one.encoded_path(blocks, how, gain);
        kept.insert(encoded.with_extension("lim"));
        kept.insert(encoded);
        if loud.is_some() {
            kept.insert(one.measure_path(blocks));
        }
    }
    if let Ok(entries) = std::fs::read_dir(blocks) {
        for entry in entries.flatten() {
            if !kept.contains(&entry.path()) {
                std::fs::remove_file(entry.path()).ok();
            }
        }
    }
    Ok(())
}

/// Mixes `parts` (`total` frames) and encodes the result to `output`. With
/// `loudness`, the mix goes to `scratch` first to be measured, then is
/// encoded at the gain that reaches it.
#[allow(clippy::too_many_arguments)]
pub fn render(
    parts: &[Part],
    total: usize,
    loudness: Option<f64>,
    encoding: &Encoding,
    output: &Path,
    scratch: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(f32),
) -> Result<(), String> {
    let mut sink = open_sink(encoding, output)?;
    let Some(target) = loudness else {
        mix(parts, total, cancel, &mut progress, |window| {
            sink.write(window)
        })?;
        return sink.finish();
    };
    let mut meter =
        ebur128::EbuR128::new(2, RATE as u32, ebur128::Mode::I | ebur128::Mode::TRUE_PEAK)
            .map_err(|error| format!("loudness meter: {error}"))?;
    {
        let mut file = BufWriter::with_capacity(
            1 << 20,
            std::fs::File::create(scratch).map_err(|error| error.to_string())?,
        );
        mix(
            parts,
            total,
            cancel,
            |done| progress(done * 0.85),
            |window| {
                meter
                    .add_frames_f32(window)
                    .map_err(|error| format!("loudness meter: {error}"))?;
                file.write_all(&pcm::bytes(window))
                    .map_err(|error| error.to_string())
            },
        )?;
        file.flush().map_err(|error| error.to_string())?;
    }
    let integrated = meter
        .loudness_global()
        .map_err(|error| format!("loudness: {error}"))?;
    let peak = (0..2)
        .filter_map(|channel| meter.true_peak(channel).ok())
        .fold(0.0_f64, f64::max);
    // The gain, limited: measured once more after the limiter (its cuts take
    // a little loudness with them) and corrected, then written.
    let mut gain = normalising_gain(integrated, target);
    // With every peak under the limiter's ceiling at this gain (the true
    // peak bounds the samples) it won't touch the mix: nothing to correct.
    let untouched = 20.0 * peak.max(1e-9).log10() + gain <= f64::from(LIMIT_CEILING_DB);
    // Usually one look settles it; a mix whose peaks the limiter works hard
    // gets a second.
    for _ in 0..if untouched { 0 } else { 2 } {
        let mut meter = ebur128::EbuR128::new(2, RATE as u32, ebur128::Mode::I)
            .map_err(|error| format!("loudness meter: {error}"))?;
        limited_pass(scratch, gain, cancel, |window| {
            meter
                .add_frames_f32(window)
                .map_err(|error| format!("loudness meter: {error}"))
        })?;
        let after = meter
            .loudness_global()
            .map_err(|error| format!("loudness: {error}"))?;
        if !after.is_finite() || (target - after).abs() < 0.2 {
            break;
        }
        gain = (gain + (target - after)).clamp(-30.0, 40.0);
    }
    let mut done = 0_usize;
    let limiter = limited_pass(scratch, gain, cancel, |window| {
        done += window.len() / 2;
        progress(0.85 + 0.15 * done as f32 / total.max(1) as f32);
        sink.write(window)
    })?;
    crate::log::info(
        "export",
        format!(
            "loudness {integrated:.1} LUFS, true peak {:.1} dBTP: {gain:+.1} dB to {target:.1} LUFS, the limiter under {LIMIT_CEILING_DB} dBFS on {:.1} s (at most {:.1} dB)",
            20.0 * peak.max(1e-9).log10(),
            limiter.limited as f64 / RATE as f64,
            20.0 * limiter.deepest.max(1e-6).log10(),
        ),
    );
    sink.finish()
}

/// The mix in `scratch` at `gain` dB through a fresh limiter, a window at a
/// time to `each`; returns the limiter (what it did).
fn limited_pass(
    scratch: &Path,
    gain: f64,
    cancel: &AtomicBool,
    mut each: impl FnMut(&[f32]) -> Result<(), String>,
) -> Result<Limiter, String> {
    let factor = 10_f64.powf(gain / 20.0) as f32;
    let mut limiter = Limiter::default();
    let mut limited = Vec::with_capacity(WINDOW * 2 + LIMIT_LOOK * 2);
    let mut file = BufReader::with_capacity(
        1 << 20,
        std::fs::File::open(scratch).map_err(|error| error.to_string())?,
    );
    let mut samples = vec![0.0; WINDOW * 2];
    loop {
        crate::util::check_cancel_flag(cancel)?;
        let count = pcm::read(&mut file, &mut samples).map_err(|error| error.to_string())? / 2 * 2;
        if count == 0 {
            break;
        }
        for sample in samples.iter_mut().take(count) {
            *sample *= factor;
        }
        limited.clear();
        limiter.process(samples.get(..count).unwrap_or_default(), &mut limited);
        each(&limited)?;
    }
    limited.clear();
    limiter.finish(&mut limited);
    each(&limited)?;
    Ok(limiter)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(start: f64, duration: f64, source_in: f64) -> AudioSegment {
        AudioSegment {
            clip: "a".into(),
            media: "m".into(),
            start,
            duration,
            source_in,
            speed: 1.0,
            volume_db: 0.0,
            volume_keys: vec![],
            fps: 30.0,
            fade_in: 0.0,
            fade_out: 0.0,
            lead: 0.0,
            cross_in: 0.0,
            cross_out: 0.0,
            mutes: vec![],
            lowered: vec![],
            channel: None,
            voice: None,
        }
    }

    /// A folder of the test's own: two tests asking for one name in the same
    /// millisecond still get two (one removing its folder took the other's).
    fn temp_dir(name: &str) -> PathBuf {
        static MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "edit-mix-{name}-{}-{}-{}",
            std::process::id(),
            crate::util::now_ms(),
            MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A stereo file whose left channel is a ramp: sample n of the file is
    /// n / 48000 / 10 (0 to 1 over 10 s), so every sample says where it came from.
    fn ramp(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        let made = crate::util::ffmpeg_command()
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg("aevalsrc='t/10|0.25':s=48000:d=10")
            .args(["-c:a", "pcm_f32le"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        path
    }

    fn mixed_with(native: bool, parts: &[Part], total: usize) -> Vec<f32> {
        let mut out = Vec::new();
        mix_with(
            Sources::new(native),
            parts,
            total,
            &AtomicBool::new(false),
            |_| {},
            |window| {
                out.extend_from_slice(window);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(out.len(), total * 2);
        out
    }

    fn mixed(parts: &[Part], total: usize) -> Vec<f32> {
        mixed_with(true, parts, total)
    }

    fn left(samples: &[f32], seconds: f64) -> f32 {
        samples[(seconds * RATE as f64).round() as usize * 2]
    }

    fn part(path: &Path, segment: AudioSegment) -> Part {
        let original = segment.duration;
        Part {
            path: path.to_owned(),
            segment,
            elapsed: 0.0,
            original,
        }
    }

    fn mixed_live(
        parts: &[Part],
        total: usize,
        cancel: &AtomicBool,
    ) -> (Result<(), String>, Vec<f32>, Vec<String>) {
        let mut out = Vec::new();
        let mut broken = Vec::new();
        let result = mix_live(
            parts,
            total,
            RATE / 4,
            cancel,
            |window| {
                out.extend_from_slice(window);
                Ok(())
            },
            |part, error| broken.push(format!("{}: {error}", part.path.display())),
        );
        (result, out, broken)
    }

    #[test]
    fn a_sound_that_wont_decode_is_silent_while_playing_and_the_rest_plays_on() {
        let dir = temp_dir("broken");
        let path = ramp(&dir, "ramp.wav");
        let gone = dir.join("gone.wav");
        // A file gone from this Mac first, then one that's here.
        let parts = [
            part(&gone, segment(0.0, 1.0, 0.0)),
            part(&path, segment(0.5, 1.0, 2.0)),
        ];
        let (result, out, broken) = mixed_live(&parts, RATE * 2, &AtomicBool::new(false));
        assert_eq!(result, Ok(()));
        assert_eq!(out.len(), RATE * 2 * 2);
        assert_eq!(broken.len(), 1, "{broken:?}");
        assert!(broken[0].contains("gone.wav"), "{broken:?}");
        // The one here is heard where it plays: source 2.5 s at 1 s.
        assert!((left(&out, 1.0) - 0.25).abs() < 2e-4, "{}", left(&out, 1.0));
        // An export still fails on it.
        let failed = mix_with(
            Sources::new(true),
            &parts,
            RATE * 2,
            &AtomicBool::new(false),
            |_| {},
            |_| Ok(()),
        );
        assert!(failed.is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_play_mixing_from_a_quiet_stream_ends_at_once_on_cancel_and_its_ffmpeg_with_it() {
        // A server that takes the connection and never answers: FFmpeg waits inside its read.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let held = std::thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            std::thread::sleep(std::time::Duration::from_secs(8));
            drop(socket);
        });
        let url = PathBuf::from(format!("http://127.0.0.1:{port}/api/cloud/preview?key=k"));
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let stop = std::sync::Arc::clone(&cancel);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(500));
            stop.store(true, Ordering::Release);
        });
        let began = Instant::now();
        let (result, _, broken) =
            mixed_live(&[part(&url, segment(0.0, 5.0, 0.0))], RATE * 5, &cancel);
        let took = began.elapsed();
        assert_eq!(result, Err("cancelled".to_owned()));
        // A cancel isn't a broken sound.
        assert!(broken.is_empty(), "{broken:?}");
        assert!(
            took < std::time::Duration::from_secs(3),
            "the mix waited {took:?} on its FFmpeg past the cancel"
        );
        held.join().unwrap();
    }

    #[test]
    fn places_each_stretch_at_its_time_with_volume_and_fades() {
        let dir = temp_dir("place");
        let path = ramp(&dir, "ramp.wav");
        // 1 s of the source from 2 s, placed at 0.5 s, 6 dB down, 0.2 s fades.
        let mut faded = segment(0.5, 1.0, 2.0);
        faded.volume_db = -6.0;
        faded.fade_in = 0.2;
        faded.fade_out = 0.2;
        let out = mixed(&[part(&path, faded)], RATE * 2);
        let volume = 10_f32.powf(-6.0 / 20.0);
        assert_eq!(left(&out, 0.25), 0.0, "silent before it");
        assert!(left(&out, 0.499).abs() < 1e-6);
        // Halfway through the fade in: source 2.1 s at half gain.
        assert!(
            (left(&out, 0.6) - 0.21 * volume * 0.5).abs() < 2e-4,
            "{}",
            left(&out, 0.6)
        );
        // Fully up in the middle: source 2.5 s.
        assert!(
            (left(&out, 1.0) - 0.25 * volume).abs() < 2e-4,
            "{}",
            left(&out, 1.0)
        );
        // The right channel (0.25) through the fade out: 0.1 s before the end, half gain.
        let right = out[(1.4 * RATE as f64) as usize * 2 + 1];
        assert!((right - 0.25 * volume * 0.5).abs() < 2e-3, "{right}");
        assert_eq!(left(&out, 1.75), 0.0, "silent after it");
        std::fs::remove_dir_all(dir).ok();
    }

    /// A cut's crossfade (edit_core::audio_segments): the sound going out
    /// plays on past the cut and the one coming in starts before it, on the
    /// equal-power curve, in place of their fades at the cut.
    #[test]
    fn a_crossfade_blends_both_sounds_across_the_cut_on_the_equal_power_curve() {
        let dir = temp_dir("crossfade");
        let path = ramp(&dir, "ramp.wav");
        // The cut at 1 s; 0.12 s either side of it.
        let mut out_going = segment(0.0, 1.12, 2.0);
        out_going.fade_out = 0.2;
        out_going.cross_out = 0.24;
        let mut in_coming = segment(0.88, 1.12, 5.88);
        in_coming.fade_in = 0.2;
        in_coming.lead = 0.12;
        in_coming.cross_in = 0.24;
        let out = mixed(&[part(&path, out_going), part(&path, in_coming)], RATE * 3);
        let right = |seconds: f64| out[(seconds * RATE as f64).round() as usize * 2 + 1];
        // Each side of the crossfade, one sound at full level (the fades at the cut aren't applied).
        assert!((right(0.8) - 0.25).abs() < 2e-4, "{}", right(0.8));
        assert!((right(1.2) - 0.25).abs() < 2e-4, "{}", right(1.2));
        for at in [0.94, 1.0, 1.06] {
            let x = (at - 0.88) / 0.24;
            let gains = edit_core::crossfade_gain(1.0 - x) + edit_core::crossfade_gain(x);
            assert!(
                (right(at) - 0.25 * gains as f32).abs() < 1e-3,
                "{at}: {}",
                right(at)
            );
        }
        // The incoming sound's source runs from its lead: 0.12 s before the cut it plays 5.88 s.
        let left_in = |seconds: f64| out[(seconds * RATE as f64).round() as usize * 2];
        let x = (1.1 - 0.88) / 0.24;
        let expected =
            0.31 * edit_core::crossfade_gain(1.0 - x) + 0.61 * edit_core::crossfade_gain(x);
        assert!(
            (left_in(1.1) - expected as f32).abs() < 2e-3,
            "{}",
            left_in(1.1)
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn one_side_plays_in_both_ears() {
        let dir = temp_dir("side");
        let path = ramp(&dir, "ramp.wav");
        for native in [true, false] {
            let mut left_only = segment(0.0, 1.0, 5.0);
            left_only.channel = Some(SoundChannel::Left);
            let out = mixed_with(native, &[part(&path, left_only)], RATE);
            let at = (0.5 * RATE as f64) as usize * 2;
            assert!((out[at] - 0.55).abs() < 2e-4, "{native}: {}", out[at]);
            assert!(
                (out[at + 1] - out[at]).abs() < 1e-6,
                "{native}: the right ear hears the left"
            );
            let mut right_only = segment(0.0, 1.0, 5.0);
            right_only.channel = Some(SoundChannel::Right);
            let out = mixed_with(native, &[part(&path, right_only)], RATE);
            assert!((out[at] - 0.25).abs() < 1e-4, "{native}: {}", out[at]);
            assert!((out[at + 1] - 0.25).abs() < 1e-4, "{native}");
            // Stereo, chosen: each ear its own side, as with no channel.
            let mut stereo = segment(0.0, 1.0, 5.0);
            stereo.channel = Some(SoundChannel::Stereo);
            let out = mixed_with(native, &[part(&path, stereo)], RATE);
            assert!((out[at] - 0.55).abs() < 2e-4, "{native}: {}", out[at]);
            assert!(
                (out[at + 1] - 0.25).abs() < 1e-4,
                "{native}: {}",
                out[at + 1]
            );
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn volume_keyframes_shape_the_mix_as_the_preview_hears_them() {
        let dir = temp_dir("keys");
        let path = ramp(&dir, "ramp.wav");
        let key = |frame: f32, value: f32| edit_core::Keyframe {
            frame,
            value,
            ease: edit_core::Ease::Linear,
            handle_in: None,
            handle_out: None,
        };
        // 2 s of the source from 1 s at 0.5 s on the timeline, -20 dB rising
        // to 0 dB over its first second (30 frames), then held.
        let mut keyed = segment(0.5, 2.0, 1.0);
        keyed.volume_db = -40.0;
        keyed.volume_keys = vec![key(0.0, -20.0), key(30.0, 0.0)];
        // Cut to a span starting 0.25 s in: the keys stay on the clip's clock.
        let cut = parts(&[keyed.clone()], |_| Some(path.clone()), 0.75, 2.0);
        for native in [true, false] {
            let out = mixed_with(native, &cut, RATE * 2);
            for clip_time in [0.3, 0.5, 0.51, 0.9, 1.5] {
                let source = (1.0 + clip_time) / 10.0;
                let expected = source as f32 * keyed.volume_at(clip_time);
                let got = left(&out, clip_time - 0.25);
                assert!(
                    (got - expected).abs() < 2e-4,
                    "native {native}, {clip_time} s into the clip: {got} vs {expected}"
                );
            }
            // Halfway up: -10 dB, not the static -40.
            let got = left(&out, 0.25);
            assert!((got - 0.15 * 10_f32.powf(-0.5)).abs() < 2e-4, "{got}");
        }
        std::fs::remove_dir_all(dir).ok();
    }

    fn mix_result(
        native: bool,
        parts: &[Part],
        total: usize,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        mix_with(
            Sources::new(native),
            parts,
            total,
            cancel,
            |_| {},
            |_| Ok(()),
        )
    }

    /// A missing or broken file fails the mix: it never becomes silence in an
    /// export that looks fine.
    #[test]
    fn a_sound_that_cannot_be_decoded_fails_the_mix() {
        let dir = temp_dir("broken");
        let broken = dir.join("broken.wav");
        std::fs::write(&broken, b"not a wav file at all").unwrap();
        for path in [dir.join("missing.wav"), broken] {
            for native in [true, false] {
                let error = mix_result(
                    native,
                    &[part(&path, segment(0.0, 1.0, 0.0))],
                    RATE,
                    &AtomicBool::new(false),
                )
                .unwrap_err();
                assert!(
                    error.contains("could not decode the sound"),
                    "{native} {}: {error}",
                    path.display()
                );
            }
        }
        // A clip running past its file's end is still silence after it.
        let short = ramp(&dir, "ramp.wav");
        let out = mixed_with(false, &[part(&short, segment(0.0, 2.0, 9.5))], RATE * 2);
        assert!((left(&out, 0.25) - 0.975).abs() < 1e-3);
        assert_eq!(left(&out, 1.5), 0.0);
        std::fs::remove_dir_all(dir).ok();
    }

    /// A decoder that never answers (here FFmpeg waits on a pipe nobody
    /// writes to) is killed by the cancel instead of holding the export.
    #[test]
    fn cancel_stops_a_decoder_that_hangs() {
        let dir = temp_dir("hang");
        let fifo = dir.join("never.wav");
        assert!(Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(300));
                cancel.store(true, Ordering::Release);
            });
            crate::util::killed_on_cancel(&cancel, || {
                mix_result(false, &[part(&fifo, segment(0.0, 1.0, 0.0))], RATE, &cancel)
            })
        });
        assert_eq!(result, Err("cancelled".to_owned()));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        std::fs::remove_dir_all(dir).ok();
    }

    /// A FLAC is sought on the sample, with or without a seek table. Its
    /// left channel is time / 300, so a wrong byte-estimated seek is heard at once.
    #[test]
    fn flac_seeks_are_sample_accurate() {
        let dir = temp_dir("flac-seek");
        let plain = dir.join("plain.flac");
        // Several minutes, as a music-removed file is; mostly a straight ramp
        // rather than silence only so every sample names its time.
        let made = crate::util::ffmpeg_command()
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("aevalsrc='t/300|0':s=44100:d=250")
            .args(["-c:a", "flac"])
            .arg(&plain)
            .status()
            .unwrap();
        assert!(made.success());
        assert!(!native_seeks_sample_accurately(&plain));
        let mut files = vec![plain];
        // ffmpeg writes no seek table; where metaflac is here, check the indexed
        // file too. The unindexed one is the case remove_music makes.
        let indexed = dir.join("indexed.flac");
        if std::fs::copy(files[0].as_path(), &indexed).is_ok()
            && Command::new("metaflac")
                .arg("--add-seekpoint=10s")
                .arg(&indexed)
                .status()
                .is_ok_and(|status| status.success())
        {
            files.push(indexed);
        }
        for path in files {
            for native in [true, false] {
                let out = mixed_with(native, &[part(&path, segment(0.0, 0.5, 210.31))], RATE / 2);
                for (at, source) in [(0.1, 210.41), (0.25, 210.56), (0.49, 210.80)] {
                    let expected = (source / 300.0) as f32;
                    let got = left(&out, at);
                    assert!(
                        (got - expected).abs() < 1e-3,
                        "{} native {native} at {at}: {got}, expected {expected}",
                        path.display()
                    );
                }
            }
        }
        std::fs::remove_dir_all(dir).ok();
    }

    /// FFmpeg drops the first packet after a seek in an MP3 kept in a .mov, as cloud sounds are for an export:
    /// what followed was heard that much early, from every kept minute that began inside a narration.
    #[test]
    fn a_packet_dropped_after_a_seek_does_not_move_the_sound() {
        let dir = temp_dir("mov-seek");
        let (mp3, mov) = (dir.join("voice.mp3"), dir.join("voice.mp3.mov"));
        let run = |args: &[&str], out: &Path| {
            let made = crate::util::ffmpeg_command()
                .args(["-v", "error", "-y"])
                .args(args)
                .arg(out)
                .status()
                .unwrap();
            assert!(made.success());
        };
        // Noise, so only one offset fits.
        run(
            &[
                "-f",
                "lavfi",
                "-i",
                "anoisesrc=r=44100:a=0.3:c=pink:seed=5:d=12",
                "-c:a",
                "libmp3lame",
                "-b:a",
                "128k",
            ],
            &mp3,
        );
        run(&["-i", mp3.to_str().unwrap(), "-c", "copy"], &mov);
        let whole = mixed_with(false, &[part(&mov, segment(0.0, 11.0, 0.0))], RATE * 11);
        for at in [0.1, 2.2, 4.7107, 6.9533, 8.05] {
            let some = mixed_with(false, &[part(&mov, segment(0.0, 1.0, at))], RATE);
            let from = (at * RATE as f64).round() as usize * 2;
            let found = crate::find_sound::find(&whole[from..from + RATE * 2], &some, 1.0);
            let crate::find_sound::Placed::There { late, .. } = found else {
                panic!("{at}: {found:?}");
            };
            assert!(late.abs() <= 1, "{at} s in, it's {late} frames out");
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn overlapping_sounds_add_up() {
        let dir = temp_dir("overlap");
        let path = ramp(&dir, "ramp.wav");
        let out = mixed(
            &[
                part(&path, segment(0.0, 1.5, 1.0)),
                part(&path, segment(1.0, 1.0, 5.0)),
            ],
            RATE * 3,
        );
        assert!((left(&out, 0.5) - 0.15).abs() < 2e-4);
        // 1.2 s: the first at source 2.2 s plus the second at 5.2 s.
        assert!(
            (left(&out, 1.2) - (0.22 + 0.52)).abs() < 4e-4,
            "{}",
            left(&out, 1.2)
        );
        assert!((out[(1.2 * RATE as f64) as usize * 2 + 1] - 0.5).abs() < 1e-3);
        assert!((left(&out, 1.8) - 0.58).abs() < 2e-4);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn mutes_silence_the_source_with_cosine_ramps() {
        let dir = temp_dir("mute");
        let path = ramp(&dir, "ramp.wav");
        // The clip plays the source from 1 s; the mute is 2.0–2.5 s of the source.
        let mut muted = segment(0.0, 2.5, 1.0);
        muted.mutes = vec![
            Mute { from: 2.0, to: 2.5 },
            Mute {
                from: 30.0,
                to: 31.0,
            },
        ];
        let out = mixed(&[part(&path, muted.clone())], RATE * 3);
        for seconds in [1.0, 1.2, 1.49] {
            assert!(
                left(&out, seconds).abs() < 1e-6,
                "silent inside at {seconds}"
            );
        }
        assert!((left(&out, 0.5) - 0.15).abs() < 2e-4, "untouched before");
        assert!((left(&out, 1.6) - 0.26).abs() < 2e-4, "untouched after");
        // Each sample as edit_core's ramp has it.
        for seconds in [0.985, 0.994, 1.503, 1.506, 1.511] {
            let source = 1.0 + seconds;
            let expected = source / 10.0 * edit_core::mute_gain(&muted.mutes, source);
            assert!(
                (f64::from(left(&out, seconds)) - expected).abs() < 2e-4,
                "{seconds}: {} vs {expected}",
                left(&out, seconds)
            );
        }
        std::fs::remove_dir_all(dir).ok();
    }

    /// A lowered stretch is the same quieter sound at normal speed (Rust's
    /// ramps) and at another (FFmpeg's, before the tempo change).
    #[test]
    fn lowered_stretches_play_quieter_at_any_speed() {
        let dir = temp_dir("lowered");
        let path = ramp(&dir, "ramp.wav");
        let mut quiet = segment(0.0, 2.5, 1.0);
        quiet.lowered = vec![Lowered {
            from: 2.0,
            to: 2.5,
            db: -20.0,
        }];
        let out = mixed(&[part(&path, quiet.clone())], RATE * 3);
        assert!((left(&out, 1.2) - 0.022).abs() < 2e-4);
        assert!((left(&out, 0.5) - 0.15).abs() < 2e-4, "untouched before");
        assert!((left(&out, 1.7) - 0.27).abs() < 2e-4, "untouched after");
        for seconds in [0.99, 0.995, 1.51, 1.53, 1.555] {
            let source = 1.0 + seconds;
            let expected = source / 10.0 * edit_core::lowered_gain(&quiet.lowered, source);
            let heard = f64::from(left(&out, seconds));
            assert!(
                (heard - expected).abs() < 2e-4,
                "{seconds}: {heard} vs {expected}"
            );
        }
        quiet.speed = 2.0;
        quiet.duration = 1.0;
        let fast = mixed(&[part(&path, quiet)], RATE * 2);
        assert!(
            (left(&fast, 0.6) - 0.022).abs() < 0.004,
            "{}",
            left(&fast, 0.6)
        );
        assert!(
            (left(&fast, 0.25) - 0.15).abs() < 0.01,
            "{}",
            left(&fast, 0.25)
        );
        std::fs::remove_dir_all(dir).ok();
    }

    /// The FFmpeg path (other speeds, other formats) applies the mutes before
    /// the tempo change, on the source's clock, then the mix does the rest.
    #[test]
    fn other_speeds_go_through_ffmpeg_tempo() {
        let dir = temp_dir("speed");
        let path = ramp(&dir, "ramp.wav");
        let mut fast = segment(0.0, 1.0, 2.0);
        fast.speed = 2.0;
        fast.volume_db = -6.0;
        let out = mixed(&[part(&path, fast)], RATE * 2);
        let volume = 10_f32.powf(-6.0 / 20.0);
        // 1 s on the timeline plays 2 s of the source (2.0 → 4.0) at double speed.
        for (seconds, source) in [(0.25, 2.5), (0.5, 3.0), (0.75, 3.5)] {
            let value = left(&out, seconds);
            assert!(
                (value - source / 10.0 * volume).abs() < 0.01,
                "{seconds}: {value}"
            );
        }
        assert!(left(&out, 1.2).abs() < 1e-6, "ends with the clip");
        std::fs::remove_dir_all(dir).ok();
    }

    /// A polished voice (#32) changes the sound, and a span starting partway
    /// into it (a play from the playhead, a kept block) sounds as the whole does there.
    #[test]
    fn a_polished_voice_sounds_the_same_from_anywhere_in_it() {
        let dir = temp_dir("polish");
        let path = dir.join("voice.wav");
        // A buzz with harmonics, in syllables.
        let made = crate::util::ffmpeg_command()
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg(
                "aevalsrc='(0.2*sin(2*PI*140*t)+0.1*sin(2*PI*280*t)+0.05*sin(2*PI*4200*t)+0.04*sin(2*PI*9800*t))*lt(mod(t,0.25),0.18)':s=48000:d=10",
            )
            .args(["-c:a", "pcm_f32le"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        let mut plain = segment(0.0, 9.0, 0.5);
        let plain_out = mixed_with(false, &[part(&path, plain.clone())], RATE * 9);
        plain.voice = Some(edit_core::VoicePolish::Crisp);
        let whole = mixed_with(false, &[part(&path, plain.clone())], RATE * 9);
        let differs = whole
            .iter()
            .zip(&plain_out)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        assert!(differs > 0.01, "the polish changed nothing: {differs}");
        // 5–7 s of the timeline on its own.
        let cut = parts(&[plain], |_| Some(path.clone()), 5.0, 2.0);
        let span = mixed_with(false, &cut, RATE * 2);
        let from = RATE * 5 * 2;
        let worst = span
            .iter()
            .zip(&whole[from..])
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        let at = span
            .iter()
            .zip(&whole[from..])
            .position(|(a, b)| (a - b).abs() >= worst)
            .unwrap();
        assert!(
            worst < 0.002,
            "from the middle: worst difference {worst} at {at}"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    /// A span that starts inside a clip keeps a fade already under way.
    #[test]
    fn a_partial_export_preserves_a_fade_already_in_progress() {
        let dir = temp_dir("partial");
        let path = dir.join("flat.wav");
        let made = crate::util::ffmpeg_command()
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg("aevalsrc=0.5|0.5:s=48000:d=5")
            .args(["-c:a", "pcm_f32le"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        let mut whole = segment(0.0, 4.0, 0.0);
        whole.fade_in = 2.0;
        whole.fade_out = 1.0;
        // The span is 1.0–1.5 s of the timeline.
        let cut = parts(&[whole], |_| Some(path.clone()), 1.0, 0.5);
        assert_eq!(cut.len(), 1);
        let out = mixed(&cut, RATE / 2);
        assert!(
            (out[0] - 0.25).abs() < 0.001,
            "mid-fade starts at its gain: {}",
            out[0]
        );
        assert!((out[out.len() - 2] - 0.375).abs() < 0.001);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn the_ffmpeg_chain_mutes_like_the_mix() {
        // Normal speed applies mutes in Rust; tempo changes keep them before
        // atempo. Both decoder paths agree on the source offset and ramps.
        let mut muted = segment(0.0, 2.5, 1.0);
        muted.mutes = vec![
            Mute { from: 2.0, to: 2.5 },
            Mute {
                from: 30.0,
                to: 31.0,
            },
        ];
        let chain = decode_chain(&muted, 0.25);
        assert_eq!(chain.matches("cos(").count(), 0, "{chain}");
        let mut sped = muted.clone();
        sped.speed = 2.0;
        let chain = decode_chain(&sped, 0.25);
        assert_eq!(chain.matches("cos(").count(), 2, "{chain}");
        let dir = temp_dir("chain");
        let path = ramp(&dir, "ramp.wav");
        let ffmpeg = mixed_with(false, &[part(&path, muted.clone())], RATE * 3);
        let native = mixed_with(true, &[part(&path, muted)], RATE * 3);
        let worst = ffmpeg
            .iter()
            .zip(&native)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        assert!(worst < 1e-3, "FFmpeg and native paths agree: {worst}");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn normalising_reaches_the_target_and_the_limiter_holds_peaks() {
        assert!((normalising_gain(-24.0, -14.0) - 10.0).abs() < 1e-9);
        assert!((normalising_gain(-8.0, -14.0) - -6.0).abs() < 1e-9);
        assert_eq!(normalising_gain(f64::NEG_INFINITY, -14.0), 0.0);
        // Quiet sound with one full-scale spike: the spike comes down under
        // the ceiling, the rest passes untouched, nothing is lost or added.
        let mut input = vec![0.1_f32; RATE];
        for sample in input.iter_mut().skip(20_000).take(200) {
            *sample = 1.4;
        }
        let mut out = Vec::new();
        let mut limiter = Limiter::default();
        limiter.process(&input, &mut out);
        limiter.finish(&mut out);
        assert_eq!(out.len(), input.len());
        let ceiling = 10_f32.powf(LIMIT_CEILING_DB / 20.0);
        assert!(out.iter().all(|sample| sample.abs() <= ceiling + 1e-6));
        assert!((out[2_000] - 0.1).abs() < 1e-6);
        assert!((out[RATE - 2] - 0.1).abs() < 0.01);
    }

    #[test]
    fn renders_normalised_sound_to_the_target() {
        let dir = temp_dir("loudness");
        let path = dir.join("tone.wav");
        let made = crate::util::ffmpeg_command()
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg("sine=frequency=1000:sample_rate=48000:duration=6")
            .args(["-af", "volume=-20dB", "-ac", "2"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        // One full-scale hit in it, as a boom on a transition: it must not
        // hold the rest under the target (the limiter takes it).
        let hit = dir.join("hit.wav");
        let made = crate::util::ffmpeg_command()
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg("sine=frequency=200:sample_rate=48000:duration=0.08")
            // lavfi's sine is 1/8 of full scale: this is 20 dB over the tone.
            .args(["-af", "volume=0dB", "-ac", "2"])
            .arg(&hit)
            .status()
            .unwrap();
        assert!(made.success());
        // PCM through FFmpeg, and AAC through AudioToolbox where it's there.
        let pcm = ["-c:a".to_owned(), "pcm_f32le".to_owned()];
        let aac = ["-c:a".to_owned(), "aac".to_owned()];
        for (name, encoding) in [
            (
                "out.wav",
                Encoding {
                    codec: &pcm,
                    aac: None,
                },
            ),
            (
                "out.m4a",
                Encoding {
                    codec: &aac,
                    aac: Some(256_000),
                },
            ),
        ] {
            let output = dir.join(name);
            render(
                &[
                    part(&path, segment(0.0, 6.0, 0.0)),
                    part(&hit, segment(3.0, 0.08, 0.0)),
                ],
                RATE * 6,
                Some(-14.0),
                &encoding,
                &output,
                &dir.join("scratch.f32"),
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
            let measured = crate::util::ffmpeg_command()
                .args(["-hide_banner", "-nostats", "-i"])
                .arg(&output)
                .args(["-af", "ebur128=peak=true", "-f", "null", "-"])
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&measured.stderr);
            let summary = text.rsplit("Summary:").next().unwrap();
            let value = |key: &str| -> f64 {
                let line = summary
                    .lines()
                    .find(|line| line.trim_start().starts_with(key))
                    .unwrap();
                line.split_whitespace().nth(1).unwrap().parse().unwrap()
            };
            let integrated = value("I:");
            let peak = value("Peak:");
            assert!(
                (integrated - -14.0).abs() < 0.3,
                "{name}: {integrated} LUFS\n{summary}"
            );
            // Under -1 dBTP, with a little room for the encoder.
            assert!(peak <= -0.8, "{name}: {peak} dBTP");
            // As decoded (the encoder's priming trimmed by the file's edit list).
            let decoded = crate::util::ffmpeg_command()
                .args(["-v", "error", "-i"])
                .arg(&output)
                .args(["-f", "f32le", "-ac", "2", "-"])
                .output()
                .unwrap();
            let frames = decoded.stdout.len() / 8;
            assert!(frames.abs_diff(RATE * 6) < 1100, "{name}: {frames} frames");
        }
        std::fs::remove_dir_all(dir).ok();
    }

    /// A kept sound starts at its first sample (Nov 30: the first block's
    /// frame before its own was dropped, so its first 1024 samples decoded
    /// silent): its first 20 ms are the mix's, not shifted, in FFmpeg's AAC and
    /// AudioToolbox's, and its file starts at time 0.
    #[test]
    fn a_kept_sound_starts_on_its_first_sample() {
        let dir = temp_dir("kept-start");
        let tone = dir.join("tone.wav");
        assert!(crate::util::ffmpeg_command()
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg("sine=frequency=440:sample_rate=48000:duration=3")
            .args(["-ac", "2", "-c:a", "pcm_f32le"])
            .arg(&tone)
            .status()
            .unwrap()
            .success());
        let parts = vec![part(&tone, segment(0.0, 2.0, 0.0))];
        let total = RATE * 2;
        let ideal = mixed_with(true, &parts, total);
        let codecs: &[bool] = if has_audiotoolbox() {
            &[false, true]
        } else {
            &[false]
        };
        for &audiotoolbox in codecs {
            for loudness in [None, Some(-16.0)] {
                let how = Kept {
                    bitrate: 192_000,
                    loudness,
                    audiotoolbox,
                    background: false,
                };
                let kept = dir.join(format!("start-{audiotoolbox}-{}.m4a", loudness.is_some()));
                let blocks = dir.join(format!("blocks-{audiotoolbox}-{}", loudness.is_some()));
                render_kept_in(
                    45 * AAC_FRAME,
                    &parts,
                    total,
                    &how,
                    &kept,
                    &blocks,
                    &AtomicBool::new(false),
                    |_| {},
                )
                .unwrap();
                let out = crate::util::ffmpeg_command()
                    .args(["-v", "error", "-i"])
                    .arg(&kept)
                    .args(["-f", "f32le", "-ac", "2", "-"])
                    .output()
                    .unwrap();
                let heard = pcm::samples(&out.stdout).into_owned();
                assert!(
                    heard.len() / 2 >= total,
                    "{audiotoolbox}: {} frames",
                    heard.len() / 2
                );
                let span = RATE / 50 * 2;
                let rms = |samples: &[f32]| {
                    (samples.iter().map(|x| x * x).sum::<f32>() / samples.len() as f32).sqrt()
                };
                // Brought to a loudness, the mix is that much louder: held against its own level.
                let scale = rms(&heard[span..span * 10]) / rms(&ideal[span..span * 10]);
                let error: Vec<f32> = heard[..span]
                    .iter()
                    .zip(&ideal[..span])
                    .map(|(a, b)| a - b * scale)
                    .collect();
                assert!(
                    rms(&heard[..span]) > 0.5 * rms(&ideal[..span]) * scale,
                    "{audiotoolbox} {loudness:?}: the first 20 ms are silent"
                );
                assert!(
                    rms(&error) < 0.15 * rms(&ideal[..span]) * scale,
                    "{audiotoolbox} {loudness:?}: the first 20 ms are off by {}",
                    rms(&error)
                );
                let start = crate::util::ffprobe_command()
                    .args([
                        "-v",
                        "error",
                        "-select_streams",
                        "a:0",
                        "-show_entries",
                        "stream=start_time",
                        "-of",
                        "csv=p=0",
                    ])
                    .arg(&kept)
                    .output()
                    .unwrap();
                assert_eq!(String::from_utf8_lossy(&start.stdout).trim(), "0.000000");
            }
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_quiet_block_keeps_every_sample_and_its_exact_gating_energies() {
        let ceiling = Limiter::default().ceiling;
        let mut window: Vec<f32> = (0..RATE * 3)
            .map(|i| ceiling * (i as f32 * 0.027).sin())
            .collect();
        window[0] = ceiling;
        window[1] = -ceiling;
        let mut limiter = Limiter::default();
        let mut expected = Vec::new();
        limiter.process(&window, &mut expected);
        limiter.finish(&mut expected);
        limit_in_place(&mut window);
        assert_eq!(window, expected);
        let block = Block {
            from: BLOCK_FRAMES,
            pre: LOUD_BEFORE,
            after: CONTEXT,
            frames: window.len() / 2 - LOUD_BEFORE - CONTEXT,
            window_frames: window.len() / 2,
            window: Vec::new(),
            key: String::new(),
        };
        let first = measure(&window, &block, true).unwrap();
        let limited = measure(&window, &block, false).unwrap();
        assert!(first.peak > 0. && limited.peak == 0.);
        assert!(!first.energies.is_empty());
        assert_eq!(first.energies, limited.energies);
    }

    /// A minute limited in its own place is what the limiter makes of it into a new one.
    #[test]
    fn a_window_limited_in_place_is_the_limiters_output() {
        let window: Vec<f32> = (0..RATE * 5)
            .map(|index| (index as f32 * 0.031).sin() * (1.0 + (index % 7919) as f32 / 2000.0))
            .collect();
        let mut limiter = Limiter::default();
        let mut expected = Vec::new();
        limiter.process(&window, &mut expected);
        limiter.finish(&mut expected);
        let mut limited = window.clone();
        limit_in_place(&mut limited);
        assert_eq!(limited, expected);
    }

    /// An export's sound brought to a loudness a minute at a time (Nov 30): the
    /// minutes' measures are the whole mix's, the result is the whole `render`'s
    /// (the same gain and limiter), and a change too small to move the loudness
    /// keeps the gain, so only the minutes it's heard in are encoded again.
    #[test]
    fn a_kept_sound_brought_to_a_loudness_is_the_whole_mixs_and_keeps_its_gain() {
        let dir = temp_dir("kept-loud");
        let tone = dir.join("tone.wav");
        assert!(crate::util::ffmpeg_command()
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg("sine=frequency=440:sample_rate=48000:duration=10")
            .args(["-ac", "2", "-c:a", "pcm_f32le"])
            .arg(&tone)
            .status()
            .unwrap()
            .success());
        let decoded = |file: &Path| -> Vec<f32> {
            let out = crate::util::ffmpeg_command()
                .args(["-v", "error", "-i"])
                .arg(file)
                .args(["-f", "f32le", "-ac", "2", "-"])
                .output()
                .unwrap();
            pcm::samples(&out.stdout).into_owned()
        };
        let mut faded = segment(0.0, 4.0, 0.0);
        faded.fade_in = 1.5;
        faded.volume_db = -12.0;
        let mut quiet = segment(3.0, 5.0, 2.0);
        quiet.volume_db = -20.0;
        let parts = vec![part(&tone, faded), part(&tone, quiet.clone())];
        let total = RATE * 8;
        let block = 45 * AAC_FRAME;
        let target = -16.0;
        let how = Kept {
            bitrate: 128_000,
            loudness: Some(target),
            audiotoolbox: false,
            background: false,
        };
        let cancel = AtomicBool::new(false);
        let blocks = dir.join("blocks");
        let kept = dir.join("kept.m4a");
        render_kept_in(block, &parts, total, &how, &kept, &blocks, &cancel, |_| {}).unwrap();
        // Its minutes' measure is the whole mix's.
        let ideal = mixed_with(true, &parts, total);
        let mut whole = ebur128::EbuR128::new(2, RATE as u32, ebur128::Mode::I).unwrap();
        whole.add_frames_f32(&ideal).unwrap();
        let last: LastGain = read_json(&blocks.join("gain.json")).unwrap();
        assert!(
            (last.measured - whole.loudness_global().unwrap()).abs() < 0.05,
            "{} against {}",
            last.measured,
            whole.loudness_global().unwrap()
        );
        // As the whole sound mixed and encoded at once comes out.
        let codec: Vec<String> = ["-c:a", "aac", "-b:a", "128000"]
            .map(str::to_owned)
            .to_vec();
        let at_once = dir.join("whole.m4a");
        render(
            &parts,
            total,
            Some(target),
            &Encoding {
                codec: &codec,
                aac: None,
            },
            &at_once,
            &dir.join("scratch.f32"),
            &cancel,
            |_| {},
        )
        .unwrap();
        let (heard, reference) = (decoded(&kept), decoded(&at_once));
        let range = RATE / 10 * 2..total * 2;
        let rms = (heard[range.clone()]
            .iter()
            .zip(&reference[range])
            .map(|(x, y)| (x - y) * (x - y))
            .sum::<f32>()
            / (total * 2) as f32)
            .sqrt();
        assert!(rms < 0.01, "{rms}");
        let mut meter = ebur128::EbuR128::new(2, RATE as u32, ebur128::Mode::I).unwrap();
        meter.add_frames_f32(&heard).unwrap();
        assert!(
            (meter.loudness_global().unwrap() - target).abs() < 0.5,
            "{}",
            meter.loudness_global().unwrap()
        );
        // The last fifth of a second faded out: the loudness hardly moves, the gain is kept, and only the last
        // minute (here: block) is encoded again.
        let encodes = |blocks: &Path| -> Vec<String> {
            std::fs::read_dir(blocks)
                .unwrap()
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.ends_with(".aac"))
                .collect()
        };
        let before = encodes(&blocks);
        let mut faded_out = quiet;
        faded_out.fade_out = 0.2;
        let changed = vec![parts[0].clone(), part(&tone, faded_out)];
        render_kept_in(
            block,
            &changed,
            total,
            &how,
            &dir.join("again.m4a"),
            &blocks,
            &cancel,
            |_| {},
        )
        .unwrap();
        let again: LastGain = read_json(&blocks.join("gain.json")).unwrap();
        assert_eq!(again.gain, last.gain, "{last:?} then {again:?}");
        // Held, the gain stays set for the measure it was set for: small moves one way don't add up.
        assert_eq!(again.measured, last.measured, "{last:?} then {again:?}");
        let after = encodes(&blocks);
        assert_eq!(after.len(), before.len());
        assert_eq!(
            after.iter().filter(|name| before.contains(name)).count(),
            before.len() - 1,
            "{before:?} then {after:?}"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn cancelling_or_failing_a_normalized_mix_keeps_only_resumable_work() {
        let dir = temp_dir("kept-resume");
        let blocks = dir.join("blocks");
        let how = Kept {
            loudness: Some(-14.),
            ..Kept::plain(128_000)
        };
        let has = |ext: &str| {
            std::fs::read_dir(&blocks)
                .unwrap()
                .flatten()
                .any(|p| p.path().extension().is_some_and(|v| v == ext))
        };
        let run = |output: &Path, stop: bool| {
            let cancel = AtomicBool::new(false);
            render_kept_in(
                45 * AAC_FRAME,
                &[],
                2 * RATE,
                &how,
                output,
                &blocks,
                &cancel,
                |done| {
                    if stop && done >= 0.5 {
                        cancel.store(true, Ordering::Release);
                    }
                },
            )
        };
        let output = dir.join("sound.m4a");
        assert!(run(&output, true).is_err());
        assert!(has("loud") && !has("mix") && !output.exists());
        // The blocks are ready but the join's directory is missing.
        assert!(run(&dir.join("missing/sound.m4a"), false).is_err());
        assert!(has("aac") && !has("mix"));
        run(&output, false).unwrap();
        assert!(output.is_file() && !has("mix"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_fresh_loud_mix_compresses_only_the_final_gain() {
        let dir = temp_dir("first-gain");
        let tone = dir.join("sound.wav");
        assert!(crate::util::ffmpeg_command()
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=6",
                "-ac",
                "2",
                "-c:a",
                "pcm_f32le"
            ])
            .arg(&tone)
            .status()
            .unwrap()
            .success());
        // A quiet bed with brief loud peaks, enough to need correction.
        let mut low = segment(0.0, 4.0, 0.0);
        low.volume_db = -18.0;
        let mut parts = vec![part(&tone, low)];
        for i in 0..4 {
            let mut burst = segment(i as f64 + 0.5, 0.025, 0.0);
            burst.volume_db = 12.0;
            parts.push(part(&tone, burst));
        }
        let how = Kept {
            bitrate: 128_000,
            loudness: Some(-14.0),
            audiotoolbox: false,
            background: false,
        };
        let run = |name: &str, prior: bool| {
            let blocks = dir.join(name);
            std::fs::create_dir_all(&blocks).unwrap();
            let gain = blocks.join("gain.json");
            if prior {
                // A mismatched target forces the original incremental path
                // to compute the gain from scratch without holding it.
                let old = LastGain {
                    target: -18.0,
                    measured: -20.0,
                    gain: 2.0,
                };
                save_measurement(&gain, &old).unwrap();
            }
            let file = dir.join(format!("{name}.m4a"));
            render_kept_in(
                45 * AAC_FRAME,
                &parts,
                4 * RATE,
                &how,
                &file,
                &blocks,
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
            let encoded = TEST_ENCODED
                .lock()
                .iter()
                .filter(|path| path.starts_with(&blocks))
                .count();
            let kept = std::fs::read_dir(&blocks)
                .unwrap()
                .flatten()
                .filter(|p| p.path().extension().is_some_and(|s| s == "aac"))
                .count();
            (
                encoded,
                kept,
                read_json::<LastGain>(&gain).unwrap(),
                std::fs::read(file).unwrap(),
            )
        };
        let (before, n, old, expected) = run("prior", true);
        let (after, m, now, actual) = run("cold", false);
        assert!(before > n);
        assert_eq!(after, n);
        assert_eq!(n, m);
        assert_eq!(old, now);
        assert!(actual == expected);
        std::fs::remove_dir_all(dir).ok();
    }

    /// A Mac's kept sound is AudioToolbox's AAC (as AVAssetWriter's whole
    /// sound was): its longer delay is led into so its minutes still join
    /// frame to frame.
    #[test]
    fn a_kept_sound_in_audiotoolboxs_aac_joins_cleanly() {
        if !has_audiotoolbox() {
            return;
        }
        let dir = temp_dir("kept-at");
        let tone = dir.join("tone.wav");
        assert!(crate::util::ffmpeg_command()
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg("sine=frequency=440:sample_rate=48000:duration=6")
            .args(["-ac", "2", "-c:a", "pcm_f32le"])
            .arg(&tone)
            .status()
            .unwrap()
            .success());
        let parts = vec![part(&tone, segment(0.0, 5.0, 0.5))];
        let total = RATE * 5;
        let block = 45 * AAC_FRAME;
        let how = Kept {
            bitrate: 256_000,
            loudness: None,
            audiotoolbox: true,
            background: false,
        };
        let kept = dir.join("kept.m4a");
        render_kept_in(
            block,
            &parts,
            total,
            &how,
            &kept,
            &dir.join("blocks"),
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        let out = crate::util::ffmpeg_command()
            .args(["-v", "error", "-i"])
            .arg(&kept)
            .args(["-f", "f32le", "-ac", "2", "-"])
            .output()
            .unwrap();
        let heard = pcm::samples(&out.stdout).into_owned();
        assert!(
            heard.len() / 2 >= total && heard.len() / 2 < total + 2 * AAC_FRAME,
            "{} frames",
            heard.len() / 2
        );
        let ideal = mixed_with(true, &parts, total);
        let error = |from: usize| -> f32 {
            let span = RATE / 100;
            let range = from.saturating_sub(span / 2) * 2..(from + span / 2) * 2;
            let (a, b) = (&ideal[range.clone()], &heard[range]);
            (a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum::<f32>() / a.len() as f32).sqrt()
        };
        let joins: Vec<usize> = (1..total.div_ceil(block))
            .map(|index| index * block)
            .collect();
        let worst_join = joins.iter().map(|&at| error(at)).fold(0.0_f32, f32::max);
        let typical = joins
            .iter()
            .map(|&at| error(at - block / 2))
            .fold(0.0_f32, f32::max);
        assert!(
            worst_join < 2.0 * typical + 1e-3 && worst_join < 0.01,
            "at a join {worst_join}, elsewhere up to {typical}"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    /// The Nov 21 audit: identical minutes (silence here) shared one file, and two workers wrote one `.partial`; a
    /// worker's panic left the wait counting finished blocks going round for ever.
    #[test]
    fn a_kept_sound_makes_each_file_once_and_a_workers_panic_is_its_failure() {
        let dir = temp_dir("kept-same");
        let block = 45 * AAC_FRAME;
        let total = block * 12;
        let cancel = AtomicBool::new(false);
        let blocks = dir.join("blocks");
        render_kept_in(
            block,
            &[],
            total,
            &Kept::plain(128_000),
            &dir.join("silent.m4a"),
            &blocks,
            &cancel,
            |_| {},
        )
        .unwrap();
        let made: Vec<PathBuf> = TEST_MADE
            .lock()
            .iter()
            .filter(|path| path.starts_with(&blocks))
            .cloned()
            .collect();
        let unique: std::collections::HashSet<&PathBuf> = made.iter().collect();
        assert_eq!(made.len(), unique.len(), "{made:?}");
        assert!(made.len() < 12, "{} made", made.len());
        // A worker that panics: the mix fails and says so, it doesn't wait for ever.
        let panicking = dir.join("panics");
        *TEST_PANIC_IN.lock() = Some(panicking.clone());
        let (said, ended) = std::sync::mpsc::channel();
        let output = dir.join("panics.m4a");
        std::thread::spawn(move || {
            let cancel = AtomicBool::new(false);
            let _ = said.send(render_kept_in(
                block,
                &[],
                total,
                &Kept::plain(128_000),
                &output,
                &panicking,
                &cancel,
                |_| {},
            ));
        });
        let result = ended.recv_timeout(Duration::from_secs(20));
        *TEST_PANIC_IN.lock() = None;
        assert_eq!(
            result.expect("it ended"),
            Err("the sound's mix stopped unexpectedly".to_owned())
        );
        std::fs::remove_dir_all(dir).ok();
    }

    /// Smooth playback's kept sound plays as the mix encoded whole: its
    /// minutes, encoded apart, join without a click (no worse than AAC is
    /// anywhere else), and a change makes again only the minutes it's heard
    /// in (or at their edges).
    #[test]
    fn a_kept_sound_joins_cleanly_and_redoes_only_what_changed() {
        let dir = temp_dir("kept");
        let tone = dir.join("tone.wav");
        assert!(crate::util::ffmpeg_command()
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg("sine=frequency=440:sample_rate=48000:duration=10")
            .args(["-ac", "2", "-c:a", "pcm_f32le"])
            .arg(&tone)
            .status()
            .unwrap()
            .success());
        let decoded = |file: &Path| -> Vec<f32> {
            let out = crate::util::ffmpeg_command()
                .args(["-v", "error", "-i"])
                .arg(file)
                .args(["-f", "f32le", "-ac", "2", "-"])
                .output()
                .unwrap();
            pcm::samples(&out.stdout).into_owned()
        };
        let mut faded = segment(0.0, 4.0, 0.0);
        faded.fade_in = 1.5;
        faded.fade_out = 1.5;
        let mut quiet = segment(3.0, 5.0, 2.0);
        quiet.volume_db = -6.0;
        let parts = vec![part(&tone, faded), part(&tone, quiet.clone())];
        let total = RATE * 8;
        let ideal = mixed_with(true, &parts, total);
        let cancel = AtomicBool::new(false);
        // Blocks of a little under a second: eight joins in eight seconds.
        let block = 45 * AAC_FRAME;
        let blocks = dir.join("blocks");
        let kept = dir.join("kept.m4a");
        render_kept_in(
            block,
            &parts,
            total,
            &Kept::plain(128_000),
            &kept,
            &blocks,
            &cancel,
            |_| {},
        )
        .unwrap();
        let heard = decoded(&kept);
        assert!(
            heard.len() / 2 >= total && heard.len() / 2 < total + 2 * AAC_FRAME,
            "{} frames",
            heard.len() / 2
        );
        // Its error against the exact mix, in 10 ms stretches: at the joins no worse than between them.
        let error = |from: usize| -> f32 {
            let span = RATE / 100;
            let range = from.saturating_sub(span / 2) * 2..(from + span / 2) * 2;
            let (a, b) = (&ideal[range.clone()], &heard[range]);
            (a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum::<f32>() / a.len() as f32).sqrt()
        };
        let joins: Vec<usize> = (1..total.div_ceil(block))
            .map(|index| index * block)
            .collect();
        let between: Vec<usize> = joins
            .iter()
            .map(|join| join - block / 2)
            .filter(|at| *at > RATE / 10)
            .collect();
        let worst_join = joins.iter().map(|&at| error(at)).fold(0.0_f32, f32::max);
        let typical = between.iter().map(|&at| error(at)).fold(0.0_f32, f32::max);
        assert!(
            worst_join < 2.0 * typical + 1e-3,
            "at a join {worst_join}, elsewhere up to {typical}"
        );
        assert!(worst_join < 0.01, "at a join {worst_join}");
        let files = |extension: &str| {
            let mut names: Vec<String> = std::fs::read_dir(&blocks)
                .unwrap()
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.ends_with(extension))
                .collect();
            names.sort();
            names
        };
        let blocks_count = total.div_ceil(block);
        assert_eq!(files("").len(), blocks_count);
        let encodes = files(".aac");
        // The second clip a little quieter from 6 s: the blocks it changes are mixed again, and their
        // neighbours' encodes made again; the first blocks are as they were.
        let mut later = quiet;
        later.volume_keys = vec![];
        later.volume_db = -9.0;
        let changed = vec![parts[0].clone(), part(&tone, later)];
        let again = dir.join("again.m4a");
        render_kept_in(
            block,
            &changed,
            total,
            &Kept::plain(128_000),
            &again,
            &blocks,
            &cancel,
            |_| {},
        )
        .unwrap();
        let same = |before: &[String], now: Vec<String>| {
            before.iter().filter(|name| now.contains(name)).count()
        };
        let first_changed = (RATE * 3) / block;
        assert_eq!(same(&encodes, files(".aac")), first_changed);
        assert_eq!(files("").len(), blocks_count);
        let ideal = mixed_with(true, &changed, total);
        let heard = decoded(&again);
        let rms = |a: &[f32], b: &[f32]| {
            (a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum::<f32>() / a.len() as f32).sqrt()
        };
        let range = RATE / 10 * 2..total * 2;
        assert!(rms(&ideal[range.clone()], &heard[range]) < 0.005);
        std::fs::remove_dir_all(dir).ok();
    }
}
