//! Browser render checkpoints. Only complete, independently decodable MP4s
//! survive a turn. A fresh page seeks to the next absolute project frame.
//!
//! The pieces of one render join only when one encoder and one browser made them all, so a render keeps to what it
//! began with: changing over throws away every piece before it. It did so without a word whenever the card had no
//! place free as a turn began (6,240 frames gone in an hour, #247); now it waits for the place, then goes over the
//! card's count. When it does have to start over, the log says why and `Running::start_over` counts it.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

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
    let (what, bytes) = (
        format!("Drawing the {name} effect"),
        render_bytes(frame, left),
    );
    let look = || crate::export_bar::work_room(dir, &what, bytes, "it goes on by itself");
    look().or_else(|_| {
        let _ = crate::cache_cleanup::admit(app, dir, bytes, &what, "");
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

struct Pieces {
    dir: PathBuf,
    frames: u64,
    per: u64,
}

impl Pieces {
    fn path(&self, index: u64) -> PathBuf {
        self.dir.join(format!("chunk-{index:05}.mp4"))
    }

    fn count(&self) -> u64 {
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

    fn join(&self, output: &Path) -> Result<(), String> {
        let partial = output.with_extension("partial.mp4");
        if self.count() == 1 {
            return std::fs::rename(self.path(0), output).map_err(|e| e.to_string());
        }
        let bytes = (0..self.count())
            .try_fold(0_u64, |size, index| {
                std::fs::metadata(self.path(index)).map(|meta| size.saturating_add(meta.len()))
            })
            .map_err(|e| e.to_string())?;
        crate::export_bar::work_room(&self.dir, "Joining the effect", bytes, "render it again")?;
        let mut list = String::new();
        let mut setup = None;
        for i in 0..self.count() {
            let now = edit_engine::probe::picture_setup(&self.path(i))?
                .ok_or("missing chunk encoder setup")?;
            if setup.get_or_insert_with(|| now.clone()) != &now {
                // Do not feed different SPS/PPS to a stream-copy join.
                return Err("render chunks used different encoder setups".into());
            }
            list.push_str(&format!("file 'chunk-{i:05}.mp4'\n"));
        }
        let manifest = self.dir.join("chunks.txt");
        std::fs::write(&manifest, list).map_err(|e| e.to_string())?;
        let mut argv = vec![crate::config::tool("ffmpeg").to_string_lossy().into_owned()];
        argv.extend(["-v", "error", "-y", "-f", "concat", "-i"].map(str::to_owned));
        argv.push(manifest.to_string_lossy().into_owned());
        argv.extend(["-c", "copy", "-an", "-movflags", "+faststart"].map(str::to_owned));
        argv.push(partial.to_string_lossy().into_owned());
        let done =
            crate::process::run(&argv, Duration::from_secs(3600)).map_err(|e| e.to_string())?;
        if !done.status.success() || !complete(&partial, self.frames) {
            return Err(format!(
                "its frames didn't join into a video: {}",
                done.stderr_text()
            ));
        }
        std::fs::rename(partial, output).map_err(|e| e.to_string())
    }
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

fn complete(path: &Path, frames: u64) -> bool {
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
}

pub(super) enum Outcome {
    Ready,
    Yield,
}

impl Capture<'_> {
    pub fn run(&self) -> Result<Outcome, String> {
        // The output already names the effect and its code+settings hash.
        let root = self.out.with_extension("chunks");
        let per = chunk_frames(self.frame);
        let helper = self.page.webkit().filter(|_| cfg!(target_os = "macos"));
        let fallback = root.join("software");
        let engine = if self.page.webkit().is_some() {
            "webkit"
        } else {
            "chrome"
        };
        let variant = |encoder: &str| format!("{engine}-{encoder}-{}-{per}", self.count);
        // Pieces the card's encoder made already: the rest are made on it too, whichever turn this is.
        let begun = pieces_in(&root, &variant("hardware"));
        let (hardware, _slot) = if helper.is_some() || fallback.exists() {
            (None, None)
        } else if begun > 0 {
            match self.card_again() {
                Ok(held) => held,
                Err(outcome) => return outcome,
            }
        } else if self.turn.software_only() {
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
        let variant = variant(encoder);
        let result = self.draw(&root, &variant, per, hardware.as_deref());
        match result {
            Ok(Outcome::Ready) => {
                let _ = std::fs::remove_dir_all(&root);
                Ok(Outcome::Ready)
            }
            Err(error)
                if hardware.is_some()
                    && error.starts_with("ffmpeg:")
                    && !self.render.cancelled() =>
            {
                // Once more on the card first when it has made some already: a session refused for a moment isn't
                // worth drawing all of them again.
                let kept = pieces_in(&root, &variant);
                if kept > 0 && !self.render.card_refused.swap(true, Ordering::AcqRel) {
                    crate::diag::warn(
                        "effects",
                        &format!(
                            "{}: {}: {error}; trying its encoder again",
                            self.render.project, self.render.name
                        ),
                    );
                    return Ok(Outcome::Yield);
                }
                self.render.start_over(
                    kept * per,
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
            if self.render.cancelled() {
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
        per: u64,
        hardware: Option<&[String]>,
    ) -> Result<Outcome, String> {
        let marker = root.join("stacked");
        let mut stacked = marker.exists();
        'format: loop {
            let dir = root.join(format!(
                "{variant}-{}",
                if stacked { "alpha" } else { "plain" }
            ));
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let pieces = Pieces {
                dir,
                per,
                frames: self.count,
            };
            let mut index = 0;
            while index < pieces.count() {
                if self.render.cancelled() {
                    return Err("cancelled".into());
                }
                let range = pieces.range(index);
                // Each piece is read once, not again every time the render takes another turn.
                let path = pieces.path(index);
                let seen = self.render.pieces.lock().contains(&path);
                if !seen && !pieces.kept(index) {
                    self.render.drawn.store(range.start, Ordering::Release);
                    let mut play = super::turns::PlayFirst::default();
                    while play.waiting(self.app, self.render) {
                        if self.render.cancelled() {
                            return Err("cancelled".into());
                        }
                        if self.turn.should_yield(self.app) {
                            return Ok(Outcome::Yield);
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    self.render.hold("");
                    room(
                        self.app,
                        &pieces.dir,
                        &self.render.name,
                        self.frame,
                        self.count - range.start,
                    )?;
                    let partial = pieces.dir.join("piece.partial.mp4");
                    // AVAssetWriter will not replace a partial file left by
                    // a stopped helper. Only the atomic chunk path is final.
                    let _ = std::fs::remove_file(&partial);
                    let indexes: Vec<_> = range.clone().collect();
                    let began = std::time::Instant::now();
                    let restack = self.piece(&indexes, &partial, stacked, hardware)?;
                    if self.render.cancelled() {
                        return Err("cancelled".into());
                    }
                    if restack {
                        if stacked {
                            return Err("unexpected restack of a stacked render".into());
                        }
                        std::fs::write(&marker, []).map_err(|e| e.to_string())?;
                        stacked = true;
                        // Every piece must have the same picture format,
                        // including opaque frames preceding the first alpha.
                        let _ = std::fs::remove_dir_all(&pieces.dir);
                        self.render.start_over(
                            range.start,
                            "it turned out see-through, so every frame keeps its transparency from the first on",
                        );
                        continue 'format;
                    }
                    if !complete(&partial, range.end - range.start) {
                        return Err("ffmpeg: a render chunk is incomplete".into());
                    }
                    std::fs::rename(partial, pieces.path(index)).map_err(|e| e.to_string())?;
                    {
                        let mut drawing = self.render.limit.lock();
                        drawing.made += range.end - range.start;
                        drawing.spent += began.elapsed();
                    }
                    self.render.pieces.lock().insert(path);
                    if index + 1 < pieces.count() {
                        self.render.drawn.store(range.end, Ordering::Release);
                        let resume = self.render.limit.lock().checkpoint(
                            began.elapsed(),
                            range.end,
                            self.count,
                        )?;
                        if resume || self.turn.should_yield(self.app) {
                            crate::diag::info(
                                "effects",
                                &format!(
                                    "{}: {}: {} of {} frames drawn; {}",
                                    self.render.project,
                                    self.render.name,
                                    range.end,
                                    self.count,
                                    if resume {
                                        "going on with a fresh page"
                                    } else {
                                        "letting other work go first"
                                    }
                                ),
                            );
                            return Ok(Outcome::Yield);
                        }
                    }
                } else if !seen {
                    self.render.pieces.lock().insert(path);
                }
                self.render.drawn.store(range.end, Ordering::Release);
                index += 1;
            }
            let joining = std::time::Instant::now();
            if let Err(error) = pieces.join(self.out) {
                // A piece missing or broken after all is read and drawn again, not trusted from memory.
                self.render.pieces.lock().clear();
                if error == "render chunks used different encoder setups" {
                    let _ = std::fs::remove_dir_all(&pieces.dir);
                    self.render.start_over(self.count, &error);
                    return Err(format!("ffmpeg: {error}"));
                }
                return Err(error);
            }
            self.render.limit.lock().spent += joining.elapsed();
            return Ok(Outcome::Ready);
        }
    }

    /// Returns true on first discovering transparency in a plain render.
    fn piece(
        &self,
        indexes: &[u64],
        out: &Path,
        stacked: bool,
        hardware: Option<&[String]>,
    ) -> Result<bool, String> {
        let page = self.page;
        let frame = self.frame;
        let render = self.render;
        if let Some(helper) = page.webkit().filter(|_| cfg!(target_os = "macos")) {
            let (bitrate, gop) = video_rate(frame, stacked);
            return helper.encode(
                indexes,
                frame.fps,
                &self.rate,
                out,
                stacked,
                bitrate,
                gop,
                self.waits.seek,
                |_| self.webkit_landed(helper),
            );
        }
        #[cfg(target_os = "linux")]
        if let Some(helper) = page.webkit() {
            match self.stream_piece(helper, indexes, out, stacked, hardware) {
                // A previously installed helper can still draw PNGs.
                Err(error) if error == "unknown op stream-rgba" => {}
                result => return result,
            }
        }
        let scratch = super::super::Scratch::new(&self.app.store.cache_dir(), "effect-chunk-")
            .map_err(|e| e.to_string())?;
        let dir = scratch.path();
        let mut alpha = false;
        match page.webkit() {
            Some(helper) => helper.frames(indexes, frame.fps, dir, self.waits.seek, |landed| {
                alpha |= landed.alpha.unwrap_or(false);
                self.webkit_landed(helper);
            })?,
            None => capture::frames(
                page,
                indexes,
                frame.fps,
                frame.width,
                frame.height,
                dir,
                self.waits,
                &|| render.cancelled(),
                |drawn, _| {
                    render.drawn.fetch_add(1, Ordering::AcqRel);
                    alpha |= drawn.alpha;
                },
            )?,
        }
        if render.cancelled() {
            return Err("cancelled".into());
        }
        if !stacked
            && (alpha
                || indexes.iter().any(|index| {
                    std::fs::read(dir.join(capture::frame_name(*index)))
                        .is_ok_and(|png| capture::png_has_alpha(&png))
                }))
        {
            return Ok(true);
        }
        super::encode_pngs(dir, frame, &self.rate, stacked, out, indexes, hardware)?;
        Ok(false)
    }

    fn webkit_landed(&self, helper: &crate::browser::webkit::WebKitPage) {
        self.render.drawn.fetch_add(1, Ordering::AcqRel);
        if self.render.cancelled() {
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

        let scratch = super::super::Scratch::new(&self.app.store.cache_dir(), "effect-stream-")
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
            format!("{}x{}", self.frame.width, self.frame.height),
            "-framerate".into(),
            self.rate.clone(),
            "-i".into(),
            "pipe:0".into(),
        ];
        let argv = super::encoder_command(input, self.frame, stacked, out, indexes.len(), hardware);
        let mut command = Group::command(&argv).map_err(|e| format!("ffmpeg: {e}"))?;
        command
            .stdin(reader)
            .stdout(Stdio::null())
            .stderr(File::create(&log).map_err(|e| e.to_string())?);
        let mut encoder = Group::spawn(command).map_err(|e| format!("ffmpeg: {e}"))?;
        let drawn = helper.stream_rgba(
            indexes,
            self.frame.fps,
            &fifo,
            self.waits.seek,
            !stacked,
            |_| {
                self.webkit_landed(helper);
            },
        );
        drop(writer);
        if self.render.cancelled() {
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
        resumed.join(&out).unwrap();
        assert!(complete(&out, 4));
    }
}
