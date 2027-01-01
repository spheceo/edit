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
//! When a whole Linux software chunk needs screenshots with transparency,
//! the same bounded pipe carries the PNGs. FFmpeg decodes each just once.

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
    frame: Frame,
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
            frame,
            from: Mutex::new(from),
        })
    }

    fn picture(&self, index: u64) -> Result<Bytes, String> {
        let ends = Instant::now() + ARRIVES;
        let from = self.from.lock();
        loop {
            let left = ends.saturating_duration_since(Instant::now());
            match from.recv_timeout(left) {
                Ok((at, picture)) if at == index => {
                    let size = self.frame.width as usize * self.frame.height as usize * 4;
                    if picture.len() == size {
                        return Ok(picture);
                    }
                    return unpack_rows(self.frame, &picture)
                        .ok_or_else(|| "invalid canvas rows".to_string());
                }
                // One a stopped chunk never came to.
                Ok(_) => {}
                Err(_) => return Err(format!("its page's picture {index} never came")),
            }
        }
    }
}

/// Expand only the frame asked for on the encoder thread. The render owns both dimensions.
/// Each row carries a four-byte RGBA margin colour, two little-endian u16s (offset, length)
/// and exactly that many RGBA pixels. Rows can never write into their neighbours.
fn unpack_rows(frame: Frame, bytes: &[u8]) -> Option<Bytes> {
    let width = usize::from(u16::try_from(frame.width).ok()?);
    let height = frame.height as usize;
    let size = (width * 4).checked_mul(height)?;
    if width == 0 || bytes.len() >= size || bytes.len() < height.checked_mul(8)?.checked_add(4)? {
        return None;
    }
    let mut packed = bytes.strip_prefix(b"EGR1")?;
    let mut whole = vec![0; size];
    for row in whole.chunks_exact_mut(width * 4) {
        let (&colour, rest) = packed.split_first_chunk::<4>()?;
        let (&offset, rest) = rest.split_first_chunk::<2>()?;
        let (&length, rest) = rest.split_first_chunk::<2>()?;
        let start = usize::from(u16::from_le_bytes(offset));
        let count = usize::from(u16::from_le_bytes(length));
        let (pixels, next) = rest.split_at_checked(count * 4)?;
        let (left, other) = row.split_at_mut_checked(start * 4)?;
        let (part, right) = other.split_at_mut_checked(count * 4)?;
        if colour != [0; 4] {
            for edge in [left, right] {
                edge.as_chunks_mut::<4>().0.fill(colour);
            }
        }
        part.copy_from_slice(pixels);
        packed = next;
    }
    packed.is_empty().then(|| Bytes::from(whole))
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
    let compact = cfg!(target_os = "linux") && hand.hardware.is_none();
    let expression = format!(
        "Promise.resolve({}).then((said) => window.__editPixels.send(said, {again}, {}, {}, \"{}{index}\", {map}, {compact}))",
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
    mail: Option<&Mailbox<'_>>,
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
                let frame = if let Some(mail) = mail {
                    let said = ask(hand, mail, index, at == 0 || last)?;
                    match said.dom {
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
                    }
                } else {
                    let time = index as f64 / of.frame.fps;
                    let said = crate::browser::sought(hand.page, time, of.waits)?;
                    if at != 0 && said.is_true("same") {
                        Next::Same
                    } else {
                        Next::Screen(hand.shoot()?)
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

fn pipe_input(frame: Frame, rate: &str, pngs: bool) -> Vec<String> {
    let mut input = if pngs {
        vec![
            "-f".into(),
            "image2pipe".into(),
            "-c:v".into(),
            "png".into(),
        ]
    } else {
        vec![
            "-f".into(),
            "rawvideo".into(),
            "-pix_fmt".into(),
            "rgba".into(),
            "-video_size".into(),
            format!("{}x{}", frame.width, frame.height),
        ]
    };
    input.extend(["-framerate", rate, "-i", "pipe:0"].map(str::to_owned));
    input
}

/// Writes the frames to FFmpeg as they come.
fn encode(
    of: &Capture<'_>,
    mail: Option<&Mailbox<'_>>,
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
    let pngs = mail.is_none();
    crate::reject_if(pngs && !stacked, "plain pictures still need an alpha check")?;
    let input = pipe_input(frame, &of.rate, pngs);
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
                before = mail.ok_or("a canvas without a mailbox")?.picture(index)?;
                if let Some(shot) = shot {
                    if !alike(&before, &shot, frame)? {
                        return Ok(Ended::Apart(index));
                    }
                }
            }
            Next::Screen(png) if pngs => {
                crate::reject_if(
                    crate::browser::capture::png_size(&png) != Some((frame.width, frame.height)),
                    "screenshot changed size",
                )?;
                before = Bytes::from(png);
            }
            Next::Screen(png) => {
                let (w, h, pixels) = crate::browser::capture::png_rgba(&png)?;
                crate::reject_if(
                    (w, h) != (frame.width, frame.height),
                    "map frame changed size",
                )?;
                before = Bytes::from(pixels);
            }
            Next::Same => crate::reject_if(before.is_empty(), "no preceding frame")?,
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

#[cfg(test)]
mod wire_tests {
    use super::*;

    #[test]
    fn a_pipe_keeps_the_same_stacked_picture_clock_and_last_frame_as_numbered_pngs() {
        let work = tempfile::tempdir().unwrap();
        let dir = work.path();
        let frame = Frame {
            width: 64,
            height: 48,
            fps: 30_000. / 1001.,
        };
        let rate = "30000/1001";
        let indexes = [32, 33, 34, 35, 36];
        let mut frames = Vec::new();
        for (&index, a) in indexes.iter().zip([255, 255, 254, 0, 120]) {
            let png = edit_engine::render::encode_png(&edit_engine::render::RgbaImage {
                width: 64,
                height: 48,
                pixels: [90, 40, 244, a].repeat(64 * 48),
            })
            .unwrap();
            std::fs::write(dir.join(crate::browser::capture::frame_name(index)), &png).unwrap();
            frames.extend(png);
        }
        let old = dir.join("numbered.mp4");
        super::super::encode_pngs(dir, frame, rate, true, &old, &indexes, None).unwrap();
        let new = dir.join("pipe.mp4");
        let argv = super::super::encoder_command(
            pipe_input(frame, rate, true),
            frame,
            true,
            &new,
            indexes.len(),
            None,
        );
        let (reader, mut writer) = std::io::pipe().unwrap();
        let mut command = Group::command(&argv).unwrap();
        command.stdin(reader);
        let mut child = Group::spawn(command).unwrap();
        writer.write_all(&frames).unwrap();
        drop(writer);
        assert!(child
            .wait_until(Instant::now() + Duration::from_secs(30))
            .unwrap()
            .unwrap()
            .success());
        assert!(super::super::chunks::complete(&new, 5));
        assert!(std::fs::read(old).unwrap() == std::fs::read(new).unwrap());
    }

    #[test]
    fn exact_margins_and_alpha_even_when_the_row_is_solid() {
        let frame = Frame {
            width: 8,
            height: 3,
            fps: 30.0,
        };
        let mut data = Vec::from(*b"EGR1");
        data.extend([9, 2, 13, 51, 2, 0, 1, 0, 76, 42, 8, 150]);
        data.extend([0, 0, 0, 0, 8, 0, 0, 0]);
        data.extend([1, 2, 3, 4, 7, 0, 1, 0, 67, 88, 9, 0]);
        let mut expected = [9, 2, 13, 51].repeat(8);
        expected[8..12].copy_from_slice(&[76, 42, 8, 150]);
        expected.extend([0; 32]);
        expected.extend([1, 2, 3, 4].repeat(7));
        expected.extend([67, 88, 9, 0]);
        assert_eq!(
            unpack_rows(frame, &data).as_deref(),
            Some(expected.as_slice())
        );

        for n in 0..data.len() {
            assert!(unpack_rows(frame, &data[..n]).is_none());
        }
        for (offset, change) in [(1, 0), (8, 8), (9, 255), (10, 7), (11, 1), (20, 9)] {
            let mut bad = data.clone();
            bad[offset] = change;
            assert!(unpack_rows(frame, &bad).is_none());
        }
        data.extend([1; 4]);
        assert!(unpack_rows(frame, &data).is_none());
        for width in [0, 1, 65536, u32::MAX] {
            assert!(unpack_rows(Frame { width, ..frame }, &data).is_none());
        }
    }
}
