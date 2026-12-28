//! Browser render checkpoints. Only complete, independently decodable MP4s
//! survive a turn. A fresh page seeks to the next absolute project frame. One whose pictures are all ones drawn before
//! is taken from there instead (`prints`). Several pages draw them at once where there's room (`hands`).
//!
//! The pieces of one render join only when one encoder and one browser made them all, so a render keeps to what it
//! began with: changing over throws away every piece before it. It did so without a word whenever the card had no
//! place free as a turn began (6,240 frames gone in an hour, #247); now it waits for the place, then goes over the
//! card's count. When it does have to start over, the log says why and `Running::start_over` counts it.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::RwLock;

use super::hands::{Claim, Finish, Line, Round, ALONE};
use super::pixels::{self, Mailbox, SHOT};
use super::prints::{self, Drawn, Known, Print, Record};
use super::{turns::Ticket, video_rate, Frame, Page, Running};
use crate::browser::{capture, Waits};
use crate::App;

/// About 200 MB of PNGs, at least one whole keyframe interval.
fn chunk_frames(frame: Frame) -> u64 {
    let gop = video_rate(frame, false).1;
    let pixels = u64::from(frame.width) * u64::from(frame.height);
    let fit = 400_000_000 / pixels.saturating_mul(3).max(1);
    gop * (fit / gop).max(1)
}

/// How long a render whose pieces the card's encoder made waits for a place on it before it's counted beyond them.
const ENCODER_WAIT: Duration = Duration::from_secs(120);

/// Whether the disk has room for the next pieces of a render with `left` frames to go. Room is made first where Edit's
/// cache can give it.
pub(super) fn room(
    app: &App,
    dir: &Path,
    name: &str,
    frame: Frame,
    left: u64,
) -> Result<(), String> {
    let what = format!("Drawing the {name} effect");
    make_room(app, dir, &what, render_bytes(frame, left))
}

fn make_room(app: &App, dir: &Path, what: &str, bytes: u64) -> Result<(), String> {
    let look = || crate::export_bar::work_room(dir, what, bytes, "it goes on by itself");
    look().or_else(|_| {
        let _ = crate::cache_cleanup::admit(app, dir, bytes, what, "");
        look()
    })
}

/// Enough for two concurrent PNG chunks and the encoded video plus its
/// share of the join. Large transparent scenes don't reserve hours at peak bitrate.
fn render_bytes(frame: Frame, frames: u64) -> u64 {
    let inflight = frames.min(chunk_frames(frame).saturating_mul(2));
    let pixels = f64::from(frame.width) * f64::from(frame.height) * inflight as f64;
    (pixels * (1.5 + 2.0 * 0.14 * 2.0 * 1.5 / 8.0)).ceil() as u64
}

/// Only pages which can stay off the graphics card (no WebGL, no map) qualify for a simultaneous software turn (drawn
/// there in WebKit on the CPU, else Chrome's software). Fail closed on unreadable sources.
pub(super) fn software(dir: &Path) -> bool {
    cfg!(target_os = "linux") && needs_no_card(dir)
}

/// Whether the page draws with no WebGL (nor a map or a library that uses it). An unreadable source counts as WebGL.
pub(super) fn needs_no_card(dir: &Path) -> bool {
    if !dir.join(super::ENTRY).is_file() {
        return false;
    }
    let Ok(files) = super::super::files_in(dir) else {
        return false;
    };
    files.iter().all(|(name, size, _)| {
        let lower = name.to_ascii_lowercase();
        if ![".html", ".htm", ".js", ".mjs", ".css"]
            .iter()
            .any(|ext| lower.ends_with(ext))
        {
            return true;
        }
        *size <= 2 << 20
            && std::fs::read_to_string(dir.join(name)).is_ok_and(|code| {
                let code = code.to_ascii_lowercase();
                ![
                    "webgl",
                    "webgpu",
                    "edit-map/map.js",
                    "three.min.js",
                    "three.js",
                ]
                .iter()
                .any(|item| code.contains(item))
            })
    })
}

#[derive(Clone)]
pub(super) struct Pieces {
    dir: PathBuf,
    frames: u64,
    per: u64,
}

impl Pieces {
    fn path(&self, index: u64) -> PathBuf {
        path(&self.dir, index)
    }

    /// Its frames' names, once it's whole.
    fn names(&self, index: u64) -> PathBuf {
        self.dir.join(format!("chunk-{index:05}.prints"))
    }

    /// Says it was taken from a stretch drawn before, not drawn.
    fn taken(&self, index: u64) -> PathBuf {
        self.dir.join(format!("chunk-{index:05}.taken"))
    }

    /// The frame before the chunk as the page that drew it has it, while that's still to be looked for in the chunk
    /// before.
    fn seam(&self, index: u64) -> PathBuf {
        self.dir.join(format!("chunk-{index:05}.seam.png"))
    }

    fn partial(&self, index: u64) -> PathBuf {
        self.dir.join(format!("chunk-{index:05}.partial.mp4"))
    }

    /// The same chunks of a render with see-through parts.
    fn see_through(&self) -> Result<Self, String> {
        let name = self.dir.file_name().unwrap_or_default().to_string_lossy();
        let dir = self.dir.with_file_name(name.replace("-plain", "-alpha"));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Ok(Self {
            dir,
            ..self.clone()
        })
    }

    /// Every chunk that was taken goes, to be drawn.
    fn drop_taken(&self) {
        for index in 0..self.count() {
            if self.taken(index).exists() {
                let _ = std::fs::remove_file(self.path(index));
                let _ = std::fs::remove_file(self.names(index));
                let _ = std::fs::remove_file(self.taken(index));
            }
        }
    }

    pub(super) fn count(&self) -> u64 {
        self.frames.div_ceil(self.per)
    }

    fn range(&self, index: u64) -> std::ops::Range<u64> {
        let start = index * self.per;
        start..start.saturating_add(self.per).min(self.frames)
    }

    /// A .partial file is never a checkpoint. Reject a truncated cache entry
    /// too, even if its name and code key match.
    fn kept(&self, index: u64) -> bool {
        let path = self.path(index);
        let range = self.range(index);
        complete(&path, range.end - range.start)
    }

    /// What's still to be written from frame `start` on, as big as the parts before it came out: the rest, and the whole
    /// again as they're joined. 0 with none to go by.
    fn ahead(&self, start: u64) -> u64 {
        const SAMPLE: u64 = 8;
        let last = start / self.per;
        let sizes: Vec<u64> = (last.saturating_sub(SAMPLE)..last)
            .filter_map(|index| std::fs::metadata(self.path(index)).ok())
            .map(|meta| meta.len())
            .collect();
        let count = u64::try_from(sizes.len()).unwrap_or(0);
        let Some(each) = sizes.iter().sum::<u64>().checked_div(count) else {
            return 0;
        };
        each.saturating_mul(
            self.count()
                .saturating_sub(last)
                .saturating_add(self.count()),
        )
    }

    fn join(&self, app: &App, output: &Path) -> Result<(), String> {
        join(app, &self.dir, self.count(), self.frames, output)
    }
}

fn path(dir: &Path, index: u64) -> PathBuf {
    dir.join(format!("chunk-{index:05}.mp4"))
}

fn join(app: &App, dir: &Path, count: u64, frames: u64, output: &Path) -> Result<(), String> {
    let partial = output.with_extension("partial.mp4");
    if count == 1 {
        return std::fs::rename(path(dir, 0), output).map_err(|e| e.to_string());
    }
    let bytes = (0..count)
        .try_fold(0_u64, |size, index| {
            std::fs::metadata(path(dir, index)).map(|meta| size.saturating_add(meta.len()))
        })
        .map_err(|e| e.to_string())?;
    make_room(app, dir, "Joining the effect", bytes)?;
    let mut list = String::new();
    let mut setup = None;
    for i in 0..count {
        let now = edit_engine::probe::picture_setup(&path(dir, i))?
            .ok_or("missing chunk encoder setup")?;
        if setup.get_or_insert_with(|| now.clone()) != &now {
            // Do not feed different SPS/PPS to a stream-copy join.
            return Err("render chunks used different encoder setups".into());
        }
        list.push_str(&format!("file 'chunk-{i:05}.mp4'\n"));
    }
    let manifest = dir.join("chunks.txt");
    std::fs::write(&manifest, list).map_err(|e| e.to_string())?;
    let mut argv = vec![crate::config::tool("ffmpeg").to_string_lossy().into_owned()];
    argv.extend(["-v", "error", "-y", "-f", "concat", "-i"].map(str::to_owned));
    argv.push(manifest.to_string_lossy().into_owned());
    argv.extend(["-c", "copy", "-an", "-movflags", "+faststart"].map(str::to_owned));
    argv.push(partial.to_string_lossy().into_owned());
    let done = crate::process::run(&argv, Duration::from_secs(3600)).map_err(|e| e.to_string())?;
    if !done.status.success() || !complete(&partial, frames) {
        return Err(format!(
            "its frames didn't join into a video: {}",
            done.stderr_text()
        ));
    }
    std::fs::rename(partial, output).map_err(|e| e.to_string())
}

/// The compositor streams a single file in the usual case. Only a pause cuts it into
/// pieces, joined with the same encoder and frame checks as a browser render.
pub(super) fn compositor(
    app: &App,
    render: &Running,
    effect: &edit_engine::fast_effect::FastEffect,
    out: &Path,
) -> Result<bool, String> {
    let total = effect.frames();
    let root = out.with_extension("chunks");
    let (index, first, previous) = {
        let saved = render.pieces.lock();
        (
            saved.len() as u64,
            saved.values().sum::<u64>(),
            saved
                .keys()
                .next()
                .and_then(|file| file.parent())
                .map(Path::to_owned),
        )
    };
    let label = format!("rendering {}", render.name);
    let software = root.join("compositor-software");
    let (hardware, _slot) = if previous.as_ref() == Some(&software) {
        (None, None)
    } else {
        super::hardware(&label, first > 0)
    };
    let dir = if hardware.is_some() {
        root.join("compositor-hardware")
    } else {
        software
    };
    if previous.is_some_and(|started| started != dir) {
        return Err("the video encoder used before pausing is unavailable".into());
    }
    let partial = out.with_extension("partial.mp4");
    let mut renderer = edit_engine::render::new_renderer(effect.width, effect.height)?;
    let rendered = edit_engine::fast_effect::render_to(
        effect,
        &mut renderer,
        &partial,
        hardware.as_deref(),
        first,
        |next| {
            render.drawn.store(next, Ordering::Release);
            !render.interrupted(app)
        },
    )?;
    let end = first + rendered.frames;
    render.drawn.store(end, Ordering::Release);
    if first == 0 && end == total {
        std::fs::rename(&partial, out).map_err(|e| e.to_string())?;
    } else {
        if !complete(&partial, rendered.frames) {
            return Err("the compositor didn't save every frame".into());
        }
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let piece = path(&dir, index);
        std::fs::rename(&partial, &piece).map_err(|e| e.to_string())?;
        if end < total {
            render.pieces.lock().insert(piece, rendered.frames);
            return Ok(false);
        }
        join(app, &dir, index + 1, total, out)?;
        let _ = std::fs::remove_dir_all(&dir);
    }
    crate::export_speeds::note_graphic(app.store.home(), false, rendered.frames, rendered.seconds);
    Ok(true)
}

/// How many finished pieces `root` holds of the renders named `variant` (plain or see-through).
fn pieces_in(root: &Path, variant: &str) -> u64 {
    ["plain", "alpha"]
        .iter()
        .filter_map(|kind| std::fs::read_dir(root.join(format!("{variant}-{kind}"))).ok())
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("chunk-") && name.ends_with(".mp4")
        })
        .count() as u64
}

pub(super) fn complete(path: &Path, frames: u64) -> bool {
    path.is_file()
        && edit_engine::probe::info(path).is_ok_and(|info| {
            info.selected("v:0")
                .and_then(|video| video.nb_frames)
                .and_then(|n| u64::try_from(n).ok())
                == Some(frames)
        })
}

pub(super) struct Capture<'a> {
    pub app: &'a App,
    pub render: &'a Running,
    pub turn: &'a Ticket,
    pub frame: Frame,
    pub page: &'a Page,
    pub out: &'a Path,
    pub count: u64,
    pub waits: Waits,
    pub rate: String,
    /// What its pictures are drawn with besides its page, when they can be named (`prints::base`).
    pub base: Option<String>,
    /// Opens another page of the effect, as this one is, if there's a place for one now. None: it's never shared out.
    pub another: Option<&'a (dyn Fn() -> Result<Page, String> + Sync)>,
}

/// One page at work: the render's own, or a spare.
pub(super) struct Hand<'a> {
    pub of: &'a Capture<'a>,
    pub page: &'a Page,
    line: &'a Line,
    spare: bool,
    pub hardware: Option<Vec<String>>,
    /// Where its frames come when they're read from the page; none: they're shot.
    mail: Option<Mailbox<'a>>,
    /// The chunk it drew last, its frames in order.
    last: Cell<Option<u64>>,
    /// How long it held for something else since that was last asked.
    held: Cell<Duration>,
    /// Frames of the chunk it's drawing that are in the render's count.
    landed: AtomicU64,
}

/// Why a chunk that was taken from a stretch drawn before can't stand.
enum Taken {
    /// It's in, whole.
    Whole,
    /// Nothing drawn before is it.
    Nowhere,
    /// Its picture isn't the page's: no name of this version is taken at its word again.
    Wrong(String),
}

/// What became of a chunk's pictures.
pub(super) enum Encoded {
    Whole,
    /// The page shows what its canvases don't (where), so its frames can't be read from them.
    Shot(String),
    /// A frame was see-through in a render that has been plain so far. `true`: the chunk was made as a see-through one.
    SeeThrough(bool),
}

/// What came of a chunk.
#[derive(PartialEq, Eq)]
pub(super) enum Made {
    /// It was there.
    There,
    Taken,
    Drawn,
    /// Its picture isn't what its name says (why).
    Wrong(String),
    /// See-through, in a render that has been plain so far: all of it is made that way.
    SeeThrough,
    /// Its frames can't be read from the page after all (where).
    Shot(String),
    /// The render gives up its turn before it.
    Yield,
}

pub(super) enum Outcome {
    Ready,
    Yield,
}

/// How a round came out.
enum Came {
    Whole,
    SeeThrough,
    /// A name was wrong (why).
    Doubted(String),
    /// Two pages' pictures for the same time aren't the same (where).
    Apart(String),
    Shot(String),
    Yield,
}

impl Capture<'_> {
    pub fn run(&self) -> Result<Outcome, String> {
        // The output already names the effect and its code+settings hash.
        let root = self.out.with_extension("chunks");
        let per = chunk_frames(self.frame);
        let line = Line::default();
        let mut hand = self.hand(self.page, &line);
        // WebKit's helpers hand their pictures over quicker than its pages do (Linux: 66 ms a frame to 79).
        if self.another.is_some() && self.page.webkit().is_none() && !root.join(SHOT).exists() {
            let (project, name) = (&self.render.project, &self.render.name);
            let mail = Mailbox::open(self.app, project, name, self.frame)?;
            // Whatever is wrong with it, drawing it says so.
            match pixels::unreadable(&hand, &mail).unwrap_or_else(Some) {
                None => hand.mail = Some(mail),
                Some(why) => {
                    self.shoots(&why);
                    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
                    std::fs::write(root.join(SHOT), []).map_err(|e| e.to_string())?;
                }
            }
            hand.names(&[]);
        }
        let reads = hand.mail.is_some();
        let helper = self
            .page
            .webkit()
            .filter(|_| cfg!(target_os = "macos") && !reads);
        let fallback = root.join("software");
        let engine = if self.page.webkit().is_some() {
            "webkit"
        } else {
            "chrome"
        };
        let kind =
            |encoder: &str| format!("{engine}-{}{encoder}", if reads { "read-" } else { "" });
        let variant = |encoder: &str| format!("{}-{}-{per}", kind(encoder), self.count);
        // Pieces the card's encoder made already: the rest are made on it too, whichever turn this is.
        let begun = pieces_in(&root, &variant("hardware"));
        let (hardware, _slot) = if helper.is_some() || fallback.exists() {
            (None, None)
        } else if begun > 0 {
            match self.card_again() {
                Ok(held) => held,
                Err(outcome) => return outcome,
            }
        } else if self.turn.software_only() || !self.app.effects.browsers.gpu_allowed() {
            // A CPU-only run needs the same encoder even as other renders free up the card.
            (None, None)
        } else {
            super::hardware(&format!("rendering {}", self.render.name), false)
        };
        let encoder = if helper.is_some() {
            "helper"
        } else if hardware.is_some() {
            "hardware"
        } else {
            // Keep the same encoder when an extra turn yields and resumes
            // in the primary slot. Different SPS/PPS cannot be concatenated.
            std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
            std::fs::write(&fallback, []).map_err(|e| e.to_string())?;
            if begun > 0 {
                self.render.start_over(
                    begun * per,
                    "the graphics card's encoder isn't there any more, and what it made can't be joined to another's",
                );
            }
            "x264"
        };
        hand.hardware.clone_from(&hardware);
        let (kind, variant) = (kind(encoder), variant(encoder));
        let spares = if self.another.is_none() || root.join(ALONE).exists() {
            0
        } else {
            let chunks = usize::try_from(self.count.div_ceil(per)).unwrap_or(usize::MAX);
            (self.app.effects.browsers.slots.capacity() - 1)
                .min(chunks - 1)
                .min(self.card_room(hardware.is_some(), reads))
        };
        let result = std::thread::scope(|scope| {
            let _finish = Finish(&line);
            for _ in 0..spares {
                scope.spawn(|| self.spare(&line, hardware.as_deref(), reads));
            }
            self.draw(&root, &variant, &kind, per, &hand)
        });
        match result {
            Ok(Outcome::Ready) => {
                let _ = std::fs::remove_dir_all(&root);
                Ok(Outcome::Ready)
            }
            Err(error)
                if hardware.is_some()
                    && error.starts_with("ffmpeg:")
                    && !self.render.interrupted(self.app) =>
            {
                // Once more on the card first when it has made some already: a session refused for a moment isn't
                // worth drawing all of them again.
                let kept = pieces_in(&root, &variant);
                if kept > 0 && !self.render.card_refused.swap(true, Ordering::AcqRel) {
                    crate::diag::warn!(
                        "effects",
                        "{}: {}: {error}; trying its encoder again",
                        self.render.project,
                        self.render.name
                    );
                    return Ok(Outcome::Yield);
                }
                self.render.start_over(
                    self.render.drawn.load(Ordering::Acquire),
                    &format!("{error}, so it's made without the card's encoder"),
                );
                std::fs::write(fallback, []).map_err(|e| e.to_string())?;
                Ok(Outcome::Yield)
            }
            other => other,
        }
    }

    /// The card's encoder for a render it has begun: a place waited for, then taken beyond the count (as an export's
    /// is), since its pieces can't be joined to another encoder's. `Err`: what the turn ends with instead.
    #[allow(
        clippy::type_complexity,
        reason = "`hardware`'s own answer, or the turn's"
    )]
    fn card_again(
        &self,
    ) -> Result<(Option<Vec<String>>, Option<edit_engine::gpu::Slot>), Result<Outcome, String>>
    {
        let label = format!("rendering {}", self.render.name);
        let began = std::time::Instant::now();
        self.render.hold("waiting for a place on the video encoder");
        let held = loop {
            if self.render.interrupted(self.app) {
                break Err(Err("cancelled".to_owned()));
            }
            let over = began.elapsed() >= ENCODER_WAIT;
            let (hardware, slot) = super::hardware(&label, over);
            // None beyond the count too: the card itself is gone.
            if hardware.is_some() || over || !edit_engine::export::encoders().nvenc {
                break Ok((hardware, slot));
            }
            if self.turn.should_yield(self.app) {
                break Err(Ok(Outcome::Yield));
            }
            std::thread::sleep(Duration::from_millis(500));
        };
        self.render.hold("");
        held
    }

    fn draw(
        &self,
        root: &Path,
        variant: &str,
        kind: &str,
        per: u64,
        hand: &Hand<'_>,
    ) -> Result<Outcome, String> {
        let line = hand.line;
        let marker = root.join("stacked");
        let mut stacked = marker.exists();
        // Names stop being believed for the whole of this version once one was wrong, across turns too.
        let doubted = root.join("doubted");
        let mut base = self.base.as_deref().filter(|_| !doubted.exists());
        if let (false, Some(base)) = (stacked, base) {
            let app = self.app;
            if prints::was_stacked(app, &self.render.project, &self.render.name, base, kind) {
                std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
                std::fs::write(&marker, []).map_err(|e| e.to_string())?;
                stacked = true;
            }
        }
        loop {
            let pieces = Pieces {
                dir: chunks_of(root, variant, stacked),
                per,
                frames: self.count,
            };
            std::fs::create_dir_all(&pieces.dir).map_err(|e| e.to_string())?;
            let mut record = Record {
                base: base.unwrap_or_default().to_owned(),
                kind: kind.to_owned(),
                stacked,
                gop: video_rate(self.frame, stacked).1,
                prints: Vec::new(),
            };
            let mut known = Known::default();
            if base.is_some() {
                let render = self.render;
                for one in prints::earlier(self.app, &render.project, &render.name, &record) {
                    known.add(one);
                }
            } else {
                hand.unnamed();
            }
            let round = Arc::new(Round {
                pieces,
                stacked,
                named: base.is_some(),
                known: RwLock::new(known),
            });
            // What it has already is said at once, not counted up again from 0 every time it takes another turn.
            let there: u64 = {
                let read = self.render.pieces.lock();
                (0..round.pieces.count())
                    .filter(|index| read.contains_key(&round.pieces.path(*index)))
                    .map(|index| round.pieces.range(index))
                    .map(|range| range.end - range.start)
                    .sum()
            };
            self.render.drawn.store(there, Ordering::Release);
            line.start(&round);
            let came = self.put_together(hand, &round, &mut record);
            line.end();
            match came? {
                Came::Yield => return Ok(Outcome::Yield),
                Came::SeeThrough => {
                    std::fs::write(&marker, []).map_err(|e| e.to_string())?;
                    stacked = true;
                    // Every piece must have the same picture format, including opaque frames preceding the first alpha.
                    self.starts_over(&round.pieces, "it turned out see-through, so every frame keeps its transparency from the first on");
                }
                Came::Doubted(why) => {
                    crate::diag::warn!(
                        "effects",
                        "{}: {}'s pictures aren't what their names say ({why}): all of it is drawn",
                        self.render.project,
                        self.render.name
                    );
                    std::fs::write(&doubted, []).map_err(|e| e.to_string())?;
                    round.pieces.drop_taken();
                    self.render.start_over(
                        self.render.drawn.load(Ordering::Acquire),
                        &format!("rechecking the saved pictures after a mismatch ({why})"),
                    );
                    base = None;
                }
                Came::Apart(why) => {
                    // From its first frame, in a page that hasn't drawn yet.
                    std::fs::write(root.join(ALONE), []).map_err(|e| e.to_string())?;
                    self.render.shared.store(0, Ordering::Release);
                    self.starts_over(&round.pieces, &format!("it doesn't draw the same picture for the same time ({why}), so one page draws all of it"));
                    return Ok(Outcome::Yield);
                }
                Came::Shot(why) => {
                    std::fs::write(root.join(SHOT), []).map_err(|e| e.to_string())?;
                    self.starts_over(
                        &round.pieces,
                        &format!("it shows more than its canvases ({why}), so its frames are shot"),
                    );
                    return Ok(Outcome::Yield);
                }
                Came::Whole => {
                    line.finish();
                    return self.join(&round.pieces, &record).map(|()| Outcome::Ready);
                }
            }
        }
    }

    /// None of `pieces` can be used after all (`why`).
    fn starts_over(&self, pieces: &Pieces, why: &str) {
        let lost = self.render.drawn.load(Ordering::Acquire);
        let _ = std::fs::remove_dir_all(&pieces.dir);
        self.render.start_over(lost, why);
    }

    /// Every chunk of `round` drawn, and what they are in order in `record`.
    fn put_together(
        &self,
        hand: &Hand<'_>,
        round: &Round,
        record: &mut Record,
    ) -> Result<Came, String> {
        let pieces = &round.pieces;
        // The first chunk's encoder setup, which all share or don't join.
        let mut setup: Option<Vec<u8>> = None;
        let mut taken = 0;
        let mut index = 0;
        let mut since = Instant::now();
        while index < pieces.count() {
            if self.render.interrupted(self.app) {
                return Err("cancelled".into());
            }
            if hand.line.see_through() {
                return Ok(Came::SeeThrough);
            }
            let Some(made) = hand.line.take(index) else {
                if let Some(claim) = hand.line.claim() {
                    let made = hand.make(&claim);
                    if made == Ok(Made::Yield) {
                        return Ok(Came::Yield);
                    }
                    claim.made(made);
                } else {
                    // A spare has it: it says what came of it, or puts it back.
                    hand.line.wait(Duration::from_millis(200));
                }
                continue;
            };
            let range = pieces.range(index);
            let frames = range.end - range.start;
            let drawn = match made? {
                Made::Wrong(why) => return Ok(Came::Doubted(why)),
                Made::SeeThrough => return Ok(Came::SeeThrough),
                Made::Shot(why) => return Ok(Came::Shot(why)),
                Made::Yield => return Ok(Came::Yield),
                Made::Taken => {
                    taken += frames;
                    0
                }
                Made::There => 0,
                Made::Drawn => frames,
            };
            if let Some(why) = self.apart(round, index)? {
                return Ok(Came::Apart(why));
            }
            if !record.base.is_empty() {
                let now = edit_engine::probe::picture_setup(&pieces.path(index))?;
                if setup.is_some()
                    && setup != now
                    && (0..pieces.count()).any(|at| pieces.taken(at).exists())
                {
                    return Ok(Came::Doubted("they were encoded another way".to_owned()));
                }
                setup = setup.or(now);
            }
            let mut names = prints::kept(&pieces.names(index)).unwrap_or_default();
            names.resize(usize::try_from(frames).unwrap_or(0), 0);
            record.prints.extend(&names);
            round.known.write().add(Drawn {
                video: pieces.path(index),
                prints: names,
                gop: pieces.per,
            });
            index += 1;
            let took = since.elapsed().saturating_sub(hand.held.take());
            since = Instant::now();
            let resume = {
                let mut drawing = self.render.limit.lock();
                drawing.made += drawn;
                drawing.spent += took;
                index < pieces.count() && drawing.checkpoint(took, range.end, self.count)?
            };
            if resume || index < pieces.count() && self.turn.should_yield(self.app) {
                return Ok(Came::Yield);
            }
        }
        if taken > 0 {
            crate::diag::info!(
                "effects",
                "{}: {}: {taken} of its {} frames were drawn before",
                self.render.project,
                self.render.name,
                self.count
            );
        }
        Ok(Came::Whole)
    }

    /// Why chunk `index` isn't one with the chunk before it, when another page drew that and it's not.
    fn apart(&self, round: &Round, index: u64) -> Result<Option<String>, String> {
        let pieces = &round.pieces;
        let seam = pieces.seam(index);
        let Ok(png) = std::fs::read(&seam) else {
            return Ok(None);
        };
        let before = pieces.range(index - 1);
        let last = before.end - before.start - 1;
        let same = prints::looks_like(
            &png,
            &pieces.path(index - 1),
            last,
            &self.rate,
            round.stacked,
        )?;
        let _ = std::fs::remove_file(seam);
        Ok((!same).then(|| format!("frame {}", before.end - 1)))
    }

    fn join(&self, pieces: &Pieces, record: &Record) -> Result<(), String> {
        let joining = Instant::now();
        if let Err(error) = pieces.join(self.app, self.out) {
            // A piece missing or broken after all is read and drawn again, not trusted from memory.
            self.render.start_over(
                self.render.drawn.load(Ordering::Acquire),
                "checking the saved pieces again after joining failed",
            );
            if error == "render chunks used different encoder setups" {
                let _ = std::fs::remove_dir_all(&pieces.dir);
                return Err(format!("ffmpeg: {error}"));
            }
            return Err(error);
        }
        self.render.limit.lock().spent += joining.elapsed();
        if record.prints.iter().any(|print| *print != 0) {
            if let Err(error) = record.write(&self.out.with_extension("prints")) {
                crate::diag::warn!("effects", "its frames' names weren't kept: {error}");
            }
        }
        Ok(())
    }

    fn shoots(&self, why: &str) {
        crate::diag::info!(
            "effects",
            "{}: {} shows more than its canvases ({why}): its frames are shot",
            self.render.project,
            self.render.name
        );
    }

    /// How many spares leave the graphics card a place for other work: each has its own there, for the page if it's
    /// drawn on it (one more at most: a card hung under four Chromes) and for the encoder if it streams into one.
    fn card_room(&self, hardware: bool, reads: bool) -> usize {
        let on_card = self.page.holds_gpu_slot();
        let each = usize::from(on_card) + usize::from(self.streams(hardware, reads));
        if !cfg!(target_os = "linux") || each == 0 {
            return usize::MAX;
        }
        let first = usize::from(on_card) + usize::from(hardware);
        let room = edit_engine::gpu::cap().saturating_sub(1 + first) / each;
        if on_card {
            room.min(1)
        } else {
            room
        }
    }

    /// Whether each page streams into an encoder of its own on the card, for as long as it draws.
    fn streams(&self, hardware: bool, reads: bool) -> bool {
        cfg!(target_os = "linux") && hardware && (reads || self.page.webkit().is_some())
    }

    /// `page` ready to draw.
    fn hand<'a>(&'a self, page: &'a Page, line: &'a Line) -> Hand<'a> {
        Hand {
            of: self,
            page,
            line,
            spare: false,
            hardware: None,
            mail: None,
            last: Cell::new(None),
            held: Cell::default(),
            landed: AtomicU64::new(0),
        }
    }

    /// A spare page's time: opened when there's a place and something left to draw, closed when a place is asked for.
    fn spare(&self, line: &Line, hardware: Option<&[String]>, reads: bool) {
        const LOOK: Duration = Duration::from_secs(1);
        while !line.over() {
            if !line.has_left() || !self.has_room() {
                line.wait(LOOK);
                continue;
            }
            match self.help(line, hardware, reads) {
                Ok(true) => {}
                // No place for it now.
                Ok(false) => line.wait(LOOK),
                Err(error) => {
                    if !line.over() && !self.render.interrupted(self.app) {
                        crate::diag::info!(
                            "effects",
                            "{}: one page fewer draws it: {error}",
                            self.render.name
                        );
                    }
                    return;
                }
            }
        }
    }

    fn has_room(&self) -> bool {
        !self.app.blocks.playing()
            && !self.app.blocks.viewer_busy()
            && self.app.effects.browsers.slots.usage().1 == 0
            && self.app.platform.headroom.headroom().memory.level == crate::memory::Level::Ok
    }

    /// One spare page, open for as long as it may be: whether there was a place for it.
    fn help(&self, line: &Line, hardware: Option<&[String]>, reads: bool) -> Result<bool, String> {
        let Some(another) = self.another else {
            return Ok(false);
        };
        let (own, _slot) = if self.streams(hardware.is_some(), reads) {
            super::hardware(&format!("rendering {}", self.render.name), false)
        } else {
            (hardware.map(<[String]>::to_vec), None)
        };
        // The card has no place for another encoder now.
        if own.as_deref() != hardware {
            return Ok(false);
        }
        let page = match another() {
            Ok(page) => page,
            Err(error) if error == super::NO_PLACE => {
                self.app.effects.looks.release_for_render();
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        let (project, name) = (&self.render.project, &self.render.name);
        let hand = Hand {
            spare: true,
            hardware: own,
            mail: reads
                .then(|| Mailbox::open(self.app, project, name, self.frame))
                .transpose()?,
            ..self.hand(&page, line)
        };
        let mut believed = true;
        while !line.over() {
            if self.app.effects.browsers.slots.usage().1 > 0 {
                return Ok(true);
            }
            if !self.has_room() {
                line.wait(Duration::from_millis(500));
                continue;
            }
            let Some(claim) = line.claim() else {
                line.wait(Duration::from_secs(1));
                continue;
            };
            if believed && !claim.round.named {
                hand.unnamed();
                believed = false;
            }
            match hand.make(&claim) {
                Ok(made) => claim.made(Ok(made)),
                // Asked for its place: the chunk goes back.
                Err(_) if hand.stopped() => return Ok(true),
                // The render's own page draws it, and says what's wrong if it's the effect.
                Err(error) => return Err(error),
            }
        }
        Ok(true)
    }
}

fn chunks_of(root: &Path, variant: &str, stacked: bool) -> PathBuf {
    root.join(format!(
        "{variant}-{}",
        if stacked { "alpha" } else { "plain" }
    ))
}

impl Hand<'_> {
    /// Whether it leaves off in the middle of a chunk.
    pub fn stopped(&self) -> bool {
        self.of.render.interrupted(self.of.app)
            || self.spare && self.of.app.effects.browsers.slots.usage().1 > 0
    }

    /// Before the render's own page draws: whether it gives up its turn instead.
    fn gives_way(&self, pieces: &Pieces, start: u64) -> Result<bool, String> {
        let of = self.of;
        let began = Instant::now();
        let mut play = super::turns::PlayFirst::default();
        while play.waiting(of.app, of.render) {
            if of.render.interrupted(of.app) {
                return Err("cancelled".into());
            }
            if of.turn.should_yield(of.app) {
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        of.render.hold("");
        self.held.set(self.held.get() + began.elapsed());
        // Seen hours ahead, a disk too small for all of it is made room on while the parts that fit are drawn.
        let _ = crate::cache_cleanup::room_to_go_on(of.app, pieces.ahead(start));
        let left = of.count - start;
        room(of.app, &pieces.dir, &of.render.name, of.frame, left)?;
        Ok(false)
    }

    /// The claimed chunk, found, taken or drawn.
    fn make(&self, claim: &Claim<'_>) -> Result<Made, String> {
        let made = self.chunk(&claim.round, claim.index);
        let landed = self.landed.swap(0, Ordering::AcqRel);
        if !matches!(made, Ok(Made::Drawn)) {
            self.of.render.drawn.fetch_sub(landed, Ordering::AcqRel);
        } else if self.spare {
            self.of.render.shared.fetch_add(landed, Ordering::AcqRel);
        }
        made
    }

    fn chunk(&self, round: &Round, index: u64) -> Result<Made, String> {
        let (of, pieces, stacked) = (self.of, &round.pieces, round.stacked);
        let range = pieces.range(index);
        let frames = range.end - range.start;
        // Each piece is read once, not again every time the render takes another turn.
        let path = pieces.path(index);
        if of.render.pieces.lock().contains_key(&path) {
            return Ok(Made::There);
        }
        if pieces.kept(index) {
            of.render.drawn.fetch_add(frames, Ordering::AcqRel);
            of.render.pieces.lock().insert(path, frames);
            return Ok(Made::There);
        }
        if round.named {
            if !self.spare {
                of.render.hold("");
            }
            match self.take(round, index)? {
                Taken::Nowhere => {}
                Taken::Wrong(why) => return Ok(Made::Wrong(why)),
                Taken::Whole => {
                    of.render.drawn.fetch_add(frames, Ordering::AcqRel);
                    of.render.pieces.lock().insert(path, frames);
                    return Ok(Made::Taken);
                }
            }
        }
        if !self.spare && self.gives_way(pieces, range.start)? {
            return Ok(Made::Yield);
        }
        let partial = pieces.partial(index);
        // AVAssetWriter will not replace a partial file left by
        // a stopped helper. Only the atomic chunk path is final.
        let _ = std::fs::remove_file(&partial);
        // Another page draws up to here: what this one has there says whether the two are one.
        let before = index.checked_sub(1);
        let follows = before == self.last.get() || !self.spare && self.last.get().is_none();
        if let (false, Some(_)) = (follows, before) {
            let png = self.shot(range.start - 1)?;
            crate::files::write_atomic(&pieces.seam(index), &png).map_err(|e| e.to_string())?;
        }
        let indexes: Vec<_> = range.clone().collect();
        let encoded = self.piece(&indexes, &partial, stacked)?;
        if of.render.interrupted(of.app) {
            return Err("cancelled".into());
        }
        let (pieces, stacked, made) = match encoded {
            Encoded::Whole => (pieces.clone(), stacked, Made::Drawn),
            Encoded::SeeThrough(_) if stacked => {
                return Err("unexpected restack of a stacked render".into())
            }
            Encoded::SeeThrough(false) => return Ok(Made::SeeThrough),
            Encoded::Shot(why) => return Ok(Made::Shot(why)),
            // Made as all of it will be: it's there when the render starts again.
            Encoded::SeeThrough(true) => {
                let made = pieces.see_through()?;
                let _ = std::fs::rename(pieces.seam(index), made.seam(index));
                (made, true, Made::SeeThrough)
            }
        };
        if !complete(&partial, frames) {
            return Err("ffmpeg: a render chunk is incomplete".into());
        }
        let names = self.names(&indexes);
        if let Some(why) = self.held_wrong(&partial, &names, range.start, stacked)? {
            let _ = std::fs::remove_file(&partial);
            return Ok(Made::Wrong(why));
        }
        let _ = prints::keep(&pieces.names(index), &names);
        let path = pieces.path(index);
        std::fs::rename(partial, &path).map_err(|e| e.to_string())?;
        of.render.pieces.lock().insert(path, frames);
        self.last.set(Some(index));
        Ok(made)
    }

    /// The page names no more of its pictures.
    fn unnamed(&self) {
        let _ = self
            .page
            .evaluate("window.__editPrints?.stop()", Duration::from_secs(10));
    }

    /// Frame `index` drawn in the page, not shot: its name.
    fn name_at(&self, index: u64) -> Result<Print, String> {
        let said =
            crate::browser::sought(self.page, index as f64 / self.of.frame.fps, self.of.waits)?;
        Ok(said.get("print").and_then(name_of).unwrap_or(0))
    }

    /// The names of `indexes`, just drawn in this order by whatever draws here.
    fn names(&self, indexes: &[u64]) -> Vec<Print> {
        let mut names = vec![0; indexes.len()];
        if self.of.base.is_none() {
            return names;
        }
        let said = self
            .page
            .evaluate("window.__editPrints?.take() ?? []", Duration::from_secs(30))
            .unwrap_or_default();
        for one in said.as_array().into_iter().flatten() {
            let (Some(time), Some(name)) = (
                one.get(0).and_then(serde_json::Value::as_f64),
                one.get(1).and_then(name_of),
            ) else {
                continue;
            };
            let index = (time * self.of.frame.fps).round() as u64;
            if let Ok(at) = indexes.binary_search(&index) {
                if let Some(slot) = names.get_mut(at) {
                    *slot = name;
                }
            }
        }
        names
    }

    /// Frame `index` as the page draws it now.
    fn shot(&self, index: u64) -> Result<Vec<u8>, String> {
        crate::browser::seek(self.page, index as f64 / self.of.frame.fps, self.of.waits)?;
        self.shoot()
    }

    /// The page as it is.
    pub fn shoot(&self) -> Result<Vec<u8>, String> {
        let Frame { width, height, .. } = self.of.frame;
        self.page.shot(width, height, 1.0, Duration::from_secs(60))
    }

    /// What frame `index` of the page looks like now, against frame `at` of `video`: why they differ, if they do.
    fn differs(
        &self,
        video: &Path,
        at: u64,
        index: u64,
        stacked: bool,
    ) -> Result<Option<String>, String> {
        let png = self.shot(index)?;
        Ok(
            match prints::looks_like(&png, video, at, &self.of.rate, stacked) {
                Ok(true) => None,
                Ok(false) => Some(format!("frame {index} looks different")),
                Err(error) => Some(format!("frame {index}: {error}")),
            },
        )
    }

    /// Whether one of the frames `video` holds from the one before isn't what the page draws there.
    fn held_wrong(
        &self,
        video: &Path,
        names: &[Print],
        start: u64,
        stacked: bool,
    ) -> Result<Option<String>, String> {
        for at in prints::looked_at(names, &prints::held(names)) {
            let wrong = self.differs(video, at, start + at, stacked)?;
            if wrong.is_some() {
                return Ok(wrong);
            }
        }
        self.names(&[]);
        Ok(None)
    }

    /// Takes chunk `index` from a stretch drawn before whose every frame is named as this one's. The page is asked for
    /// its first, last and middle frames before the rest, so a chunk that changed costs one to three seeks more.
    fn take(&self, round: &Round, index: u64) -> Result<Taken, String> {
        let (pieces, known, stacked) = (&round.pieces, &round.known, round.stacked);
        if known.read().is_empty() {
            return Ok(Taken::Nowhere);
        }
        let range = pieces.range(index);
        let count = range.end - range.start;
        let mut names = vec![0; usize::try_from(count).unwrap_or(0)];
        let ends = [0, count - 1, count / 2];
        let rest = (1..count).filter(|at| !ends.contains(at));
        let mut found = None;
        for at in ends.into_iter().chain(rest) {
            if self.stopped() {
                return Err("cancelled".into());
            }
            let name = self.name_at(range.start + at)?;
            if let Some(slot) = usize::try_from(at).ok().and_then(|at| names.get_mut(at)) {
                *slot = name;
            }
            let found = found.get_or_insert_with(|| known.read().from(name, count));
            known.read().narrow(found, at, name);
            if found.is_empty() {
                self.names(&[]);
                return Ok(Taken::Nowhere);
            }
        }
        self.names(&[]);
        let Some((from, start)) = found.and_then(|found| {
            let (at, start) = found.first().copied()?;
            Some((known.read().get(at)?, start))
        }) else {
            return Ok(Taken::Nowhere);
        };
        let partial = pieces.partial(index);
        let _ = std::fs::remove_file(&partial);
        // A chunk of this render that's the same all through is linked; anything else is cut out.
        let whole = start == 0 && from.prints.len() as u64 == count;
        if !(whole && std::fs::hard_link(&from.video, &partial).is_ok()) {
            if let Err(error) = prints::cut(&from.video, start, count, &self.of.rate, &partial) {
                crate::diag::warn!(
                    "effects",
                    "{}: taking frames drawn before: {error}",
                    self.of.render.name
                );
                return Ok(Taken::Nowhere);
            }
        }
        let every: Vec<u64> = (0..count).collect();
        for at in prints::looked_at(&names, &every) {
            if let Some(why) = self.differs(&partial, at, range.start + at, stacked)? {
                let _ = std::fs::remove_file(&partial);
                return Ok(Taken::Wrong(why));
            }
        }
        self.names(&[]);
        prints::keep(&pieces.names(index), &names).map_err(|e| e.to_string())?;
        std::fs::write(pieces.taken(index), []).map_err(|e| e.to_string())?;
        std::fs::rename(partial, pieces.path(index)).map_err(|e| e.to_string())?;
        Ok(Taken::Whole)
    }

    /// A frame of the chunk is drawn.
    pub fn landed(&self) {
        self.landed.fetch_add(1, Ordering::AcqRel);
        self.of.render.drawn.fetch_add(1, Ordering::AcqRel);
    }

    fn piece(&self, indexes: &[u64], out: &Path, stacked: bool) -> Result<Encoded, String> {
        let hardware = self.hardware.as_deref();
        let said = |see_through| {
            if see_through {
                Encoded::SeeThrough(false)
            } else {
                Encoded::Whole
            }
        };
        if let Some(mail) = &self.mail {
            return pixels::piece(self, mail, indexes, out, stacked);
        }
        let page = self.page;
        let frame = self.of.frame;
        if let Some(helper) = page.webkit().filter(|_| cfg!(target_os = "macos")) {
            let (bitrate, gop) = video_rate(frame, stacked);
            return helper
                .encode(
                    indexes,
                    frame.fps,
                    &self.of.rate,
                    out,
                    stacked,
                    bitrate,
                    gop,
                    self.of.waits.seek,
                    |_| self.webkit_landed(helper),
                )
                .map(said);
        }
        #[cfg(target_os = "linux")]
        if let Some(helper) = page.webkit() {
            match self.stream_piece(helper, indexes, out, stacked, hardware) {
                // A previously installed helper can still draw PNGs.
                Err(error) if error == "unknown op stream-rgba" => {}
                result => return result.map(said),
            }
        }
        let scratch = super::super::Scratch::new(&self.of.app.store.cache_dir(), "effect-chunk-")
            .map_err(|e| e.to_string())?;
        let dir = scratch.path();
        let mut alpha = false;
        // An older helper doesn't say.
        let mut unsaid = false;
        match page.webkit() {
            Some(helper) => {
                helper.frames(indexes, frame.fps, dir, self.of.waits.seek, |landed| {
                    alpha |= landed.alpha.unwrap_or(false);
                    unsaid |= landed.alpha.is_none();
                    self.webkit_landed(helper);
                })?
            }
            None => capture::frames(
                page,
                indexes,
                frame.fps,
                frame.width,
                frame.height,
                dir,
                self.of.waits,
                &|| self.stopped(),
                |drawn, _| {
                    self.landed();
                    alpha |= drawn.alpha;
                },
            )?,
        }
        if self.of.render.interrupted(self.of.app) {
            return Err("cancelled".into());
        }
        let see_through = !stacked
            && (alpha
                || unsaid
                    && indexes.iter().any(|index| {
                        std::fs::read(dir.join(capture::frame_name(*index)))
                            .is_ok_and(|png| capture::png_has_alpha(&png))
                    }));
        let _one =
            (cfg!(target_os = "linux") && hardware.is_some()).then(|| self.line.encoder.lock());
        let stacked = stacked || see_through;
        super::encode_pngs(dir, frame, &self.of.rate, stacked, out, indexes, hardware)?;
        Ok(if see_through {
            Encoded::SeeThrough(true)
        } else {
            Encoded::Whole
        })
    }

    fn webkit_landed(&self, helper: &crate::browser::webkit::WebKitPage) {
        self.landed();
        if self.stopped() {
            helper.close();
        }
    }

    /// Stream the same straight RGBA pixels that FFmpeg decoded from the PNGs.
    #[cfg(target_os = "linux")]
    fn stream_piece(
        &self,
        helper: &crate::browser::webkit::WebKitPage,
        indexes: &[u64],
        out: &Path,
        stacked: bool,
        hardware: Option<&[String]>,
    ) -> Result<bool, String> {
        use std::ffi::CString;
        use std::fs::{File, OpenOptions};
        use std::os::unix::ffi::OsStrExt;
        use std::process::Stdio;
        use std::time::Instant;

        use crate::process::Group;

        let scratch = super::super::Scratch::new(&self.of.app.store.cache_dir(), "effect-stream-")
            .map_err(|e| e.to_string())?;
        let fifo = scratch.path().join("frames.rgba");
        let fifo_c = CString::new(fifo.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
        // SAFETY: fifo_c is a valid NUL-terminated path in this chunk's scratch directory.
        if unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) } != 0 {
            return Err(format!(
                "raw frame pipe: {}",
                std::io::Error::last_os_error()
            ));
        }
        let open_error = |e| format!("raw frame pipe: {e}");
        // A Linux FIFO opened read/write lets us open both dedicated ends without blocking.
        let pair = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&fifo)
            .map_err(open_error)?;
        let reader = File::open(&fifo).map_err(open_error)?;
        let writer = OpenOptions::new()
            .write(true)
            .open(&fifo)
            .map_err(open_error)?;
        drop(pair);
        // Keep only the write end in the server. It prevents EOF before the first frame; if FFmpeg
        // dies, the helper's own write fails instead of filling a pipe with no active reader.
        let log = scratch.path().join("ffmpeg.log");
        let input = [
            "-f".into(),
            "rawvideo".into(),
            "-pix_fmt".into(),
            "rgba".into(),
            "-video_size".into(),
            format!("{}x{}", self.of.frame.width, self.of.frame.height),
            "-framerate".into(),
            self.of.rate.clone(),
            "-i".into(),
            "pipe:0".into(),
        ];
        let argv =
            super::encoder_command(input, self.of.frame, stacked, out, indexes.len(), hardware);
        let mut command = Group::command(&argv).map_err(|e| format!("ffmpeg: {e}"))?;
        command
            .stdin(reader)
            .stdout(Stdio::null())
            .stderr(File::create(&log).map_err(|e| e.to_string())?);
        let mut encoder = Group::spawn(command).map_err(|e| format!("ffmpeg: {e}"))?;
        let drawn = helper.stream_rgba(
            indexes,
            self.of.frame.fps,
            &fifo,
            self.of.waits.seek,
            !stacked,
            |_| {
                self.webkit_landed(helper);
            },
        );
        drop(writer);
        if self.of.render.interrupted(self.of.app) {
            return Err("cancelled".into());
        }
        if matches!(drawn, Ok(true)) {
            return Ok(true);
        }
        if let Err(error) = &drawn {
            if !error.starts_with("raw pipe open failed:") && !error.contains("raw write failed:") {
                return Err(error.clone());
            }
        }
        // Once the helper has closed its writer, only FFmpeg's remaining frames and MP4 trailer are pending.
        let status = encoder
            .wait_until(Instant::now() + crate::browser::webkit::QUIET)
            .map_err(|e| format!("ffmpeg: {e}"))?
            .ok_or("ffmpeg: timed out finishing a streamed chunk")?;
        if !status.success() {
            let stderr = std::fs::read_to_string(log).unwrap_or_default();
            return Err(format!(
                "ffmpeg: {}",
                crate::process::last_line(&stderr, "it stopped")
            ));
        }
        drawn
    }
}

/// A name as the page writes it: 16 hex digits.
fn name_of(said: &serde_json::Value) -> Option<Print> {
    u64::from_str_radix(said.as_str()?, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_end_at_keyframes_even_at_4k_and_keep_a_short_tail() {
        let frame = Frame {
            width: 1920,
            height: 1080,
            fps: 30.,
        };
        assert_eq!(chunk_frames(frame), 60);
        assert_eq!(render_bytes(frame, 120), render_bytes(frame, 30 * 60 * 60));
        assert!((350_000_000..450_000_000).contains(&render_bytes(frame, 360)));
        assert_eq!(chunk_frames(Frame { fps: 25., ..frame }), 52);
        assert_eq!(render_bytes(frame, 1), 3_328_128);
        assert_eq!(
            chunk_frames(Frame {
                width: 3840,
                height: 2160,
                ..frame
            }),
            15
        );
        let pieces = Pieces {
            dir: PathBuf::new(),
            frames: 123,
            per: 60,
        };
        assert_eq!(pieces.count(), 3);
        assert_eq!(pieces.range(2), 120..123);
    }

    #[test]
    fn restart_keeps_finished_chunks_and_rebuilds_only_the_missing_tail() {
        if edit_engine::util::ffmpeg_command()
            .arg("-version")
            .output()
            .is_err()
        {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let dir = home.path();
        let frame = Frame {
            width: 64,
            height: 48,
            fps: 30.,
        };
        let png = edit_engine::render::encode_png(&edit_engine::render::RgbaImage {
            width: 64,
            height: 48,
            pixels: vec![255; 64 * 48 * 4],
        })
        .unwrap();
        for i in 0..4 {
            std::fs::write(dir.join(capture::frame_name(i)), &png).unwrap();
        }
        let fresh = || Pieces {
            dir: dir.to_owned(),
            frames: 4,
            per: 3,
        };
        super::super::encode_pngs(dir, frame, "30", false, &fresh().path(0), &[0, 1, 2], None)
            .unwrap();
        std::fs::write(dir.join("piece.partial.mp4"), b"stopped").unwrap();
        let resumed = fresh();
        assert!(resumed.kept(0));
        assert!(!resumed.kept(1));
        super::super::encode_pngs(dir, frame, "30", false, &resumed.path(1), &[3], None).unwrap();
        let out = dir.join("render.mp4");
        // What's still to come goes by the parts there are: the second one, and both again as they're joined.
        let first = std::fs::metadata(resumed.path(0)).unwrap().len();
        assert_eq!(resumed.ahead(3), first * 3);
        assert_eq!(resumed.ahead(0), 0);
        let app = App::open(&crate::Config::new(dir.join("home"))).unwrap();
        resumed.join(&app, &out).unwrap();
        assert!(complete(&out, 4));
    }
}
