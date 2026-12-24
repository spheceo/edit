//! Frames drawn once. A render's page names each picture as it's sought (`effect_prints.html`), and one named like a
//! picture already drawn isn't drawn again:
//! - a frame that holds still is the frame before it, so a title that stands for six seconds is one picture;
//! - a chunk whose frames are all named like a stretch of the effect's last render, or of this one, is that stretch, cut
//!   out as it was encoded. The agent changes one line of a scene and the rest of it isn't drawn again.
//!
//! The names of a finished render's frames are kept beside it (`<name>-<key>.prints`).
//!
//! A name is never taken at its word: two frames of every chunk made this way are shot from the page as it is now and
//! held against the chunk's own pictures (`looked_at`, `looks_like`). One that differs ends it for this effect version:
//! every chunk made this way goes and the render draws all of its frames, as it did before.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::effects::{code_name, fingerprint, Effects, Frame, RENDERER};
use crate::store::Store;
use crate::App;

const SCRIPT: &str = include_str!("../effect_prints.html");
/// A frame's name; 0 is a frame that couldn't be named, which is like no other.
pub(super) type Print = u64;
/// The most renders before this one looked at.
const EARLIER_MOST: usize = 2;

/// The script that names a page's pictures, with what's in each file of its folder.
pub fn script(effects: &Effects, dir: &Path) -> String {
    let mut files = serde_json::Map::new();
    let mut moving = Vec::new();
    for (path, size, _) in super::super::files_in(dir).unwrap_or_default() {
        // Its code says what it does by what it draws.
        if code_name(&path) {
            continue;
        }
        if moves(&dir.join(&path), size) {
            moving.push(path);
        } else if let Ok(sha256) = effects.content_of(&dir.join(&path)) {
            files.insert(path, sha256.into());
        }
    }
    let json = |value: &serde_json::Value| value.to_string().replace('<', "\\u003c");
    SCRIPT
        .replacen("/*FILES*/ {}", &json(&files.into()), 1)
        .replacen("/*MOVING*/ []", &json(&moving.into()), 1)
}

/// Whether a picture plays by itself (a GIF, an animated WebP, PNG or SVG), so its file doesn't say what it shows.
fn moves(path: &Path, size: u64) -> bool {
    let kind = path
        .extension()
        .map(|kind| kind.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let marks: &[&[u8]] = match kind.as_str() {
        "gif" | "apng" => return true,
        "webp" => &[b"ANIM"],
        "png" => &[b"acTL"],
        "svg" => &[b"<animate", b"<set", b"@keyframes", b"<script"],
        _ => return false,
    };
    // A WebP's and a PNG's own say so ahead of their pictures.
    let head = if kind == "svg" { size } else { 64 << 10 };
    let mut start = Vec::new();
    let read = std::fs::File::open(path).and_then(|file| {
        std::io::Read::read_to_end(&mut std::io::Read::take(file, head), &mut start)
    });
    read.is_err()
        || marks
            .iter()
            .any(|mark| start.windows(mark.len()).any(|bytes| bytes == *mark))
}

/// What every frame of a render is drawn with besides its page: pictures of another aren't the same ones.
pub(super) fn base(
    effects: &Effects,
    store: &Store,
    project: &str,
    dir: &Path,
    frame: Frame,
) -> String {
    fingerprint(&[
        RENDERER.as_str(),
        SCRIPT,
        &frame.key_text(),
        &effects.render_inputs(store, project, dir),
    ])
}

/// What a finished render says of its frames.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Record {
    pub base: String,
    /// The browser and encoder it was made by.
    pub kind: String,
    pub stacked: bool,
    /// Frames from one keyframe to the next.
    pub gop: u64,
    #[serde(skip)]
    pub prints: Vec<Print>,
}

impl Record {
    pub fn write(&self, path: &Path) -> std::io::Result<()> {
        let mut out = serde_json::to_vec(self)?;
        out.push(b'\n');
        out.extend(self.prints.iter().flat_map(|print| print.to_le_bytes()));
        crate::files::write_atomic(path, &out)
    }

    pub fn read(path: &Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        let end = bytes.iter().position(|byte| *byte == b'\n')?;
        let mut record: Self = serde_json::from_slice(bytes.get(..end)?).ok()?;
        record.prints = unpacked(bytes.get(end + 1..)?);
        Some(record)
    }
}

fn unpacked(bytes: &[u8]) -> Vec<Print> {
    let (whole, _) = bytes.as_chunks::<8>();
    whole.iter().map(|one| u64::from_le_bytes(*one)).collect()
}

pub(super) fn keep(path: &Path, prints: &[Print]) -> std::io::Result<()> {
    let bytes: Vec<u8> = prints
        .iter()
        .flat_map(|print| print.to_le_bytes())
        .collect();
    crate::files::write_atomic(path, &bytes)
}

pub(super) fn kept(path: &Path) -> Option<Vec<Print>> {
    std::fs::read(path).ok().map(|bytes| unpacked(&bytes))
}

/// A video whose frames are named: an earlier render, or a chunk of this one.
pub(super) struct Drawn {
    pub video: PathBuf,
    pub prints: Vec<Print>,
    pub gop: u64,
}

/// Everything there is to take a chunk from.
#[derive(Default)]
pub(super) struct Known {
    all: Vec<Arc<Drawn>>,
    /// Where each picture a stretch could start at is.
    starts: HashMap<Print, Vec<(usize, u64)>>,
}

impl Known {
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    pub fn add(&mut self, drawn: Drawn) {
        let at = self.all.len();
        let every = usize::try_from(drawn.gop.max(1)).unwrap_or(1);
        for (index, print) in drawn.prints.iter().enumerate().step_by(every) {
            if *print != 0 {
                self.starts
                    .entry(*print)
                    .or_default()
                    .push((at, index as u64));
            }
        }
        self.all.push(Arc::new(drawn));
    }

    /// The stretches `count` frames long that start with `print`.
    pub fn from(&self, print: Print, count: u64) -> Vec<(usize, u64)> {
        let mut found = self.starts.get(&print).cloned().unwrap_or_default();
        found.retain(|(at, start)| {
            self.all
                .get(*at)
                .is_some_and(|one| start + count <= one.prints.len() as u64)
        });
        found
    }

    /// Keeps the stretches whose frame `offset` is `print`.
    pub fn narrow(&self, found: &mut Vec<(usize, u64)>, offset: u64, print: Print) {
        found.retain(|(at, start)| {
            print != 0
                && self
                    .all
                    .get(*at)
                    .and_then(|one| one.prints.get(usize::try_from(start + offset).ok()?))
                    == Some(&print)
        });
    }

    pub fn get(&self, at: usize) -> Option<Arc<Drawn>> {
        self.all.get(at).cloned()
    }
}

/// The effect's renders before this one that were drawn as this one is.
pub(super) fn earlier(app: &App, project: &str, name: &str, like: &Record) -> Vec<Drawn> {
    let dir = super::renders_dir(app, project);
    let prefix = format!("{name}-");
    let mut found: Vec<(std::time::SystemTime, PathBuf, String)> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let file = entry.file_name().to_string_lossy().into_owned();
            let key = file.strip_prefix(&prefix)?.strip_suffix(".prints")?;
            let at = entry.metadata().and_then(|meta| meta.modified()).ok()?;
            (key.len() == 12).then(|| (at, entry.path(), key.to_owned()))
        })
        .collect();
    found.sort();
    let live = app.store.get(project);
    found
        .into_iter()
        .rev()
        .take(EARLIER_MOST)
        .filter_map(|(_, path, key)| {
            let record = Record::read(&path)?;
            if (&record.base, &record.kind, record.gop) != (&like.base, &like.kind, like.gop)
                || record.stacked != like.stacked
            {
                return None;
            }
            // A cloud project's render lives by its upload's name.
            let video = Some(path.with_extension("mp4"))
                .filter(|video| video.is_file())
                .or_else(|| {
                    let live = live.as_ref()?;
                    let placed = live.project.media.iter().find(|media| {
                        media.effect.as_deref() == Some(name)
                            && media.effect_key.as_deref() == Some(key.as_str())
                    })?;
                    Some(PathBuf::from(&placed.path)).filter(|video| video.is_file())
                })?;
            super::chunks::complete(&video, record.prints.len() as u64).then_some(Drawn {
                video,
                prints: record.prints,
                gop: record.gop,
            })
        })
        .collect()
}

/// Whether the effect's last render was stacked: one drawn as it was starts so too, or none of it fits.
pub(super) fn was_stacked(app: &App, project: &str, name: &str, base: &str, kind: &str) -> bool {
    let stacked = Record {
        base: base.to_owned(),
        kind: kind.to_owned(),
        stacked: true,
        ..Record::default()
    };
    let dir = super::renders_dir(app, project);
    let prefix = format!("{name}-");
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let file = entry.file_name().to_string_lossy().into_owned();
            file.starts_with(&prefix) && file.ends_with(".prints")
        })
        .filter_map(|entry| {
            let at = entry.metadata().and_then(|meta| meta.modified()).ok()?;
            Some((at, entry.path()))
        })
        .max()
        .and_then(|(_, path)| Record::read(&path))
        .is_some_and(|last| {
            (last.base, last.kind, last.stacked) == (stacked.base, stacked.kind, stacked.stacked)
        })
}

/// `count` frames of `from` from its keyframe `start`, as they are, into `out`.
pub(super) fn cut(
    from: &Path,
    start: u64,
    count: u64,
    rate: &str,
    out: &Path,
) -> Result<(), String> {
    let (over, under) = rate_of(rate)?;
    // A quarter of a frame in: the seek lands on the keyframe at or before it.
    let at = (start as f64 + 0.25) * under / over;
    let mut argv = vec![crate::config::tool("ffmpeg").to_string_lossy().into_owned()];
    argv.extend(["-hide_banner", "-loglevel", "error", "-y", "-ss"].map(str::to_owned));
    argv.extend([format!("{at:.6}"), "-i".to_owned()]);
    argv.push(from.to_string_lossy().into_owned());
    argv.extend(["-frames:v".to_owned(), count.to_string()]);
    argv.extend(["-c", "copy", "-an", "-bsf:v"].map(str::to_owned));
    argv.push(format!(
        "setts=ts=N*{under}/{over}/TB:duration={under}/{over}/TB"
    ));
    argv.extend(["-movflags", "+faststart", "-f", "mp4"].map(str::to_owned));
    argv.push(out.to_string_lossy().into_owned());
    let done =
        crate::process::run(&argv, Duration::from_secs(120)).map_err(|error| error.to_string())?;
    if !done.status.success() || !super::chunks::complete(out, count) {
        let _ = std::fs::remove_file(out);
        return Err(crate::process::last_line(
            &done.stderr_text(),
            "it came out short",
        ));
    }
    Ok(())
}

fn rate_of(rate: &str) -> Result<(f64, f64), String> {
    let (over, under) = rate.split_once('/').unwrap_or((rate, "1"));
    match (over.parse(), under.parse()) {
        (Ok(over), Ok(under)) if over > 0.0 && under > 0.0 => Ok((over, under)),
        _ => Err(format!("a rate of {rate}")),
    }
}

/// A picture is looked at in cells this many pixels square: a letter of a title.
const CELL: usize = 30;
/// How far a cell's average may be from the drawn one's, of 255. Encoding moved none by more than 8 (small neon words on
/// black), and most by 3 or less, from 360p to 4K.
const CELL_MOST: u8 = 10;

/// Whether frame `index` of `video` shows `png`, as the page has it now.
pub(super) fn looks_like(
    png: &[u8],
    video: &Path,
    index: u64,
    rate: &str,
    stacked: bool,
) -> Result<bool, String> {
    let (width, height, pixels) = crate::browser::capture::png_rgba(png)?;
    let drawn = as_encoded(&pixels, stacked);
    let down = height * if stacked { 2 } else { 1 };
    let (over, under) = rate_of(rate)?;
    let at = (index as f64 - 0.5).max(0.0) * under / over;
    let mut argv = vec![crate::config::tool("ffmpeg").to_string_lossy().into_owned()];
    argv.extend(["-hide_banner", "-loglevel", "error", "-ss"].map(str::to_owned));
    argv.extend([format!("{at:.6}"), "-i".to_owned()]);
    argv.push(video.to_string_lossy().into_owned());
    argv.extend(["-frames:v", "1", "-vf"].map(str::to_owned));
    // Whole, and averaged here: FFmpeg's own shrinking (`flags=area`) is up to 80 off the average.
    argv.push(format!(
        "scale={width}:{down}:in_color_matrix=bt709:in_range=tv,format=rgb24"
    ));
    argv.extend(["-f", "rawvideo", "-"].map(str::to_owned));
    let shown =
        crate::process::run(&argv, Duration::from_secs(60)).map_err(|error| error.to_string())?;
    if !shown.status.success() || shown.stdout.len() != drawn.len() {
        return Err(crate::process::last_line(
            &shown.stderr_text(),
            "its picture didn't read",
        ));
    }
    let (width, height) = (width as usize, down as usize);
    let shown = cells(width, height, &shown.stdout);
    Ok(shown
        .iter()
        .zip(cells(width, height, &drawn))
        .all(|(shown, drawn)| shown.abs_diff(drawn) <= CELL_MOST))
}

/// Straight RGBA pixels as a render's video has them: RGB over black, and `stacked`, their alpha as grey below.
fn as_encoded(pixels: &[u8], stacked: bool) -> Vec<u8> {
    let (every, _) = pixels.as_chunks::<4>();
    let over = |colour: u8, alpha: u8| {
        u8::try_from(u16::from(colour) * u16::from(alpha) / 255).unwrap_or(u8::MAX)
    };
    let mut out: Vec<u8> = every
        .iter()
        .flat_map(|[r, g, b, a]| [over(*r, *a), over(*g, *a), over(*b, *a)])
        .collect();
    if stacked {
        out.extend(every.iter().flat_map(|[.., a]| [*a; 3]));
    }
    out
}

/// The average colour of each cell of RGB `pixels`.
fn cells(width: usize, height: usize, pixels: &[u8]) -> Vec<u8> {
    let (width, height) = (width.max(1), height.max(1));
    let (across, down) = (width.div_ceil(CELL), height.div_ceil(CELL));
    let mut sums = vec![[0_u64; 4]; across * down];
    let (every, _) = pixels.as_chunks::<3>();
    for (y, row) in every.chunks(width).enumerate().take(height) {
        let start = y * down / height * across;
        for (x, [r, g, b]) in row.iter().enumerate() {
            if let Some([red, green, blue, count]) = sums.get_mut(start + x * across / width) {
                *red += u64::from(*r);
                *green += u64::from(*g);
                *blue += u64::from(*b);
                *count += 1;
            }
        }
    }
    let average = |sum: u64, count: u64| u8::try_from(sum / count.max(1)).unwrap_or(u8::MAX);
    sums.iter()
        .flat_map(|[r, g, b, n]| [average(*r, *n), average(*g, *n), average(*b, *n)])
        .collect()
}

/// Which of a chunk's frames `among` these are looked at: the last of the longest run of them, where something that
/// moved unnamed has moved the most, and one that isn't the same in every chunk.
pub(super) fn looked_at(prints: &[Print], among: &[u64]) -> Vec<u64> {
    let mut longest = (0_u64, None);
    let mut run = 0;
    let mut before = None;
    for at in among {
        run = if before.is_some_and(|before: u64| before + 1 == *at) {
            run + 1
        } else {
            1
        };
        before = Some(*at);
        if run >= longest.0 {
            longest = (run, Some(*at));
        }
    }
    let mixed = prints.iter().fold(0x9e37_79b9_7f4a_7c15_u64, |sum, print| {
        (sum ^ print).wrapping_mul(0x0000_0100_0000_01b3)
    });
    let any = usize::try_from(mixed >> 17)
        .ok()
        .and_then(|mixed| mixed.checked_rem(among.len()))
        .and_then(|at| among.get(at).copied());
    let mut looks: Vec<u64> = longest.1.into_iter().chain(any).collect();
    looks.dedup();
    looks
}

/// The frames of a chunk that were the one before them.
pub(super) fn held(prints: &[Print]) -> Vec<u64> {
    prints
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| matches!(pair, [before, now] if before == now && *now != 0))
        .map(|(at, _)| at as u64 + 1)
        .collect()
}

/// Old renders' names go with their videos.
pub(super) fn prune(dir: &Path, prefix: &str, kept: &str) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        let Some(key) = file
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(".prints"))
        else {
            continue;
        };
        if key.len() == 12 && key != kept && !dir.join(format!("{prefix}{key}.mp4")).is_file() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_reads_back_and_a_cut_short_one_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("card-0123456789ab.prints");
        let record = Record {
            base: "b".to_owned(),
            kind: "chrome-x264".to_owned(),
            stacked: true,
            gop: 15,
            prints: vec![7, 0, u64::MAX],
        };
        record.write(&path).unwrap();
        assert_eq!(Record::read(&path), Some(record));
        std::fs::write(&path, b"{\"base\":").unwrap();
        assert_eq!(Record::read(&path), None);
    }

    #[test]
    fn a_stretch_is_found_at_a_keyframe_by_every_frame_of_it() {
        let mut known = Known::default();
        known.add(Drawn {
            video: PathBuf::new(),
            prints: vec![1, 2, 3, 4, 3, 5, 6, 0],
            gop: 2,
        });
        // 3 starts one at frame 2, a keyframe, and one at 4.
        let mut found = known.from(3, 2);
        assert_eq!(found, [(0, 2), (0, 4)]);
        known.narrow(&mut found, 1, 5);
        assert_eq!(found, [(0, 4)]);
        // 2 is never at a keyframe, 6's stretch ends in a frame with no name.
        assert!(known.from(2, 2).is_empty());
        let mut nameless = known.from(6, 2);
        known.narrow(&mut nameless, 1, 0);
        assert!(nameless.is_empty());
        assert!(known.from(6, 3).is_empty(), "past its end");
    }

    /// Small coloured letters, which encoding smears the most, are still the picture; one letter that changed isn't.
    #[test]
    fn a_picture_is_known_through_its_encoding_and_a_changed_letter_is_seen() {
        if crate::process::output_of(&["ffmpeg", "-version"], Duration::from_secs(20)).is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (width, height) = (640_u32, 360_u32);
        let picture = |changed: bool| {
            let mut pixels = Vec::new();
            for y in 0..height {
                for x in 0..width {
                    let letter = (x / 3 + y / 5) % 4 == 0 && x % 11 < 7;
                    let block = changed && (300..320).contains(&x) && (100..130).contains(&y);
                    let on = if letter {
                        [255, 40, 40, 255]
                    } else {
                        [10, 14, 90, 255]
                    };
                    pixels.extend(if block { [230, 230, 230, 255] } else { on });
                }
            }
            let mut png = Vec::new();
            let mut encoder = png::Encoder::new(&mut png, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&pixels)
                .unwrap();
            png
        };
        let (still, video) = (dir.path().join("still.png"), dir.path().join("still.mp4"));
        std::fs::write(&still, picture(false)).unwrap();
        let frame = Frame {
            width,
            height,
            fps: 30.0,
        };
        for stacked in [false, true] {
            let mut argv = [
                "ffmpeg",
                "-v",
                "error",
                "-y",
                "-loop",
                "1",
                "-framerate",
                "30",
                "-i",
            ]
            .map(str::to_owned)
            .to_vec();
            argv.push(still.to_string_lossy().into_owned());
            argv.extend(["-frames:v".to_owned(), "10".to_owned()]);
            argv.extend(super::super::encode_args(frame, stacked, None));
            argv.push(video.to_string_lossy().into_owned());
            let made = crate::process::run(&argv, Duration::from_secs(60)).unwrap();
            assert!(made.status.success(), "{}", made.stderr_text());
            assert_eq!(
                looks_like(&picture(false), &video, 9, "30", stacked),
                Ok(true)
            );
            assert_eq!(
                looks_like(&picture(true), &video, 9, "30", stacked),
                Ok(false)
            );
        }
    }

    #[test]
    fn frames_that_hold_are_those_named_like_the_one_before() {
        assert_eq!(held(&[4, 4, 5, 5, 5, 0, 0]), [1, 3, 4]);
        assert!(looked_at(&[1, 2], &[]).is_empty());
        let looks = looked_at(&[1, 2, 3], &[1, 3, 4, 5, 9]);
        assert_eq!(looks[0], 5, "the last of the longest run");
        assert!(looks.len() <= 2 && looks.iter().all(|at| [1, 3, 4, 5, 9].contains(at)));
    }

    #[test]
    fn a_picture_that_plays_by_itself_is_told_by_what_is_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            moves(&path, bytes.len() as u64)
        };
        assert!(file("a.gif", b"GIF89a"));
        assert!(file("a.webp", b"RIFF....WEBPVP8X....ANIM"));
        assert!(!file("b.webp", b"RIFF....WEBPVP8 "));
        assert!(file("a.svg", b"<svg><animate/></svg>"));
        assert!(!file("b.svg", b"<svg><path/></svg>"));
        assert!(!file("a.jpg", b"ANIM"));
    }
}
