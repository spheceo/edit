//! The native preview: the edit drawn
//! in Edit.app's window by the engine itself, not in the page. The page's
//! preview decoded every picture in WebCodecs workers and drew it with this
//! same renderer compiled to WebAssembly (crates/edit-wasm); here the pictures
//! come from the Mac's video decoder through the export's readers (a reader
//! just behind a frame decodes forward, anything else seeks), and the frame is
//! presented onto a Core Animation layer under the page. It draws exactly what
//! the page's engine drew: the same scene (`evaluate_seen`), the same
//! compositor, the same letterbox, black around it; the colours are the
//! export's, as its pictures are decoded as the export decodes them.
//!
//! At rest the page owns the playhead and asks for each frame. Playing, the
//! player runs on one clock, the speaker's (`mac_media::Speaker`): the edit's
//! sound is mixed here as the export mixes it (`crate::mix`, a quarter second
//! at a time into the speaker's ring), the frames the speaker has played say
//! where the playhead is, the picture follows them, and the page follows the
//! player (`position`). Short of sound the clock holds, so the picture never
//! runs ahead of the sound and sound never skips to catch up (the page's own
//! clock did, and its sound was decoded in the page from the same footage).
//!
//! Cuts are decoded ahead: the clips starting within the next seconds have a
//! reader opened and seeked to their first frame on other threads
//! (`PreviewPictures::warm`), so the cut reads on from it instead of paying a
//! 20-80 ms seek (and a 2-120 ms open) on the drawing path; a jump the page
//! knows about ahead of time (`hint`) is warmed the same way.
//! The picture worker also reads the current frame. The draw thread keeps
//! the previous picture while a reader is busy and presents the new one when
//! it arrives. Edits, seeks and resizes can supersede work in flight.
//!
//! It plays at a speed (`set_rate`, 0.25–4; Script mode's 2×): the mixer
//! still mixes the timeline as it is, each window is made shorter or longer
//! with its pitch kept on its way to the speaker (`crate::tempo`), the clock
//! is the speaker's count times the speed, and the picture is drawn a stride
//! of frames at a time (every other one at 2×). A change while playing keeps
//! playing: the sound at the speed before plays on while a second mixer gets
//! the new speed's ready, which then takes the speaker over a tenth of a
//! second ahead of what's playing (`Feed::join`), so however long a file
//! takes to open there's no silence between. How loud (`set_volume`) is the
//! speaker's own, so it's heard at once.
//!
//! The page sends the edit whole once (`set_project`) and then only what
//! changed (`apply_patch`, the page's lib/patch.ts): a drag on Cops Realize
//! sent its 2.4 MB ten times a second, 26 MB/s through the window's IPC, each
//! parsed again here (Nov 8). Every update carries the page's revision, and
//! the player answers with the one it now draws, or why it refused: a refused
//! update leaves the last one on screen, and the page has to know.
//!
//! What's streamed through Edit's server is read ahead of the picture
//! (`crate::preroll`): ten seconds from a play, the next ten once it's half
//! way through, so the decoder reads from the server's disk rather than
//! waiting on R2 at the frame that needs it. A play the page holds for its
//! footage (`hold`: its spinner) has its picture drawn, its sound mixed and
//! those seconds read meanwhile, and `position` says how far they are
//! (`ahead`, `sound`), which is what the page plays on at.

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use edit_core::{evaluate_seen, ClipContent, Layer, Project, Scene};
use edit_render::{text::BUNDLED_FONTS, wgpu, Renderer};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::Value;

use crate::mac_media::Speaker;
use crate::mix::{self, Part, RATE};
use crate::preroll::{self, picture_streamed, through_server, Preroll};
use crate::render::{
    decode_stats, heard_segments, Picture, PreviewPictures, READERS, READERS_A_FILE,
};
use crate::tempo::{self, Clock, Tempo};

/// Each call and draw said on stderr (`EDIT_PREVIEW_TRACE=1`), to see what the preview does without looking;
/// each line starts with its time (seconds since the first line), so the gaps between pictures can be read.
pub fn trace(what: impl FnOnce() -> String) {
    static ON: std::sync::OnceLock<Option<Instant>> = std::sync::OnceLock::new();
    if let Some(since) =
        ON.get_or_init(|| std::env::var_os("EDIT_PREVIEW_TRACE").map(|_| Instant::now()))
    {
        eprintln!(
            "edit preview: {:.3} {}",
            since.elapsed().as_secs_f64(),
            what()
        );
    }
}

/// One black 64×64 H.264 frame (1.5 KB), decoded once to wake the Mac's decoders (`warm_decoders`).
const WARM: &[u8] = include_bytes!("warm.mp4");

/// The first picture a process decodes waits 85–150 ms on AVFoundation and
/// VideoToolbox starting up; every reader after, of any file, size or codec
/// (H.264 proxies, hvc1 masters) on any thread, opens in ~1 ms and has its
/// first picture in ~10 ms (the M1 Air, Dec 6). The window's first frame paid
/// it: 265, 125 and 100.4 ms over three runs of the native acceptance, 130 of
/// its 137 ms in the decode. So it's paid on a thread of its own as the window
/// starts (`edit-window` main.rs), long before a project's first frame is asked
/// for. Once a process; how long it took is traced.
pub fn warm_decoders() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("edit decoders warm".to_owned())
            .spawn(|| {
                crate::util::utility_thread();
                let started = Instant::now();
                let file =
                    std::env::temp_dir().join(format!("edit-warm-{}.mp4", std::process::id()));
                let warmed = std::fs::write(&file, WARM)
                    .map_err(|error| error.to_string())
                    .and_then(|()| crate::mac_media::Reader::open(&file, 64, 64))
                    .and_then(|mut reader| {
                        let mut picture = vec![0; 64 * 64 * 4];
                        reader.frame(0.0, &mut picture, crate::render::Order::Bgra, false)
                    });
                let _ = std::fs::remove_file(&file);
                trace(|| {
                    format!(
                        "decoders warmed in {:.1} ms: {}",
                        started.elapsed().as_secs_f64() * 1000.0,
                        warmed.err().as_deref().unwrap_or("Ok")
                    )
                });
            });
    });
}

/// How far ahead of the playhead the cuts' readers are opened and seeked (seconds).
const AHEAD_SECONDS: f64 = 3.0;
/// Sound mixed ahead of the speaker, and each window handed to it (seconds).
const SOUND_AHEAD_SECONDS: f64 = 2.0;
const SOUND_WINDOW_SECONDS: f64 = 0.25;
/// The speed changed while playing: the new speed's sound joins this far
/// ahead of what the speaker is playing (frames, a tenth of a second: well
/// clear of what the output is reading).
const JOIN_AHEAD: usize = RATE / 10;
/// Sound joining fades in over this many frames (5 ms), as the sound before it fades out.
const JOIN_FRAMES: usize = 240;
/// Silence written after the sound's end (frames, a quarter second: more than
/// the most the speaker's latency is taken to be). The playhead is what the
/// speaker has played less its latency, so with nothing after the last sound
/// it stopped that much short of the end, on the frame before it, playing
/// for good: a cut played to its end never ended (Nov 10, in Script mode and
/// the editor both).
const END_SILENCE: usize = RATE / 4;
/// A frame drawn slower than this is counted as slow (two frames at 60 fps).
const SLOW_MS: f64 = 33.0;
/// Seconds of playing read ahead of the playhead (`crate::preroll`); the next
/// ones are read once the playhead is half way through them.
const READ_AHEAD_SECONDS: f64 = 10.0;
/// FFmpegs reading ahead at once: two for a held play (someone's waiting on
/// it), one while it plays (it's ahead already, and the decoder reads beside it).
const HELD_READERS: usize = 2;
const PLAYING_READERS: usize = 1;

/// Draw timings in milliseconds. `decode` and `decoders` describe work on the picture worker,
/// separately from scene evaluation, upload, compositing and presentation on the draw thread.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DrawTimes {
    pub evaluate: f64,
    pub decode: f64,
    pub upload: f64,
    pub composite: f64,
    pub present: f64,
    pub layers: usize,
    pub title: bool,
    pub decoders: decode_stats::Taken,
}

pub struct Player {
    renderer: Renderer,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    pictures: mpsc::Sender<PictureWork>,
    pending: Option<PendingPicture>,
    picture_generation: u64,
    project: Option<Arc<Project>>,
    /// The project as the page sent it (patches apply to this), and the page's revision of it.
    value: Option<Value>,
    revision: u64,
    /// What each media is decoded from: its preview file on this Mac, else a URL the server answers.
    sources: Arc<HashMap<String, PathBuf>>,
    /// What each media's sound is read from (its picture's file when the page named none).
    sounds: HashMap<String, PathBuf>,
    /// The media cache: waveforms' sound levels.
    cache: PathBuf,
    /// The frame on screen, and whether the project or size changed since.
    drawn: Option<i64>,
    /// The picture on screen stood in for the frame's own (a neighbour's, mid-drag:
    /// `crate::behind`); `sharpen` draws the exact one once the playhead rests.
    inexact: bool,
    /// The frame the playhead is on: the last one asked for or played, kept while the decoders rest.
    at: Option<i64>,
    /// The last frame drawn's timings (None when the last ask needed no drawing).
    pub last: Option<DrawTimes>,
    sound: Sound,
    playing: Option<Playing>,
    /// The frame the last decode-ahead pass ran from (None: run one).
    warmed_from: Option<i64>,
    /// The layer's size its pictures are decoded for (`shown`): the layer's own at rest, held through a play.
    decoded: (u32, u32),
    /// How playing went since the page last asked (`position`).
    report: Report,
    /// The speaker's starved count when the page last asked.
    starved_before: u64,
    /// The speaker's frames played, and since when that count hasn't moved, while playing (`watch_speaker`).
    speaker_still: Option<(u64, Instant)>,
    /// The speed it plays at (1: as the edit is) and how loud (0–1), kept until changed.
    rate: f64,
    volume: f32,
    /// A play the page holds for its footage (`hold`): the frame it plays from.
    held: Option<i64>,
    /// The seconds being read ahead (`crate::preroll`), and the ones before them, still finishing.
    reading: Option<Reading>,
    read_before: Option<Reading>,
}

type PictureSources = Arc<HashMap<String, PathBuf>>;

enum PictureWork {
    Draw(Box<PictureRequest>, mpsc::Sender<DecodedPicture>),
    Warm {
        project: Arc<Project>,
        sources: PictureSources,
        shown: (u32, u32),
        cuts: Vec<(String, f64)>,
    },
    Recycle(Vec<Picture>),
    KeepOnly(PictureSources),
    Forget,
    Clear,
}

struct PictureRequest {
    frame: i64,
    scene: Scene,
    project: Arc<Project>,
    sources: PictureSources,
    shown: (u32, u32),
    at_rest: bool,
    exact: bool,
    cache: PathBuf,
    peaks: Vec<(String, PathBuf)>,
    times: DrawTimes,
}

struct DecodedPicture {
    scene: Scene,
    pictures: Result<(Vec<Picture>, bool), String>,
    peaks: Vec<(String, Vec<u8>)>,
    times: DrawTimes,
}

struct PendingPicture {
    frame: i64,
    generation: u64,
    asked: Instant,
    ready: mpsc::Receiver<DecodedPicture>,
    next: Option<(i64, bool)>,
}

fn picture_worker(work: mpsc::Receiver<PictureWork>, wake: impl Fn()) {
    crate::util::interactive_thread();
    let mut pictures = PreviewPictures::new();
    for job in work {
        match job {
            PictureWork::Draw(request, reply) => {
                if !request.at_rest {
                    pictures.playing();
                }
                let started = Instant::now();
                decode_stats::take();
                let decoded = pictures.decode(
                    &request.project,
                    &request.scene,
                    request.shown,
                    &request.sources,
                    request.at_rest.then_some(request.frame),
                    request.exact,
                );
                let mut times = request.times;
                times.decode = elapsed_ms(started);
                times.decoders = decode_stats::take();
                let peaks = request
                    .peaks
                    .into_iter()
                    .filter_map(|(id, source)| {
                        let path = request
                            .cache
                            .join(crate::media::media_key(&source))
                            .join("peaks.bin");
                        std::fs::read(path).ok().map(|bytes| (id, bytes))
                    })
                    .collect();
                let moved = request.at_rest && decoded.is_ok();
                let sent = reply.send(DecodedPicture {
                    scene: request.scene,
                    pictures: decoded,
                    peaks,
                    times,
                });
                if sent.is_err() {
                    continue;
                }
                wake();
                if moved {
                    pictures.moved(
                        &request.project,
                        request.frame,
                        request.shown,
                        &request.sources,
                    );
                }
            }
            PictureWork::Warm {
                project,
                sources,
                shown,
                cuts,
            } => {
                for (media, time) in cuts {
                    pictures.warm(&project, &media, time, shown, &sources);
                }
            }
            PictureWork::Recycle(used) => pictures.recycle(used),
            PictureWork::KeepOnly(sources) => pictures.keep_only(&sources.values().collect()),
            PictureWork::Forget => pictures.forget(),
            PictureWork::Clear => pictures.clear(),
        }
    }
}

fn elapsed_ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

/// Timeline frames `from..end` read ahead of the picture, asked for with the
/// playhead at `asked` (None to read: nothing there is streamed).
struct Reading {
    from: i64,
    end: i64,
    asked: i64,
    preroll: Option<Preroll>,
}

/// What's playing: the clock's sound starts at the speaker's count
/// `played_at_start` (ahead of what it has played, after a change of speed:
/// the sound kept comes first), and it stops before frame `until`.
struct Playing {
    clock: Clock,
    until: i64,
    played_at_start: u64,
    /// The latest picture asked for, even if the surface couldn't show it.
    requested: Option<i64>,
}

/// A mixer thread filling the speaker from `from` seconds of the timeline at `rate`.
struct Mixer {
    from: f64,
    rate: f64,
    /// The timeline frame its sound ends at: a play can't go on past it.
    until: i64,
    cancel: Arc<AtomicBool>,
}

impl Drop for Mixer {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

/// The speaker shared with the mixer thread: a write names the mixer's
/// generation, and a flush (a seek, a stop) moves the generation on, so a
/// mixer cancelled mid-window can't write into the sound that follows.
struct Feed {
    speaker: Speaker,
    generation: AtomicU64,
    writing: Mutex<()>,
    /// Why the mixer now feeding it went silent (a file whose sound won't open), until the page is told.
    problem: Mutex<Option<String>>,
}

impl Feed {
    /// Writes `samples` (interleaved stereo) for mixer `generation`, as much as fits; None when the mixer is stale.
    fn write(&self, generation: u64, samples: &[f32]) -> Option<usize> {
        let _guard = self.writing.lock();
        if self.generation.load(Ordering::Acquire) != generation {
            return None;
        }
        Some(self.speaker.write(samples))
    }

    fn flush(&self) -> u64 {
        let _guard = self.writing.lock();
        self.speaker.flush();
        self.generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// A mixer at a new speed has `frames` of the timeline from `start`
    /// seconds ready (`joining`: the change it's for). The sound before plays
    /// on to a tenth of a second ahead of the speaker, the rest of it is
    /// dropped, and this mixer's follows from the same moment of the
    /// timeline: how many of its frames to pass over first, and its
    /// generation. Or the speaker is already past all of them (`Later`:
    /// they're passed over whole), or the change was called off.
    fn join(&self, joining: &Joining, start: f64, frames: usize, cancel: &AtomicBool) -> Joined {
        let _guard = self.writing.lock();
        if cancel.load(Ordering::Acquire) {
            return Joined::CalledOff;
        }
        let end = start + frames as f64 / RATE as f64;
        let state = self.speaker.state();
        let ahead = (state.played + JOIN_AHEAD as u64).min(state.played + state.buffered);
        if joining.timeline(ahead) >= end {
            return Joined::Later;
        }
        let boundary = self.speaker.keep(JOIN_AHEAD);
        let pass = ((joining.timeline(boundary) - start) * RATE as f64).round();
        let pass = (pass.max(0.0) as usize).min(frames);
        *joining.landed.lock() = Some(Landed {
            boundary,
            from: start + pass as f64 / RATE as f64,
        });
        Joined::Now {
            pass,
            generation: self.generation.fetch_add(1, Ordering::AcqRel) + 1,
        }
    }

    /// Seconds of sound the speaker has taken since `playing`'s started (under 0: it's still on the sound kept before it).
    fn taken(&self, playing: &Playing) -> f64 {
        (self.speaker.state().played as f64 - playing.played_at_start as f64) / RATE as f64
    }
}

/// A change of speed while playing, for the mixer that will take the
/// speaker over: the clock of the sound playing when it was asked (and the
/// speaker's count that clock starts at), and where it says it landed.
struct Joining {
    clock: Clock,
    played_at_start: u64,
    landed: Arc<Mutex<Option<Landed>>>,
}

impl Joining {
    /// The timeline's seconds of the sound at the speaker's `count`, by the clock before the change.
    fn timeline(&self, count: u64) -> f64 {
        self.clock
            .at((count as f64 - self.played_at_start as f64) / RATE as f64)
    }
}

/// Where a new speed's sound took over: the speaker's count it starts at, and the timeline's seconds there.
#[derive(Clone, Copy)]
struct Landed {
    boundary: u64,
    from: f64,
}

enum Joined {
    Now { pass: usize, generation: u64 },
    Later,
    CalledOff,
}

/// How a mixer starts: on a speaker flushed for it, or joining sound that's playing.
enum Start {
    Flushed(u64),
    Joining(Joining),
}

/// A change of speed on its way: its mixer, getting sound ready beside the one playing.
struct Change {
    mixer: Mixer,
    landed: Arc<Mutex<Option<Landed>>>,
}

/// The player's sound: the speaker, opened on the first play, and the mixer feeding it.
#[derive(Default)]
struct Sound {
    feed: Option<Arc<Feed>>,
    /// The speaker couldn't open: playing runs on a clock of its own, silent.
    refused: bool,
    mixer: Option<Mixer>,
    /// The speed was changed while playing, and the new speed's sound isn't in the speaker yet.
    change: Option<Change>,
    /// A clock with no speaker: when it started and from where.
    silent: Option<Instant>,
    /// The sound sources (a cloud copy landed, the cleaner took a file) or the edit changed while playing:
    /// the mixer plays on with what it had, and is let go at the next pause, never armed again from there.
    stale: bool,
}

/// How playing went since the page last asked: frames drawn, frames the clock
/// passed before they were drawn, slow draws, the draws' times, and the
/// speaker's output calls that ran short.
#[derive(Default, Clone)]
pub struct Report {
    pub drawn: u64,
    pub skipped: u64,
    pub slow: u64,
    pub draws: Vec<f64>,
    pub starved: u64,
    /// Playing reached its end (the edit's, or the out point) since the last ask.
    pub ended: bool,
    /// The sound went silent since the last ask, and why (a file that won't open: gone from this Mac).
    pub problem: Option<String>,
}

/// Where the player is: the playhead (a frame and a fraction), whether it's
/// playing, and why it stopped (the end, or asked to). Held (`hold`), how many
/// seconds of playing from there are read (`ahead`: `READ_AHEAD_SECONDS` once
/// all are, or all to the end); and the seconds of sound in the speaker
/// (`sound`, none without one).
pub struct Position {
    pub frame: f64,
    pub playing: bool,
    pub ended: bool,
    pub report: Report,
    pub ahead: Option<f64>,
    pub sound: Option<f64>,
}

impl Player {
    /// A player drawing into `layer`, `width`×`height` pixels.
    /// `wake` tells the window to call `finish_picture` after the worker replies.
    ///
    /// # Safety
    /// `layer` is a `CAMetalLayer` that outlives the player.
    pub unsafe fn new(
        layer: *mut c_void,
        width: u32,
        height: u32,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        // SAFETY: the caller keeps the layer alive for as long as the player.
        let surface = unsafe {
            instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(layer))
        }
        .map_err(|error| format!("the window's picture layer: {error}"))?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .map_err(|error| format!("no GPU for the preview: {error}"))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("edit preview"),
            required_limits: wgpu::Limits::default().using_resolution(adapter.limits()),
            ..Default::default()
        }))
        .map_err(|error| format!("GPU device: {error}"))?;
        let caps = surface.get_capabilities(&adapter);
        let (Some(&first), Some(&alpha_mode)) = (caps.formats.first(), caps.alpha_modes.first())
        else {
            return Err("this GPU can't draw the preview".to_owned());
        };
        // Pixels are already sRGB-encoded, so present through a non-sRGB view (as the page's canvas).
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|format| !format.is_srgb())
            .unwrap_or(first);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: width.max(1),
            height: height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 1,
            alpha_mode,
            view_formats: vec![],
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        surface.configure(&device, &config);
        let mut renderer = Renderer::new(device, queue, 1, 1);
        for (family, weight, file) in BUNDLED_FONTS {
            if let Some(bytes) = edit_render::text::bundled_font_bytes(file) {
                renderer.fonts_mut().add(family, *weight, bytes)?;
            }
        }
        Self::warm_compositor(&mut renderer, format);
        let (pictures, work) = mpsc::channel();
        std::thread::Builder::new()
            .name("edit preview pictures".to_owned())
            .spawn(move || picture_worker(work, wake))
            .map_err(|error| format!("the preview's picture worker: {error}"))?;
        Ok(Self {
            renderer,
            surface,
            config,
            pictures,
            pending: None,
            picture_generation: 0,
            project: None,
            value: None,
            revision: 0,
            sources: Arc::default(),
            sounds: HashMap::new(),
            cache: PathBuf::new(),
            drawn: None,
            inexact: false,
            at: None,
            last: None,
            sound: Sound::default(),
            playing: None,
            warmed_from: None,
            decoded: (0, 0),
            report: Report::default(),
            starved_before: 0,
            speaker_still: None,
            rate: 1.0,
            volume: 1.0,
            held: None,
            reading: None,
            read_before: None,
        })
    }

    /// Submit the video, title and presentation passes the first frames will use while the
    /// editor is loading. Metal can defer compiling them until their first submission.
    /// A private target also lets the passes run when the window has no visible drawable.
    fn warm_compositor(renderer: &mut Renderer, format: wgpu::TextureFormat) {
        let started = Instant::now();
        let clip = "preview warmup";
        renderer.upload_video(clip, 1, 1, &[0, 0, 0, 255], true);
        renderer.render(&Scene {
            width: 1,
            height: 1,
            layers: vec![
                Layer::Video {
                    clip: clip.to_owned(),
                    media: String::new(),
                    source_time: 0.0,
                    transform: Default::default(),
                    opacity: 1.0,
                    crop: Default::default(),
                    frame: None,
                    blend: edit_core::BlendMode::Normal,
                    stacked: false,
                    media_size: [1, 1],
                    masks: Vec::new(),
                },
                Layer::Text {
                    clip: clip.to_owned(),
                    text: "Aa 0123456789".to_owned(),
                    style: Default::default(),
                    transform: Default::default(),
                    animation: Default::default(),
                    local_frame: 0.0,
                    opacity: 1.0,
                    shown_glyphs: None,
                },
            ],
        });
        let target = renderer.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("edit preview warmup"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        renderer.present(
            &target.create_view(&wgpu::TextureViewDescriptor::default()),
            format,
            [0.0, 0.0, 1.0, 1.0],
            wgpu::Color::BLACK,
        );
        renderer.forget_video(clip);
        trace(|| {
            format!(
                "compositor warmed in {:.1} ms",
                started.elapsed().as_secs_f64() * 1000.0
            )
        });
    }

    /// The edit to draw (the page's JSON, as its engine takes it) at the
    /// page's `revision`, what each media is decoded from and what its sound
    /// is read from, the local excerpts of streamed ones (`crate::excerpts`:
    /// a pieced proxy's pieces on this Mac), and the media cache. Refused,
    /// the last edit stays.
    pub fn set_project(
        &mut self,
        json: &str,
        revision: u64,
        sources: HashMap<String, String>,
        sounds: HashMap<String, String>,
        excerpts: HashMap<String, Vec<crate::excerpts::Excerpt>>,
        cache: PathBuf,
    ) -> Result<u64, String> {
        let value: Value = serde_json::from_str(json).map_err(|error| error.to_string())?;
        let project = Project::deserialize(&value).map_err(|error| error.to_string())?;
        project.validate()?;
        self.set_sources(sources, sounds, excerpts, cache);
        self.take(project, value, revision);
        Ok(revision)
    }

    /// Where each media's picture and sound are read from now, without the
    /// edit (a cloud preview's whole copy came down, so it's read from here
    /// instead of the stream). Readers of files still read stay: dropping
    /// them all reopened and seeked every picture on screen and ahead, once
    /// for each copy landing (165 in the first minute of a cold Cops Realize).
    /// A sound read elsewhere now is mixed from there at the next play: one
    /// playing plays on as it was, rather than going silent while it starts again.
    pub fn set_sources(
        &mut self,
        sources: HashMap<String, String>,
        sounds: HashMap<String, String>,
        excerpts: HashMap<String, Vec<crate::excerpts::Excerpt>>,
        cache: PathBuf,
    ) {
        let sources: HashMap<String, PathBuf> = sources
            .into_iter()
            .map(|(media, path)| (media, PathBuf::from(path)))
            .collect();
        let sounds: HashMap<String, PathBuf> = sounds
            .into_iter()
            .map(|(media, path)| (media, PathBuf::from(path)))
            .collect();
        for (media, list) in excerpts {
            if let Some(object) = sources
                .get(&media)
                .and_then(|path| crate::excerpts::object_of(path))
            {
                crate::excerpts::add(&object, list);
            }
        }
        let sources_changed = sources != *self.sources;
        if sources_changed {
            self.sources = Arc::new(sources);
            let _ = self
                .pictures
                .send(PictureWork::KeepOnly(self.sources.clone()));
            // What's on screen may be from a file that's read from elsewhere now.
            self.invalidate_picture();
            self.warmed_from = None;
        }
        if sounds != self.sounds {
            if self.playing.is_none() {
                self.land(true);
                self.sound.disarm();
            } else {
                // Paused and played on in place, it went on reading the old files (silent past where one was taken).
                self.sound.stale = true;
            }
        }
        let moved = sources_changed || sounds != self.sounds;
        self.sounds = sounds;
        self.cache = cache;
        if moved {
            self.read_again();
        }
    }

    /// What changed since `base` (the page's lib/patch.ts), making `revision`.
    /// Refused when the player isn't at `base` or the patch doesn't fit: the
    /// page sends the whole edit then.
    pub fn apply_patch(&mut self, base: u64, revision: u64, patch: &str) -> Result<u64, String> {
        if self.revision != base || self.value.is_none() {
            return Err(format!(
                "the window has revision {}, not {base}",
                self.revision
            ));
        }
        let patch: Value = serde_json::from_str(patch).map_err(|error| error.to_string())?;
        // Applied in place; refused, the window has no edit to patch until the next whole one.
        let mut value = self.value.take().unwrap_or(Value::Null);
        edit_core::patch::apply(&mut value, &patch)?;
        if let Some(project) = self
            .project
            .as_mut()
            .filter(|_| edit_core::patch::only_clips(&patch))
        {
            // A drag, a trim, a title typed: the clips that changed, not the whole edit parsed again
            // (2.4 MB of Cops Realize took 22 ms a patch that way, Nov 8).
            edit_core::patch::patch_clips(Arc::make_mut(project), &patch)?;
            self.value = Some(value);
            self.revision = revision;
            self.changed();
            return Ok(revision);
        }
        let project = Project::deserialize(&value).map_err(|error| error.to_string())?;
        project.validate()?;
        self.take(project, value, revision);
        Ok(revision)
    }

    /// The revision on screen (0: none yet).
    pub fn revision(&self) -> u64 {
        self.revision
    }

    fn take(&mut self, project: Project, value: Value, revision: u64) {
        if self.project.as_ref().map(|old| &old.id) != Some(&project.id) {
            self.renderer.clear_peaks();
            let _ = self.pictures.send(PictureWork::Clear);
            self.stop();
            self.at = None;
            self.let_go_of_reads();
        }
        self.renderer
            .resize(project.settings.width, project.settings.height);
        self.project = Some(Arc::new(project));
        self.value = Some(value);
        self.revision = revision;
        self.changed();
    }

    /// The edit changed: drawn again, the cuts ahead looked at again, and a
    /// mix armed for an edit that's gone dropped (one playing plays on: the
    /// picture is the new edit's, the sound catches up at the next play, not
    /// kept armed through a pause).
    fn changed(&mut self) {
        self.stop_where_it_says();
        self.invalidate_picture();
        self.warmed_from = None;
        let _ = self.pictures.send(PictureWork::Forget);
        if self.playing.is_none() {
            self.sound.disarm();
        } else {
            self.sound.stale = true;
        }
        self.read_again();
    }

    /// The layer's size in pixels (said each time the page places it in
    /// sight). At rest with nothing on screen (a new size, a layer back in
    /// sight or back from resting) the playhead's frame is drawn now, not
    /// when the page next asks: a panel dragged or a view changed showed the
    /// old picture stretched until it did, and a page that had asked for its
    /// frame before its layer had a place never asked again (the editor
    /// opened from a script: black until Play). A layer of a pixel or two is
    /// out of sight (`out_of_sight`), and keeps the surface it had.
    pub fn resize(&mut self, width: u32, height: u32) {
        let (width, height) = (width.max(1), height.max(1));
        if (width, height) != (self.config.width, self.config.height) {
            self.config.width = width;
            self.config.height = height;
            if !self.out_of_sight() {
                self.surface.configure(self.renderer.device(), &self.config);
                self.invalidate_picture();
            }
        }
        // Playing, the pictures stay decoded at the size they were (fitted into the new one as they're drawn): each
        // layer's reader is kept by its size, so a new one opened and seeked every layer on the drawing path, and
        // full screen froze the picture for 0.6 s at each enter and leave (18 frames passed over, the M1, Nov 22).
        // The layer's own size is taken at the next frame at rest.
        self.decode_at_layer_size();
        if !self.out_of_sight() && self.playing.is_none() && self.drawn.is_none() {
            if let Some(frame) = self.at {
                let started = Instant::now();
                if let Err(error) = self.draw(frame) {
                    trace(|| describe_draw(frame, elapsed_ms(started), &Err(error), None));
                }
            }
        }
    }

    /// At rest, pictures are decoded for the layer's size from now (`decoded`): those kept, and what was read ahead,
    /// were another size's. The frame on screen is drawn again at it.
    fn decode_at_layer_size(&mut self) {
        let layer = (self.config.width, self.config.height);
        let (decoded, changed) = decoded_for(self.decoded, layer, self.playing.is_some());
        if !changed {
            return;
        }
        self.decoded = decoded;
        self.warmed_from = None;
        let _ = self.pictures.send(PictureWork::Forget);
        self.invalidate_picture();
    }

    fn invalidate_picture(&mut self) {
        self.supersede_pending();
        self.drawn = None;
        self.inexact = false;
        if let Some(playing) = &mut self.playing {
            playing.requested = None;
        }
    }

    fn supersede_pending(&mut self) {
        self.picture_generation += 1;
        if let Some(pending) = &mut self.pending {
            pending.next = None;
        }
    }

    /// The layer is a pixel or two: where the page puts it to keep a cut
    /// playing with its monitor away (Script mode's Script view). Nothing is
    /// decoded or drawn for it; the clock and the sound go on.
    fn out_of_sight(&self) -> bool {
        self.config.width <= 2 && self.config.height <= 2
    }

    /// Pictures are decoded no bigger than they're shown: the edit's size
    /// fitted into the layer, to the eighth of it above. A reader is kept by
    /// its file and size, so a size for every pixel of a dragged panel was a
    /// new decoder each, opened and seeked on the drawing path (1–2 s a frame
    /// on a script's long preview, the picture stretched meanwhile).
    fn shown(&self, project: &Project) -> (u32, u32) {
        let (width, height) = (
            project.settings.width.max(1),
            project.settings.height.max(1),
        );
        let (layer_width, layer_height) = self.decoded;
        let fit = (layer_width.max(1) as f32 / width as f32)
            .min(layer_height.max(1) as f32 / height as f32)
            .min(1.0);
        let fit = (fit * 8.0).ceil().max(1.0) / 8.0;
        (
            ((width as f32 * fit).round() as u32).max(2),
            ((height as f32 * fit).round() as u32).max(2),
        )
    }

    /// Requests `frame` unless it's on screen already. Mid-drag, a neighbour's picture may
    /// stand in for a layer's (`inexact`); asked again, it reads the exact picture.
    pub fn draw(&mut self, frame: i64) -> Result<(), String> {
        // At rest: a size the layer took during a play is decoded for now.
        self.decode_at_layer_size();
        // At rest, a frame other than the one held for: the page moved on from that play.
        if self.playing.is_none() && self.held.is_some_and(|held| held != frame) {
            self.let_go_of_reads();
        }
        let again = self.drawn == Some(frame);
        if again && !self.inexact {
            self.last = None;
            self.at = Some(frame);
            if let Some(pending) = &mut self.pending {
                pending.next = None;
            }
            return Ok(());
        }
        self.draw_as(frame, again)
    }

    /// Whether the picture on screen stood in for the frame's own (`sharpen` draws that).
    pub fn inexact(&self) -> bool {
        self.inexact
    }

    /// Requests the exact picture once the playhead has rested on a neighbour's picture.
    pub fn sharpen(&mut self) -> Option<(i64, Result<(), String>)> {
        if self.picture_pending() || self.playing.is_some() || !std::mem::take(&mut self.inexact) {
            return None;
        }
        let frame = self.drawn?;
        Some((frame, self.draw_as(frame, true)))
    }

    fn draw_as(&mut self, frame: i64, exact: bool) -> Result<(), String> {
        self.decode_at_layer_size();
        self.last = None;
        self.at = Some(frame);
        let Some(project) = &self.project else {
            return Err("no edit to draw yet".to_owned());
        };
        if self.out_of_sight() {
            // Remember which frame to draw when the layer comes back into view.
            self.drawn = Some(frame);
            return Ok(());
        }
        if let Some(pending) = &mut self.pending {
            pending.next = Some((frame, exact));
            return Ok(());
        }
        let started = Instant::now();
        let scene = evaluate_seen(project, frame);
        let peaks = scene
            .layers
            .iter()
            .filter_map(|layer| match layer {
                Layer::Waveform { sources, .. } => Some(sources),
                _ => None,
            })
            .flatten()
            .filter(|source| !self.renderer.has_peaks(&source.media))
            .filter_map(|source| {
                let media = project.media(&source.media)?;
                Some((source.media.clone(), PathBuf::from(&media.path)))
            })
            .collect();
        let times = DrawTimes {
            evaluate: elapsed_ms(started),
            title: scene
                .layers
                .iter()
                .any(|layer| matches!(layer, Layer::Text { .. })),
            ..DrawTimes::default()
        };
        let (reply, ready) = mpsc::channel();
        self.pictures
            .send(PictureWork::Draw(
                Box::new(PictureRequest {
                    frame,
                    scene,
                    project: project.clone(),
                    sources: self.sources.clone(),
                    shown: self.shown(project),
                    at_rest: self.playing.is_none(),
                    exact,
                    cache: self.cache.clone(),
                    peaks,
                    times,
                }),
                reply,
            ))
            .map_err(|_| "the preview's picture worker stopped".to_owned())?;
        self.pending = Some(PendingPicture {
            frame,
            generation: self.picture_generation,
            asked: started,
            ready,
            next: None,
        });
        Ok(())
    }

    /// Whether the picture worker still owes the window a reply (`wake` in `new`).
    pub fn picture_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Presents a ready picture. The worker never owns the surface. Superseded
    /// requests leave the last good picture in place while the current one is read.
    pub fn finish_picture(&mut self) -> Option<(i64, Result<(), String>, f64)> {
        let pending = self.pending.as_ref()?;
        let ready = match pending.ready.try_recv() {
            Ok(ready) => Ok(ready),
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("the preview's picture worker stopped".to_owned())
            }
        };
        let frame = pending.frame;
        let wait_ms = elapsed_ms(pending.asked);
        let superseded = pending.generation != self.picture_generation
            || self.at != Some(frame)
            || self.out_of_sight();
        let next = pending.next;
        self.pending = None;
        if superseded {
            if let Ok(DecodedPicture {
                pictures: Ok((used, _)),
                ..
            }) = ready
            {
                let _ = self.pictures.send(PictureWork::Recycle(used));
            }
            if let Some((at, exact)) = next.filter(|_| self.playing.is_none()) {
                let retry = self.draw_as(at, exact);
                if retry.is_err() {
                    return Some((at, retry, 0.0));
                }
            }
            return None;
        }
        let started = Instant::now();
        self.last = None;
        let previous = self.drawn;
        let draw = match ready.and_then(|ready| self.draw_picture(frame, ready)) {
            Ok(true) => Ok(()),
            Ok(false) if self.playing.is_some() => {
                trace(|| format!("picture {frame} held while the surface is occluded"));
                return None;
            }
            Ok(false) => Err("the preview's surface is occluded".to_owned()),
            Err(error) => Err(error),
        };
        let ms = elapsed_ms(started) + self.last.map_or(0.0, |times| times.evaluate);
        if let Some(times) = self.last {
            trace(|| {
                format!(
                    "picture {frame} ready in {wait_ms:.1} ms (worker decode {:.1} ms)",
                    times.decode
                )
            });
        }
        if draw.is_ok() {
            if let Some(playing) = &self.playing {
                let stride = tempo::stride(playing.clock.speed(self.heard(playing)));
                if let Some(previous) = previous {
                    self.report.skipped += tempo::missed(previous, frame, stride);
                }
                self.report.drawn += 1;
                self.report.draws.push(ms);
                if ms > SLOW_MS {
                    self.report.slow += 1;
                }
            }
        }
        Some((frame, draw, ms))
    }

    fn draw_picture(&mut self, frame: i64, ready: DecodedPicture) -> Result<bool, String> {
        let DecodedPicture {
            scene,
            pictures,
            peaks,
            mut times,
        } = ready;
        let (pictures, stood_in) = pictures?;
        times.layers = pictures.len();
        let started = Instant::now();
        for (clip, width, height, pixels) in &pictures {
            self.renderer
                .upload_video(clip, *width, *height, pixels, true);
        }
        let _ = self.pictures.send(PictureWork::Recycle(pictures));
        for (id, peaks) in peaks {
            self.renderer.set_peaks(&id, peaks);
        }
        times.upload = elapsed_ms(started);
        let started = Instant::now();
        self.renderer.render(&scene);
        times.composite = elapsed_ms(started);
        let started = Instant::now();
        if !self.present()? {
            return Ok(false);
        }
        times.present = elapsed_ms(started);
        self.drawn = Some(frame);
        self.inexact = stood_in;
        self.last = Some(times);
        Ok(true)
    }

    /// The last frame drawn, letterboxed into the layer as the page's canvas was (crates/edit-wasm `present`).
    fn present(&mut self) -> Result<bool, String> {
        let texture = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture)
            | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => texture,
            // During a Space transition, Metal cannot give the layer a drawable.
            // Keep its last picture and let the next clock frame try.
            wgpu::CurrentSurfaceTexture::Occluded => return Ok(false),
            other => {
                self.surface.configure(self.renderer.device(), &self.config);
                return Err(format!("the preview's surface: {other:?}"));
            }
        };
        let view = texture
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let (width, height) = self.renderer.size();
        let (cw, ch) = (self.config.width as f32, self.config.height as f32);
        let fit = (cw / width as f32).min(ch / height as f32);
        let w = (width as f32 * fit).round().min(cw);
        let h = (height as f32 * fit).round().min(ch);
        let viewport = [((cw - w) / 2.0).floor(), ((ch - h) / 2.0).floor(), w, h];
        self.renderer
            .present(&view, self.config.format, viewport, wgpu::Color::BLACK);
        self.renderer.queue().present(texture);
        Ok(true)
    }

    /// Lets go of the decoders and the sound (the preview is hidden); they open again on the next frame.
    pub fn rest(&mut self) {
        self.stop();
        self.let_go_of_reads();
        self.sound.disarm();
        let _ = self.pictures.send(PictureWork::Clear);
        self.invalidate_picture();
        self.warmed_from = None;
    }

    // ----------------------------------------------------------------------
    // Decoding ahead

    /// Opens and seeks readers for the cuts within the next seconds of `frame`
    /// (and at `frame` itself, for a jump told ahead), on other threads. Run
    /// once per half second of playhead, and again when the edit changes.
    pub fn warm_ahead(&mut self, frame: i64, jump: bool) {
        let Some(project) = &self.project else { return };
        if self.out_of_sight() {
            return;
        }
        let fps = project.fps();
        // Seconds of playing, not of the edit: at 2× the cuts come twice as soon.
        let reach = self.rate.max(1.0);
        if !jump
            && self
                .warmed_from
                .is_some_and(|from| frame >= from && (frame - from) as f64 <= fps / 2.0 * reach)
        {
            return;
        }
        self.warmed_from = Some(frame);
        let shown = self.shown(project);
        let hidden: std::collections::HashSet<&str> = project
            .tracks
            .iter()
            .filter(|track| track.hidden)
            .map(|track| track.id.as_str())
            .collect();
        let until = frame + (AHEAD_SECONDS * fps * reach).ceil() as i64;
        let mut cuts: Vec<i64> = project
            .clips
            .iter()
            .filter(|clip| {
                matches!(clip.content, ClipContent::Video { .. })
                    && !hidden.contains(clip.track.as_str())
                    && clip.start > frame
                    && clip.start <= until
            })
            .map(|clip| clip.start)
            .collect();
        if jump {
            cuts.push(frame);
        }
        cuts.sort_unstable();
        cuts.dedup();
        // The pool keeps a dozen readers, a few a file: so the nearest cuts first, and no more
        // (of a file, and in all) than it keeps beside the readers playing now. At 2× twice as
        // many cuts are in reach, and a farther cut's reader pushed the next cut's out: a seek on
        // the frame of the cut.
        let mut readers: HashMap<String, usize> = HashMap::new();
        let mut in_all = 0;
        if !jump {
            for layer in &evaluate_seen(project, frame).layers {
                if let Layer::Video { media, .. } = layer {
                    *readers.entry(media.clone()).or_default() += 1;
                    in_all += 1;
                }
            }
        }
        let mut warm = Vec::new();
        for cut in cuts {
            let scene = evaluate_seen(project, cut);
            for layer in &scene.layers {
                if let Layer::Video {
                    media, source_time, ..
                } = layer
                {
                    let held = readers.entry(media.clone()).or_default();
                    if *held >= READERS_A_FILE || in_all >= READERS {
                        continue;
                    }
                    *held += 1;
                    in_all += 1;
                    warm.push((media.clone(), *source_time));
                }
            }
        }
        if !warm.is_empty() {
            let _ = self.pictures.send(PictureWork::Warm {
                project: project.clone(),
                sources: self.sources.clone(),
                shown,
                cuts: warm,
            });
        }
    }

    /// The page knows where the playhead will land: its pictures are made ready now.
    pub fn hint(&mut self, frame: i64) {
        self.warm_ahead(frame, true);
    }

    // ----------------------------------------------------------------------
    // Reading ahead, and holding a play for it

    /// The page holds a play from `frame` for its footage (a spinner over the
    /// picture, kenobi, Nov 17: a play that passed over 515 frames in 23 s
    /// rather than wait): playing stops, the sound from `frame` is mixed into
    /// the speaker, the cuts after it get their readers, the seconds after it
    /// are read (`crate::preroll`), and its picture is drawn, which leaves its
    /// readers standing on it for the play. `position` says how far those
    /// reads are (`ahead`) and how much sound is in (`sound`); the page plays
    /// from `frame` once there's enough, and a frame asked for elsewhere
    /// meanwhile lets the hold go.
    pub fn hold(&mut self, frame: i64) {
        self.stop();
        let Some(project) = &self.project else {
            return;
        };
        let (fps, until) = (project.fps(), Self::until(project, frame));
        if frame < 0 || frame >= until {
            return;
        }
        let started = Instant::now();
        self.held = Some(frame);
        if self
            .reading
            .as_ref()
            .is_none_or(|reading| reading.from != frame)
        {
            self.read_before = None;
            self.reading = self.read_ahead(frame, frame, HELD_READERS);
        }
        self.arm(frame as f64 / fps);
        self.warmed_from = None;
        self.warm_ahead(frame, false);
        let drawn = self.draw(frame);
        trace(|| {
            format!(
                "held at {frame}: {} in {:.1} ms",
                drawn.as_ref().err().map_or("drawn", String::as_str),
                started.elapsed().as_secs_f64() * 1000.0
            )
        });
    }

    /// Seconds of playing from the held frame that are read (`READ_AHEAD_SECONDS`
    /// once they all are, or all to the play's end); None when nothing's held.
    fn held_ahead(&self) -> Option<f64> {
        let held = self.held?;
        let read = match &self.reading {
            Some(reading) if reading.from == held => match &reading.preroll {
                Some(preroll) if !preroll.done() => preroll.covered() / self.rate,
                _ => READ_AHEAD_SECONDS,
            },
            _ => 0.0,
        };
        Some(read.clamp(0.0, READ_AHEAD_SECONDS))
    }

    /// Seconds of sound in the speaker, mixed and not yet heard (None without a speaker).
    fn sound_ahead(&self) -> Option<f64> {
        let feed = self.sound.feed.as_ref()?;
        Some(feed.speaker.state().buffered as f64 / RATE as f64)
    }

    /// What the timeline streams through Edit's server from `frame` (the
    /// next `READ_AHEAD_SECONDS` of playing, to the play's end), read by
    /// `workers` FFmpegs (`crate::preroll`); `asked`: the playhead now. A file
    /// on this Mac, an R2 original read straight (nothing there is kept), and
    /// a long video's picture where a piece of it is cut into a file here
    /// (`picture_streamed`) aren't read.
    fn read_ahead(&self, frame: i64, asked: i64, workers: usize) -> Option<Reading> {
        let project = self.project.as_ref()?;
        let fps = project.fps();
        let until = Self::until(project, frame);
        let end =
            (frame + (READ_AHEAD_SECONDS * fps * self.rate.max(1.0)).ceil() as i64).min(until);
        if end <= frame {
            return None;
        }
        let picture = |media: &str, time: f64| {
            self.sources
                .get(media)
                .filter(|path| picture_streamed(path, time))
                .cloned()
        };
        // Excerpts are pictures only: a long video's sound streams wherever its pieces are cut.
        let sound = |media: &str| {
            self.sounds
                .get(media)
                .or_else(|| self.sources.get(media))
                .filter(|path| through_server(path))
                .cloned()
        };
        let stretches = preroll::stretches(project, frame, end, picture, sound);
        let count = stretches.len();
        let preroll = (count > 0).then(|| Preroll::start(stretches, frame, end, fps, workers));
        if count > 0 {
            trace(|| format!("reading ahead {frame}–{end}: {count} stretches"));
        }
        Some(Reading {
            from: frame,
            end,
            asked,
            preroll,
        })
    }

    /// Playing at `frame`: read ahead from it after a jump (or at the start),
    /// and the next seconds once it's half way through those being read.
    fn read_on(&mut self, frame: i64) {
        let until = self.playing.as_ref().map_or(frame, |playing| playing.until);
        match &self.reading {
            Some(reading) if frame >= reading.asked && frame < reading.end => {
                let half = reading.from + (reading.end - reading.from) / 2;
                if frame >= half && reading.end < until {
                    let next = self.read_ahead(reading.end, frame, PLAYING_READERS);
                    self.read_before = self.reading.take();
                    self.reading = next;
                }
            }
            _ => {
                self.read_before = None;
                self.reading = self.read_ahead(frame, frame, PLAYING_READERS);
            }
        }
    }

    /// The edit or where it's read from changed: what's read ahead is read
    /// again from the held frame, or from the playhead at the next frame played.
    fn read_again(&mut self) {
        self.read_before = None;
        self.reading = match self.held {
            Some(held) => self.read_ahead(held, held, HELD_READERS),
            None => None,
        };
    }

    /// No hold, and nothing read ahead (its FFmpegs stopped).
    fn let_go_of_reads(&mut self) {
        self.held = None;
        self.reading = None;
        self.read_before = None;
    }

    // ----------------------------------------------------------------------
    // Playing

    /// Where the clock stops for a play from `from` (`stops_at`).
    fn until(project: &Project, from: i64) -> i64 {
        stops_at(project.duration(), project.mark_out, from, None)
    }

    /// The edit changed while it plays: the play stops where it says now (an out point set, moved or cleared, a cut
    /// made shorter), and no later than the sound being mixed goes, as past that the clock would have nothing to run on.
    fn stop_where_it_says(&mut self) {
        let now = self.clock_frame();
        let mixed = [
            self.sound.mixer.as_ref(),
            self.sound.change.as_ref().map(|change| &change.mixer),
        ]
        .into_iter()
        .flatten()
        .map(|mixer| mixer.until)
        .min();
        let (Some(playing), Some(project)) = (self.playing.as_mut(), self.project.as_ref()) else {
            return;
        };
        let until = stops_at(
            project.duration(),
            project.mark_out,
            now,
            Some(playing.until),
        );
        let until = until.min(mixed.unwrap_or(i64::MAX));
        if until != playing.until {
            trace(|| format!("playing at {now}: stops at {until}, not {}", playing.until));
            playing.until = until;
        }
    }

    /// Plays from `frame` on the speaker's clock. The sound is mixed from
    /// there (or carries on, armed there by `settle`), the picture follows.
    pub fn play(&mut self, frame: i64) -> Result<(), String> {
        let Some(project) = &self.project else {
            return Err("no edit to play yet".to_owned());
        };
        let fps = project.fps();
        let until = Self::until(project, frame);
        if frame >= until {
            return Err("at the end".to_owned());
        }
        let from = frame as f64 / fps;
        self.stop();
        let started = Instant::now();
        // A hold from here: its reads go on as the play's (the tick reads on from them).
        self.held = None;
        if self
            .reading
            .as_ref()
            .is_none_or(|reading| frame < reading.from || frame >= reading.end)
        {
            self.read_before = None;
            self.reading = self.read_ahead(frame, frame, PLAYING_READERS);
        }
        let from = self.arm(from);
        let played_at_start = self
            .sound
            .feed
            .as_ref()
            .map_or(0, |feed| feed.speaker.state().played);
        self.supersede_pending();
        self.playing = Some(Playing {
            clock: Clock {
                from,
                rate: self.rate,
                lead: 0.0,
            },
            until,
            played_at_start,
            requested: self.drawn,
        });
        match &self.sound.feed {
            Some(feed) => feed.speaker.run(true),
            None => self.sound.silent = Some(Instant::now()),
        }
        self.warmed_from = None;
        trace(|| {
            format!(
                "play from {frame} to {until} at {}×, sound {} in {:.1} ms",
                self.rate,
                if self.sound.feed.is_some() {
                    "on the speaker"
                } else {
                    "silent (no speaker)"
                },
                started.elapsed().as_secs_f64() * 1000.0
            )
        });
        Ok(())
    }

    /// Stops playing; the frame the playhead rests on. The sound stays armed
    /// there, so playing on from it starts at once.
    pub fn pause(&mut self) -> Option<i64> {
        let at = self.playing.as_ref().map(|_| self.clock_frame());
        // What was read ahead of the play (or for a hold: the page paused it) stops being read; a hold reads its own after.
        if self.playing.is_some() || self.held.is_some() {
            self.let_go_of_reads();
        }
        if let Some(feed) = &self.sound.feed {
            feed.speaker.run(false);
        }
        // A change of speed that hasn't reached the speaker is off (the next play arms at the new speed).
        self.land(true);
        // The mix goes on from where the speaker's ring stopped (what's buffered is the sound from
        // there), which is a speaker's latency ahead of what was heard.
        if let Some(playing) = self.playing.take() {
            self.supersede_pending();
            let taken = match &self.sound.feed {
                Some(feed) => feed.taken(&playing),
                None => self.heard(&playing),
            };
            if taken < 0.0 {
                // Stopped on the sound kept from before a change of speed: what's buffered is at
                // two speeds, so the next play mixes anew.
                self.sound.disarm();
            } else if let Some(mixer) = self.sound.mixer.as_mut() {
                mixer.from = playing.clock.at(taken);
            }
        }
        if self.sound.stale {
            self.sound.disarm();
        }
        self.sound.silent = None;
        if let Some(at) = at {
            trace(|| format!("paused at {at}"));
        }
        at
    }

    fn stop(&mut self) {
        if self.playing.is_some() {
            self.pause();
        }
    }

    /// The speed it plays at: 1 as the edit is, 2 twice as fast with the
    /// sound's pitch kept (held within 0.25–4), until changed. Playing, it
    /// plays on from where it is with no stop: the sound at the speed before
    /// goes on until the new speed's is ready and joins it.
    pub fn set_rate(&mut self, rate: f64) {
        let rate = tempo::speed(rate);
        if (rate - self.rate).abs() < 1e-9 {
            return;
        }
        self.rate = rate;
        self.warmed_from = None;
        // A change before this one: landed it stands, still on its way it's off.
        self.land(true);
        let Some(playing) = self.playing.as_mut() else {
            // At rest: the sound armed is at the speed before.
            self.sound.disarm();
            trace(|| format!("speed {rate}×"));
            return;
        };
        if (playing.clock.rate - rate).abs() < 1e-9 {
            // Changed and changed back before the first reached the speaker: what's playing is right.
            return;
        }
        let (clock, played_at_start) = (playing.clock, playing.played_at_start);
        let Some(feed) = self.sound.feed.clone() else {
            // No speaker: the clock is the wall's, and goes on from here at the new speed.
            let from = clock.at(self
                .sound
                .silent
                .map_or(0.0, |since| since.elapsed().as_secs_f64()));
            self.sound.silent = Some(Instant::now());
            if let Some(playing) = self.playing.as_mut() {
                playing.clock = Clock {
                    from,
                    rate,
                    lead: 0.0,
                };
            }
            trace(|| format!("speed {rate}× while playing (no speaker), from {from:.3} s"));
            return;
        };
        // The new speed's mixer starts where the speaker is now and joins once it has sound ready.
        let landed = Arc::new(Mutex::new(None));
        let joining = Joining {
            clock,
            played_at_start,
            landed: Arc::clone(&landed),
        };
        let from = joining.timeline(feed.speaker.state().played);
        if let Some(mixer) = self.mix(feed, Start::Joining(joining), from) {
            self.sound.change = Some(Change { mixer, landed });
        }
        trace(|| format!("speed {rate}× while playing, its sound mixed from {from:.3} s"));
    }

    /// A change of speed whose sound has taken the speaker over becomes the
    /// clock: the playhead runs at the new speed from where that sound
    /// starts. `call_off`, one still on its way is stopped.
    fn land(&mut self, call_off: bool) {
        let Some(change) = &self.sound.change else {
            return;
        };
        if !call_off && change.landed.lock().is_none() {
            return;
        }
        let Some((landed, mut mixer)) = self.sound.end_change() else {
            return;
        };
        if let Some(playing) = self.playing.as_mut() {
            playing.clock = Clock {
                from: landed.from,
                rate: mixer.rate,
                // What's still coming out is at the speed before (or, changed twice within a moment, the one before that).
                lead: if landed.boundary >= playing.played_at_start {
                    playing.clock.rate
                } else {
                    playing.clock.lead
                },
            };
            playing.played_at_start = landed.boundary;
        }
        mixer.from = landed.from;
        trace(|| {
            format!(
                "speed {}× on the clock, from {:.3} s",
                mixer.rate, landed.from
            )
        });
        self.sound.mixer = Some(mixer);
    }

    /// How loud it plays, 0 (silent) to 1, from now and until changed.
    pub fn set_volume(&mut self, level: f64) {
        let level = if level.is_finite() {
            level.clamp(0.0, 1.0) as f32
        } else {
            1.0
        };
        self.volume = level;
        if let Some(feed) = &self.sound.feed {
            feed.speaker.volume(level);
        }
        trace(|| format!("volume {level}"));
    }

    /// Seconds of the clock's own sound heard (under 0: the sound before it is still coming out).
    fn heard(&self, playing: &Playing) -> f64 {
        match (&self.sound.feed, self.sound.silent) {
            // What's heard now left the ring a moment ago.
            (Some(feed), _) => feed.taken(playing) - feed.speaker.latency().clamp(0.0, 0.2),
            (None, Some(since)) => since.elapsed().as_secs_f64(),
            (None, None) => 0.0,
        }
    }

    /// The timeline position the clock says, in frames (a fraction too).
    fn clock_position(&self) -> Option<f64> {
        let (playing, project) = (self.playing.as_ref()?, self.project.as_ref()?);
        Some(playing.clock.at(self.heard(playing)) * project.fps())
    }

    fn clock_frame(&self) -> i64 {
        self.clock_position().map_or(0, |at| at.floor() as i64)
    }

    /// Playing: draws the clock's frame when it moved on, stops at the end;
    /// how long until the next frame is due (None: not playing).
    pub fn tick(&mut self) -> Option<Duration> {
        self.land(false);
        self.watch_speaker();
        let (at, until, fps, rate) = {
            let playing = self.playing.as_ref()?;
            let fps = self.project.as_ref()?.fps();
            let heard = self.heard(playing);
            (
                playing.clock.at(heard) * fps,
                playing.until,
                fps,
                playing.clock.speed(heard),
            )
        };
        let frame = at.floor() as i64;
        if frame < until {
            self.read_on(frame);
        }
        if frame >= until {
            self.pause();
            self.drawn = None;
            let _ = self.draw(until.max(1) - 1);
            self.report.ended = true;
            return None;
        }
        // Pace requests from the last attempt. A surface occluded during a full-screen
        // transition cannot present, and the worker's reply must not trigger the same frame again.
        let stride = tempo::stride(rate);
        if !self.picture_pending()
            && self
                .playing
                .as_ref()?
                .requested
                .is_none_or(|last| frame >= last + stride || frame < last)
        {
            if let Err(error) = self.draw(frame) {
                trace(|| format!("frame {frame} in 0.0 ms: Err({error:?})"));
            }
            self.playing.as_mut()?.requested = Some(frame);
            self.warm_ahead(frame, false);
        }
        // Until the next picture's frame begins (a touch after it, so the clock has moved on).
        let due = self
            .playing
            .as_ref()?
            .requested
            .map_or(frame + 1, |last| last + stride)
            .max(frame + 1);
        let next = (due as f64 - at) / fps / rate * 1000.0 + 0.5;
        Some(Duration::from_secs_f64(next.clamp(1.0, 50.0) / 1000.0))
    }

    /// A speaker whose engine stopped and stayed stopped (an output device change, a wake) never plays a frame more,
    /// and its frames played are the clock: the page saw a stall, held, armed the same dead speaker, played, stalled
    /// again, a frozen picture and no sound until the editor was left (the Nov 21 audit, P2). Past `SPEAKER_DEAD` with
    /// nothing played and the engine not running, a new speaker is opened and the play goes on from the clock's frame.
    /// Never a silent clock of its own: that would play the picture without sound and hide the failure.
    fn watch_speaker(&mut self) {
        let Some(feed) = self.sound.feed.as_ref().filter(|_| self.playing.is_some()) else {
            self.speaker_still = None;
            return;
        };
        let played = feed.speaker.state().played;
        let now = Instant::now();
        match speaker_dead(self.speaker_still, played, now, || feed.speaker.running()) {
            Some(still) => self.speaker_still = Some(still),
            None => {
                let frame = self.clock_frame();
                crate::log::warn(
                    "preview",
                    format!("the player's speaker stopped (its engine isn't running: an output device change or a wake); a new one, playing on from frame {frame}"),
                );
                trace(|| format!("speaker stopped: a new one from frame {frame}"));
                self.speaker_still = None;
                self.sound.disarm();
                self.sound.feed = None;
                let played = self.play(frame).is_ok();
                // The new speaker didn't open either (the device isn't there yet): stopped here, and the next play
                // tries again. Kept as `refused`, the play ran on without sound, and so did every play after it.
                if self.sound.refused {
                    crate::log::warn(
                        "preview",
                        "the player's new speaker didn't open: stopped, the next play tries again"
                            .to_string(),
                    );
                    self.sound.refused = false;
                }
                if !played || self.sound.feed.is_none() {
                    self.pause();
                }
            }
        }
    }

    /// Where the player is, and how playing went since the last ask.
    pub fn position(&mut self) -> Position {
        self.land(false);
        let frame = resting_at(self.clock_position(), self.at, self.drawn);
        let mut report = std::mem::take(&mut self.report);
        if let Some(feed) = &self.sound.feed {
            let starved = feed.speaker.state().starved;
            report.starved = starved.saturating_sub(self.starved_before);
            self.starved_before = starved;
            report.problem = feed.problem.lock().take();
        }
        if report.starved > 0 || report.skipped > 0 {
            trace(|| {
                format!(
                    "since the last ask: {} pictures missed, the speaker short {} times",
                    report.skipped, report.starved
                )
            });
        }
        Position {
            frame,
            playing: self.playing.is_some(),
            ended: report.ended,
            report,
            ahead: self.held_ahead(),
            sound: self.sound_ahead(),
        }
    }

    pub fn is_playing(&self) -> bool {
        self.playing.is_some()
    }

    /// The playhead has rested on the frame drawn: its sound is armed so Play
    /// starts at once, and the cuts ahead of it are decoded.
    pub fn settle(&mut self) {
        if self.playing.is_some() {
            return;
        }
        let _ = self.sharpen();
        // Held, its sound is armed at the frame held for (`hold`), whatever's on screen.
        let resting = self.held.or(self.drawn);
        let Some((frame, (fps, until))) = resting.zip(
            self.project
                .as_ref()
                .map(|project| (project.fps(), Self::until(project, resting.unwrap_or(0)))),
        ) else {
            return;
        };
        if frame < until {
            self.arm(frame as f64 / fps);
        }
        self.warm_ahead(frame, false);
    }

    /// Has the sound mixed from `from` seconds of the timeline into the
    /// speaker, unless a mixer is there (within a frame) already; where the
    /// sound is armed from.
    fn arm(&mut self, from: f64) -> f64 {
        let Some(project) = &self.project else {
            return from;
        };
        if self.sound.refused {
            return from;
        }
        // Its engine stopped while at rest or held (an output device change, a wake, and the restarts in
        // mac_media.m didn't take): sound mixed into it would never play, and the play after stalled a second
        // before `watch_speaker` saw it, the spinner cycling meanwhile. A new speaker now, on the device there is.
        if self
            .sound
            .feed
            .as_ref()
            .is_some_and(|feed| !feed.speaker.running())
        {
            crate::log::warn(
                "preview",
                "the player's speaker stopped while at rest (an output device change or a wake); a new one".to_string(),
            );
            trace(|| "speaker stopped at rest: a new one".to_owned());
            self.sound.disarm();
            self.sound.feed = None;
        }
        let fps = project.fps();
        if let Some(armed) = self
            .sound
            .mixer
            .as_ref()
            .filter(|_| !self.sound.stale)
            .filter(|mixer| (mixer.rate - self.rate).abs() < 1e-9)
            .map(|mixer| mixer.from)
            .filter(|armed| (armed - from).abs() < 1.5 / fps)
        {
            return armed;
        }
        if self.sound.feed.is_none() {
            match Speaker::open((SOUND_AHEAD_SECONDS * RATE as f64) as usize) {
                Ok(speaker) => {
                    speaker.volume(self.volume);
                    self.sound.feed = Some(Arc::new(Feed {
                        speaker,
                        generation: AtomicU64::new(0),
                        writing: Mutex::new(()),
                        problem: Mutex::new(None),
                    }));
                }
                Err(error) => {
                    crate::log::warn("preview", format!("no speaker for the player: {error}"));
                    self.sound.refused = true;
                    return from;
                }
            }
        }
        let Some(feed) = self.sound.feed.clone() else {
            return from;
        };
        self.sound.disarm();
        let generation = feed.flush();
        self.sound.mixer = self.mix(feed, Start::Flushed(generation), from);
        from
    }

    /// Starts a mixer: the timeline from `from` seconds to the edit's end
    /// (not the out point, which can go while it plays) at the player's
    /// speed, into the speaker as `start` says.
    fn mix(&self, feed: Arc<Feed>, start: Start, from: f64) -> Option<Mixer> {
        let project = self.project.as_ref()?;
        let until = project.duration();
        // What the mixer before it couldn't read is its own trouble.
        feed.problem.lock().take();
        let (fps, rate) = (project.fps(), self.rate);
        let from_frame = (from * fps).floor() as i64;
        let seconds = (until as f64 / fps - from).max(0.0);
        let total = (seconds * RATE as f64).round() as usize;
        let paths: HashMap<String, PathBuf> = project
            .media
            .iter()
            .map(|media| {
                let path = self
                    .sounds
                    .get(&media.id)
                    .or_else(|| self.sources.get(&media.id))
                    .cloned()
                    .unwrap_or_else(|| PathBuf::from(&media.path));
                (media.id.clone(), path)
            })
            .collect();
        let parts: Vec<Part> = mix::parts(
            &heard_segments(project, from_frame, until),
            |media| paths.get(media).cloned(),
            from,
            seconds,
        );
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancel);
        let count = parts.len();
        let _ = std::thread::Builder::new()
            .name("edit preview sound".to_owned())
            .spawn(move || {
                crate::util::utility_thread();
                mix_into(&feed, start, parts, (from, total), rate, &stop);
            });
        trace(|| format!("sound armed from {from:.3} s at {rate}×, {count} parts, {seconds:.1} s"));
        Some(Mixer {
            from,
            rate,
            until,
            cancel,
        })
    }
}

/// How long a playing speaker may play nothing, its engine not running, before it's replaced (`Player::watch_speaker`).
const SPEAKER_DEAD: Duration = Duration::from_secs(1);

/// The speaker's still count after this tick (`Some`), or None when it's dead: nothing played for `SPEAKER_DEAD` and
/// its engine not running (`running` asked only then). A speaker holding on purpose (a play held, short of sound)
/// keeps its engine running, so it's never taken for dead.
fn speaker_dead(
    still: Option<(u64, Instant)>,
    played: u64,
    now: Instant,
    running: impl FnOnce() -> bool,
) -> Option<(u64, Instant)> {
    match still {
        Some((was, since)) if was == played => {
            if now.duration_since(since) >= SPEAKER_DEAD && !running() {
                None
            } else {
                Some((was, since))
            }
        }
        _ => Some((played, now)),
    }
}

/// A draw's trace line: "Ok" first (the acceptance check, scripts/acceptance.ts,
/// reads success from it), then where its time went.
pub fn describe_draw(
    frame: i64,
    ms: f64,
    drawn: &Result<(), String>,
    times: Option<DrawTimes>,
) -> String {
    match (drawn, times) {
        (Ok(()), Some(t)) => format!(
            "frame {frame} in {ms:.1} ms: Ok, eval {:.1} async decode {:.1} (layers {}, open {}×{:.1} seek {}×{:.1} fwd {}×{:.1} ffmpeg {}×{:.1} ahead {}×{:.1} kept {}) upload {:.1} composite {:.1} present {:.1} title={}",
            t.evaluate, t.decode, t.layers, t.decoders.opens, t.decoders.open_ms, t.decoders.seeks, t.decoders.seek_ms,
            t.decoders.forward, t.decoders.forward_ms, t.decoders.ffmpeg, t.decoders.ffmpeg_ms, t.decoders.ahead, t.decoders.ahead_ms, t.decoders.kept,
            t.upload, t.composite, t.present, t.title
        ),
        _ => format!("frame {frame} in {ms:.1} ms: {drawn:?}"),
    }
}

impl Sound {
    fn disarm(&mut self) {
        self.end_change();
        self.mixer = None;
        self.stale = false;
    }

    /// Ends a change of speed on its way. Its sound already in the speaker,
    /// it stands: where it landed, and its mixer. Else it's called off, and
    /// the sound before plays on. Under the speaker's writing lock, as the
    /// landing is, so it's one or the other.
    fn end_change(&mut self) -> Option<(Landed, Mixer)> {
        let change = self.change.take()?;
        let feed = self.feed.as_ref()?;
        let _guard = feed.writing.lock();
        let landed = change.landed.lock().take();
        match landed {
            Some(landed) => Some((landed, change.mixer)),
            None => {
                change.mixer.cancel.store(true, Ordering::Release);
                None
            }
        }
    }
}

/// The mixer's thread: `parts` mixed as the export mixes them, a window at a
/// time, each made `rate` times as fast with its pitch kept (`Tempo`; at 1×
/// it goes through as it is) and written to the speaker, held back while
/// it's full. A part that won't decode is logged and silent, the rest
/// mixed as before (`mix::mix_live`); a mix that fails whole is silence to
/// its end, so the clock never holds on a broken file. `span` is the timeline's seconds
/// the mix starts at and its frames; what the speaker gets is that ÷ the
/// speed. Joining sound that's playing (a change of speed), nothing is
/// written until `Feed::join` says where this sound takes over.
fn mix_into(
    feed: &Feed,
    start: Start,
    parts: Vec<Part>,
    span: (f64, usize),
    rate: f64,
    cancel: &AtomicBool,
) {
    let asked = Instant::now();
    let (from, total) = span;
    let window = (SOUND_WINDOW_SECONDS * RATE as f64) as usize;
    let (generation, joining) = match start {
        Start::Flushed(generation) => (std::cell::Cell::new(Some(generation)), None),
        Start::Joining(joining) => (std::cell::Cell::new(None), Some(joining)),
    };
    // Frames of the timeline taken from the mixer, and of them passed over before joining.
    let (taken, passed) = (std::cell::Cell::new(0_usize), std::cell::Cell::new(0_usize));
    let written = std::cell::Cell::new(0_usize);
    let write = |samples: &[f32]| -> Result<(), String> {
        let Some(generation) = generation.get() else {
            return Err("cancelled".to_owned());
        };
        let mut rest = samples;
        while !rest.is_empty() {
            if cancel.load(Ordering::Acquire) {
                return Err("cancelled".to_owned());
            }
            match feed.write(generation, rest) {
                None => return Err("cancelled".to_owned()),
                Some(0) => std::thread::sleep(Duration::from_millis(5)),
                Some(frames) => rest = rest.get(frames * 2..).unwrap_or_default(),
            }
        }
        if written.get() == 0 && !samples.is_empty() {
            trace(|| {
                format!(
                    "sound at {rate}× in the speaker {:.1} ms after it was asked for, from {:.3} s",
                    asked.elapsed().as_secs_f64() * 1000.0,
                    from + passed.get() as f64 / RATE as f64
                )
            });
        }
        written.set(written.get() + samples.len() / 2);
        Ok(())
    };
    let mut tempo = Tempo::new(rate);
    let mut sped: Vec<f32> = Vec::new();
    let mut fading = 0;
    let mut push = |samples: &[f32]| -> Result<(), String> {
        let mut samples = samples;
        let before = taken.get();
        taken.set(before + samples.len() / 2);
        if let (None, Some(joining)) = (generation.get(), &joining) {
            let start = from + before as f64 / RATE as f64;
            match feed.join(joining, start, samples.len() / 2, cancel) {
                Joined::CalledOff => return Err("cancelled".to_owned()),
                Joined::Later => {
                    passed.set(taken.get());
                    return Ok(());
                }
                Joined::Now {
                    pass,
                    generation: mine,
                } => {
                    generation.set(Some(mine));
                    passed.set(before + pass);
                    samples = samples.get(pass * 2..).unwrap_or_default();
                    fading = JOIN_FRAMES;
                }
            }
        }
        sped.clear();
        tempo.push(samples, &mut sped);
        if fading > 0 {
            for [left, right] in sped.as_chunks_mut::<2>().0.iter_mut().take(fading) {
                let gain = 1.0 - fading as f32 / JOIN_FRAMES as f32;
                *left *= gain;
                *right *= gain;
                fading -= 1;
            }
        }
        write(&sped)
    };
    // A part that won't open or decode is silent and the rest plays on; the page hears why at its next ask.
    let broken = |part: &Part, error: &str| {
        crate::log::warn(
            "preview",
            format!(
                "the player's sound of {} at {:.2} s: {error}; that part is silent",
                part.path.display(),
                part.segment.source_in
            ),
        );
        feed.problem.lock().get_or_insert_with(|| error.to_owned());
    };
    let mixed = mix::mix_live(&parts, total, window, cancel, &mut push, broken);
    match mixed {
        Ok(()) => {
            let mut rest = Vec::new();
            tempo.flush(&mut rest);
            rest.resize(rest.len() + END_SILENCE * 2, 0.0);
            let _ = write(&rest);
        }
        Err(error) if error == "cancelled" => {}
        Err(error) => {
            crate::log::warn(
                "preview",
                format!("the player's sound: {error}; silent from there"),
            );
            // Said to the page at its next ask: Script mode hands the cut to its own player, which
            // reads the footage from wherever it is, where this one played on without a sound.
            *feed.problem.lock() = Some(error.clone());
            let out_total =
                ((total - passed.get().min(total)) as f64 / rate).round() as usize + END_SILENCE;
            let silence = vec![0.0_f32; window * 2];
            while written.get() < out_total {
                let frames = (out_total - written.get()).min(window);
                if write(silence.get(..frames * 2).unwrap_or_default()).is_err() {
                    return;
                }
            }
        }
    }
}

/// The size pictures are decoded for, with the layer at `layer` (`decoded`: the size they're decoded for now), and
/// whether that's a change: the layer's own at rest, the one held while playing (`Player::resize`), unless nothing
/// was decoded at that (none yet, or a layer out of sight: a play kept going with its monitor away, back in sight).
fn decoded_for(decoded: (u32, u32), layer: (u32, u32), playing: bool) -> ((u32, u32), bool) {
    let none = decoded.0 <= 2 && decoded.1 <= 2;
    if decoded == layer || (playing && !none) {
        (decoded, false)
    } else {
        (layer, true)
    }
}

/// The frame a play now at `now` stops before, in an edit `duration` long with its out point at `out` (the last frame
/// in): just past the out point when it's ahead, else the edit's end. `was`: where it was to stop, so an edit made in
/// the out point's own frame doesn't let the play past it.
fn stops_at(duration: i64, out: Option<i64>, now: i64, was: Option<i64>) -> i64 {
    match out.map(|out| out + 1) {
        Some(end) if end < duration && (now + 1 < end || was == Some(end)) => end,
        _ => duration,
    }
}

/// Where the playhead is: the clock's position playing, else the frame it was last put on, whether or not its picture
/// has come. Read off the picture, a play that had just ended said frame 0 until its last picture was decoded, and the
/// page paused at the start.
fn resting_at(clock: Option<f64>, at: Option<i64>, drawn: Option<i64>) -> f64 {
    clock.unwrap_or_else(|| at.or(drawn).unwrap_or(0) as f64)
}

#[cfg(test)]
mod tests {
    use super::{decoded_for, resting_at, speaker_dead, stops_at, SPEAKER_DEAD};
    use std::time::{Duration, Instant};

    #[test]
    fn a_speaker_that_plays_nothing_for_a_second_with_its_engine_stopped_is_replaced_and_no_other_is(
    ) {
        let start = Instant::now();
        let later = |ms: u64| start + Duration::from_millis(ms);
        // Playing: the count moves, the clock with it.
        let still = speaker_dead(None, 100, start, || false).unwrap();
        let still = speaker_dead(Some(still), 900, later(500), || false).unwrap();
        assert_eq!(still, (900, later(500)));
        // Nothing played since, the engine stopped: under a second, waited for; past it, dead.
        assert!(speaker_dead(Some(still), 900, later(1400), || false).is_some());
        assert!(speaker_dead(Some(still), 900, later(500) + SPEAKER_DEAD, || false).is_none());
        // Nothing played for long, but the engine runs (a play held, short of sound): never taken for dead.
        assert!(speaker_dead(Some(still), 900, later(9000), || true).is_some());
    }

    #[test]
    fn a_play_stops_on_the_out_point_set_before_it_or_while_it_plays() {
        // Set before the play: its last frame is the out point itself, as the page's player stops and as it exports.
        assert_eq!(stops_at(300, Some(89), 0, None), 90);
        assert_eq!(stops_at(300, None, 0, None), 300);
        // Set while it plays, ahead of the playhead; behind it, the play goes on.
        assert_eq!(stops_at(300, Some(89), 60, Some(300)), 90);
        assert_eq!(stops_at(300, Some(89), 120, Some(300)), 300);
        // Moved, then cleared.
        assert_eq!(stops_at(300, Some(120), 60, Some(90)), 121);
        assert_eq!(stops_at(300, None, 60, Some(90)), 300);
        // Another change made while its last frame shows: it still stops there.
        assert_eq!(stops_at(300, Some(89), 89, Some(90)), 90);
        // Played on from the out point itself: to the end.
        assert_eq!(stops_at(300, Some(89), 89, None), 300);
        // On or past the edit's last frame it's the edit's end.
        assert_eq!(stops_at(300, Some(299), 0, None), 300);
        assert_eq!(stops_at(300, Some(500), 0, None), 300);
    }

    #[test]
    fn a_play_that_ended_says_its_last_frame_before_that_frame_has_a_picture() {
        // `tick` at mark-out: the last frame asked for, nothing on screen counted as drawn yet.
        assert_eq!(resting_at(None, Some(89), None), 89.0);
        // A seek still being read rests on the frame asked for, not the picture still up.
        assert_eq!(resting_at(None, Some(40), Some(12)), 40.0);
        assert_eq!(resting_at(Some(41.5), Some(41), Some(40)), 41.5);
        assert_eq!(resting_at(None, None, None), 0.0);
    }

    #[test]
    fn a_play_keeps_decoding_at_the_size_it_had_when_the_layer_resizes_and_takes_the_new_one_at_rest(
    ) {
        // Full screen mid-play: the readers kept at their size, none opened again on the drawing path (the M1, Nov 22).
        assert_eq!(
            decoded_for((1800, 1012), (2880, 1800), true),
            ((1800, 1012), false)
        );
        // At rest, the layer's own, once.
        assert_eq!(
            decoded_for((1800, 1012), (2880, 1800), false),
            ((2880, 1800), true)
        );
        assert_eq!(
            decoded_for((2880, 1800), (2880, 1800), false),
            ((2880, 1800), false)
        );
        // Nothing decoded at the size held (a play pressed before a first frame, a layer back in sight): the layer's.
        assert_eq!(
            decoded_for((0, 0), (1800, 1012), true),
            ((1800, 1012), true)
        );
        assert_eq!(
            decoded_for((1, 1), (1800, 1012), true),
            ((1800, 1012), true)
        );
    }
}
