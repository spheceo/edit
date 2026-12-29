//! A render's frames read from its page's canvases (`effect_pixels.html`) instead of shot by the browser. Most effects
//! are a canvas and nothing else, and a browser's screenshot of one took 90 of the 165 ms a full-size frame took: what
//! it draws is composited, read back, made a PNG, and read again here. The page hands its pixels to Edit as they are,
//! sends one frame while it draws the next, and they're written to the encoder as they come.
//!
//! The page itself says whether it shows only canvases, from what its elements are, and that's never taken at its word:
//! each time they change, and on each chunk's first and last frame, the browser's own picture of the same moment is held
//! against what was read (`alike`). One that differs, or a page whose elements change too often for this to be any
//! quicker, and the render is drawn from screenshots, all of it (`SHOT`).
//! On a map page we never reuse a picture. A full-frame 2D overlay can be
//! read between map views. Every other frame goes through Chrome's capture.

use crate::fields::Fields as _;
use std::collections::HashSet;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use parking_lot::Mutex;

use super::chunks::{Capture, Encoded, Hand};
use crate::effects::{Frame, PIXELS};
use crate::process::Group;
use crate::App;

/// In a render's page after the runtime, ahead of what names its pictures.
pub const SCRIPT: &str = include_str!("../effect_pixels.html");
/// In a render's chunks: its page shows something its canvases don't.
pub(super) const SHOT: &str = "shot";
/// How long a picture may take from the page to here once it's sent.
const ARRIVES: Duration = Duration::from_secs(60);
/// A colour or alpha of the same pixel read both ways, of 255 and as it's seen (over black): the two round a
/// see-through colour differently.
const APART_MOST: u8 = 2;

/// Where one page's pictures arrive.
pub(super) struct Mailbox<'a> {
    app: &'a App,
    key: String,
    address: String,
    from: Mutex<mpsc::Receiver<(u64, Bytes)>>,
}

impl<'a> Mailbox<'a> {
    pub fn open(app: &'a App, project: &str, name: &str, frame: Frame) -> Result<Self, String> {
        let mut random = [0_u8; 16];
        getrandom::fill(&mut random)
            .map_err(|error| format!("no key for its pictures: {error}"))?;
        let key: String = crate::ids::hex(&random);
        let (to, from) = mpsc::channel();
        let size = frame.width as usize * frame.height as usize * 4;
        app.effects.served.open_pixels(&key, size, to);
        Ok(Self {
            app,
            address: format!("{}{PIXELS}/{key}/", app.effects.address_of(project, name)),
            key,
            from: Mutex::new(from),
        })
    }

    fn picture(&self, index: u64) -> Result<Bytes, String> {
        let ends = Instant::now() + ARRIVES;
        let from = self.from.lock();
        loop {
            let left = ends.saturating_duration_since(Instant::now());
            match from.recv_timeout(left) {
                Ok((at, picture)) if at == index => return Ok(picture),
                // One a stopped chunk never came to.
                Ok(_) => {}
                Err(_) => return Err(format!("its page's picture {index} never came")),
            }
        }
    }
}

impl Drop for Mailbox<'_> {
    fn drop(&mut self) {
        self.app.effects.served.close_pixels(&self.key);
    }
}

/// What the page said of a frame it was asked for.
struct Said {
    /// It's the frame before it.
    same: bool,
    /// What its elements were as it was read, or why it wasn't.
    dom: Result<String, String>,
}

/// Frame `index` drawn in the hand's page and on its way here. `again`: even if it's the picture before it.
fn ask(hand: &Hand<'_>, mail: &Mailbox<'_>, index: u64, again: bool) -> Result<Said, String> {
    let Capture { frame, waits, .. } = hand.of;
    let time = index as f64 / frame.fps;
    let map = hand.of.another.is_none();
    let again = again || map;
    let expression = format!(
        "Promise.resolve({}).then((said) => window.__editPixels.send(said, {again}, {}, {}, \"{}{index}\", {map}))",
        crate::browser::seek_expression(time),
        frame.width,
        frame.height,
        mail.address,
    );
    let said = crate::browser::answered(hand.page, &expression, time, *waits)?;
    let word = |key: &str| said.owned_string(key);
    Ok(Said {
        same: !again && said.is_true("same"),
        dom: word("dom").ok_or_else(|| word("why").unwrap_or_default()),
    })
}

/// Why the page's frame in the middle can't be read, or isn't what the browser shows. None: it can.
pub(super) fn unreadable(hand: &Hand<'_>, mail: &Mailbox<'_>) -> Result<Option<String>, String> {
    if hand.of.another.is_none() {
        // Seeking to the middle here could trigger a second, unrelated
        // camera's tile requests. Check the first canvas we read in piece.
        let Frame { width, height, .. } = hand.of.frame;
        let probe = format!("window.__editPixels?.single({width}, {height})");
        let layout = hand.page.evaluate(&probe, Duration::from_secs(10))?;
        return Ok((!layout.is_string()).then(|| "a visible map".to_owned()));
    }
    let index = hand.of.count / 2;
    if let Err(why) = ask(hand, mail, index, true)?.dom {
        return Ok(Some(why));
    }
    let shot = hand.shoot()?;
    let same = alike(&mail.picture(index)?, &shot, hand.of.frame)?;
    Ok((!same).then(|| format!("frame {index}")))
}

/// Whether the pixels read from a page are those of its picture `png`.
fn alike(read: &[u8], png: &[u8], frame: Frame) -> Result<bool, String> {
    let (width, height, shown) = crate::browser::capture::png_rgba(png)?;
    if (width, height) != (frame.width, frame.height) || shown.len() != read.len() {
        return Ok(false);
    }
    let over = |colour: u8, alpha: u8| {
        u8::try_from((u16::from(colour) * u16::from(alpha) + 127) / 255).unwrap_or(u8::MAX)
    };
    let (read, _) = read.as_chunks::<4>();
    let (shown, _) = shown.as_chunks::<4>();
    Ok(read.iter().zip(shown).all(|(one, two)| {
        if one == two {
            return true;
        }
        let ([r, g, b, a], [red, green, blue, alpha]) = (one, two);
        a.abs_diff(*alpha) <= APART_MOST
            && [(r, red), (g, green), (b, blue)]
                .iter()
                .all(|(one, two)| over(**one, *a).abs_diff(over(**two, *alpha)) <= APART_MOST)
    }))
}

/// A frame for the encoder.
enum Next {
    /// The one before it.
    Same,
    /// The page shows more than the canvas at this time.
    Screen(Vec<u8>),
    /// Read from the page, and the browser's picture of it when the two are held against each other.
    Read(u64, Option<Vec<u8>>),
}

enum Ended {
    Whole,
    SeeThrough,
    /// The two weren't the same.
    Apart(u64),
}

/// Frames `indexes` of the hand's page read and encoded into `out`. `Encoded::Shot`: they have to be shot.
pub(super) fn piece(
    hand: &Hand<'_>,
    mail: &Mailbox<'_>,
    indexes: &[u64],
    out: &Path,
    stacked: bool,
) -> Result<Encoded, String> {
    // A few checks a chunk cost little; one every few frames costs more than it saves.
    let most = 4 + indexes.len() / 8;
    let mut held: HashSet<String> = HashSet::new();
    let mut checks = 0;
    let (next, frames) = mpsc::sync_channel::<Next>(2);
    let (of, hardware) = (hand.of, hand.hardware.clone());
    let (ended, asked) = std::thread::scope(|scope| {
        let encoder = scope.spawn(move || {
            encode(
                of,
                mail,
                &frames,
                indexes.len(),
                out,
                stacked,
                hardware.as_deref(),
            )
        });
        let mut draw = || -> Result<Option<String>, String> {
            for (at, &index) in indexes.iter().enumerate() {
                crate::reject_if(hand.stopped(), "cancelled")?;
                let last = at + 1 == indexes.len();
                let said = ask(hand, mail, index, at == 0 || last)?;
                let frame = match said.dom {
                    _ if said.same => Next::Same,
                    Err(_) if of.another.is_none() => Next::Screen(hand.shoot()?),
                    Err(why) => return Ok(Some(why)),
                    Ok(dom) => {
                        let shot = if held.contains(&dom) && !last {
                            None
                        } else {
                            checks += 1;
                            if checks > most {
                                return Ok(Some("elements that keep changing".to_owned()));
                            }
                            held.insert(dom);
                            Some(hand.shoot()?)
                        };
                        Next::Read(index, shot)
                    }
                };
                // The encoder ended early: it says why.
                if next.send(frame).is_err() {
                    return Ok(None);
                }
                hand.landed();
            }
            Ok(None)
        };
        let asked = draw();
        drop(next);
        let ended = encoder
            .join()
            .unwrap_or_else(|_| Err("its encoder's thread crashed".to_owned()));
        (ended, asked)
    });
    if let Some(why) = asked? {
        return Ok(Encoded::Shot(why));
    }
    Ok(match ended? {
        Ended::Whole => Encoded::Whole,
        Ended::SeeThrough => Encoded::SeeThrough(false),
        Ended::Apart(index) => Encoded::Shot(format!("frame {index}")),
    })
}

/// Writes the frames to FFmpeg as they come.
fn encode(
    of: &Capture<'_>,
    mail: &Mailbox<'_>,
    frames: &mpsc::Receiver<Next>,
    count: usize,
    out: &Path,
    stacked: bool,
    hardware: Option<&[String]>,
) -> Result<Ended, String> {
    let frame = of.frame;
    let scratch = crate::effects::Scratch::new(&of.app.store.cache_dir(), "effect-stream-")
        .map_err(|e| e.to_string())?;
    let log = scratch.path().join("ffmpeg.log");
    let input = [
        "-f".into(),
        "rawvideo".into(),
        "-pix_fmt".into(),
        "rgba".into(),
        "-video_size".into(),
        format!("{}x{}", frame.width, frame.height),
        "-framerate".into(),
        of.rate.clone(),
        "-i".into(),
        "pipe:0".into(),
    ];
    let argv = super::encoder_command(input, frame, stacked, out, count, hardware);
    let failed = |error: std::io::Error| format!("ffmpeg: {error}");
    let (reader, mut writer) = std::io::pipe().map_err(failed)?;
    let mut command = Group::command(&argv).map_err(failed)?;
    command
        .stdin(reader)
        .stdout(Stdio::null())
        .stderr(File::create(&log).map_err(failed)?);
    let mut encoder = Group::spawn(command).map_err(failed)?;
    let said = || {
        let stderr = std::fs::read_to_string(&log).unwrap_or_default();
        format!(
            "ffmpeg: {}",
            crate::process::last_line(&stderr, "it stopped")
        )
    };
    let mut before = Bytes::new();
    let mut written = 0;
    while let Ok(next) = frames.recv() {
        let changed = !matches!(next, Next::Same);
        match next {
            Next::Read(index, shot) => {
                before = mail.picture(index)?;
                if let Some(shot) = shot {
                    if !alike(&before, &shot, frame)? {
                        return Ok(Ended::Apart(index));
                    }
                }
            }
            Next::Screen(png) => {
                let (w, h, pixels) = crate::browser::capture::png_rgba(&png)?;
                crate::reject_if(
                    (w, h) != (frame.width, frame.height),
                    "map frame changed size",
                )?;
                before = Bytes::from(pixels);
            }
            Next::Same => {}
        }
        if changed
            && !stacked
            && before
                .as_chunks::<4>()
                .0
                .iter()
                .any(|[.., alpha]| *alpha < 255)
        {
            return Ok(Ended::SeeThrough);
        }
        writer.write_all(&before).map_err(|_| said())?;
        written += 1;
    }
    drop(writer);
    crate::reject_if(written < count, "cancelled")?;
    let status = encoder
        .wait_until(Instant::now() + crate::browser::webkit::QUIET)
        .map_err(failed)?
        .ok_or("ffmpeg: timed out finishing a chunk")?;
    if !status.success() {
        return Err(said());
    }
    Ok(Ended::Whole)
}
