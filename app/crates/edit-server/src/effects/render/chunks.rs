//! Browser render checkpoints. Only complete, independently decodable MP4s
//! survive a turn. A fresh page seeks to the next absolute project frame. One whose pictures are all ones drawn before
//! is taken from there instead (`prints`).

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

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

    /// Its frames' names, once it's whole.
    fn names(&self, index: u64) -> PathBuf {
        self.dir.join(format!("chunk-{index:05}.prints"))
    }

    /// Says it was taken from a stretch drawn before, not drawn.
    fn taken(&self, index: u64) -> PathBuf {
        self.dir.join(format!("chunk-{index:05}.taken"))
    }

    /// Every chunk that was taken goes, to be drawn: whether there was one.
    fn drop_taken(&self) -> bool {
        let mut any = false;
        for index in 0..self.count() {
            if self.taken(index).exists() {
                any = true;
                let _ = std::fs::remove_file(self.path(index));
                let _ = std::fs::remove_file(self.names(index));
                let _ = std::fs::remove_file(self.taken(index));
            }
        }
        any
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
        let (hardware, _slot) =
            if helper.is_some() || fallback.exists() || self.turn.software_only() {
                (None, None)
            } else {
                super::hardware(&format!("rendering {}", self.render.name))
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
            "x264"
        };
        let kind = format!(
            "{}-{encoder}",
            if self.page.webkit().is_some() {
                "webkit"
            } else {
                "chrome"
            },
        );
        let variant = format!("{kind}-{}-{per}", self.count);
        let result = self.draw(&root, &variant, &kind, per, hardware.as_deref());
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
                crate::diag::warn(
                    "effects",
                    &format!("{error}, retrying all chunks on libx264"),
                );
                std::fs::write(fallback, []).map_err(|e| e.to_string())?;
                Ok(Outcome::Yield)
            }
            other => other,
        }
    }

    fn draw(
        &self,
        root: &Path,
        variant: &str,
        kind: &str,
        per: u64,
        hardware: Option<&[String]>,
    ) -> Result<Outcome, String> {
        let marker = root.join("stacked");
        let mut stacked = marker.exists();
        // Names stop being believed for the whole of this version once one was wrong, across turns too.
        let doubted = root.join("doubted");
        let mut base = self.base.as_deref().filter(|_| !doubted.exists());
        if base.is_none() {
            self.unnamed();
        }
        if let (false, Some(base)) = (stacked, base) {
            let app = self.app;
            if prints::was_stacked(app, &self.render.project, &self.render.name, base, kind) {
                std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
                std::fs::write(&marker, []).map_err(|e| e.to_string())?;
                stacked = true;
            }
        }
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
            }
            let mut doubt = |why: &str| -> Result<(), String> {
                crate::diag::warn(
                    "effects",
                    &format!(
                        "{}: {}'s pictures aren't what their names say ({why}): all of it is drawn",
                        self.render.project, self.render.name
                    ),
                );
                std::fs::write(&doubted, []).map_err(|e| e.to_string())?;
                pieces.drop_taken();
                base = None;
                self.unnamed();
                Ok(())
            };
            // The first chunk's encoder setup, which all share or don't join.
            let mut setup: Option<Vec<u8>> = None;
            let mut taken = 0;
            let mut index = 0;
            while index < pieces.count() {
                if self.render.cancelled() {
                    return Err("cancelled".into());
                }
                let range = pieces.range(index);
                self.render.drawn.store(range.start, Ordering::Release);
                let there = pieces.kept(index);
                let took = if there || record.base.is_empty() {
                    Taken::Nowhere
                } else {
                    self.render.hold("");
                    self.take(&pieces, index, &known, stacked)?
                };
                if let Taken::Wrong(why) = &took {
                    doubt(why)?;
                    continue 'format;
                }
                if matches!(took, Taken::Whole) {
                    taken += range.end - range.start;
                    self.render.drawn.store(range.end, Ordering::Release);
                    if index + 1 < pieces.count() && self.turn.should_yield(self.app) {
                        return Ok(Outcome::Yield);
                    }
                } else if !there {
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
                    crate::export_bar::work_room(
                        &pieces.dir,
                        &format!("Drawing the {} effect", self.render.name),
                        render_bytes(self.frame, self.count - range.start),
                        "render it again",
                    )?;
                    let partial = pieces.dir.join("piece.partial.mp4");
                    // AVAssetWriter will not replace a partial file left by
                    // a stopped helper. Only the atomic chunk path is final.
                    let _ = std::fs::remove_file(&partial);
                    let indexes: Vec<_> = range.clone().collect();
                    let began = std::time::Instant::now();
                    self.render.began.get_or_init(|| (began, range.start));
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
                        continue 'format;
                    }
                    if !complete(&partial, range.end - range.start) {
                        return Err("ffmpeg: a render chunk is incomplete".into());
                    }
                    let names = self.names(&indexes);
                    let wrong = self.held_wrong(&partial, &names, range.start, stacked)?;
                    if let Some(why) = wrong {
                        let _ = std::fs::remove_file(&partial);
                        doubt(&why)?;
                        continue 'format;
                    }
                    let _ = prints::keep(&pieces.names(index), &names);
                    std::fs::rename(partial, pieces.path(index)).map_err(|e| e.to_string())?;
                    {
                        let mut drawing = self.render.limit.lock();
                        drawing.made += range.end - range.start;
                        drawing.spent += began.elapsed();
                    }
                    if index + 1 < pieces.count() {
                        self.render.drawn.store(range.end, Ordering::Release);
                        let resume = self.render.limit.lock().checkpoint(
                            began.elapsed(),
                            range.end,
                            self.count,
                        )?;
                        if resume || self.turn.should_yield(self.app) {
                            return Ok(Outcome::Yield);
                        }
                    }
                }
                self.render.drawn.store(range.end, Ordering::Release);
                if !record.base.is_empty() {
                    let now = edit_engine::probe::picture_setup(&pieces.path(index))?;
                    if setup.is_some() && setup != now && pieces.drop_taken() {
                        doubt("they were encoded another way")?;
                        continue 'format;
                    }
                    setup = setup.or(now);
                }
                let frames = usize::try_from(range.end - range.start).unwrap_or(0);
                let mut names = prints::kept(&pieces.names(index)).unwrap_or_default();
                names.resize(frames, 0);
                record.prints.extend(&names);
                known.add(Drawn {
                    video: pieces.path(index),
                    prints: names,
                    gop: per,
                });
                index += 1;
            }
            if taken > 0 {
                crate::diag::info(
                    "effects",
                    &format!(
                        "{}: {}: {taken} of its {} frames were drawn before",
                        self.render.project, self.render.name, self.count
                    ),
                );
            }
            let joining = std::time::Instant::now();
            if let Err(error) = pieces.join(self.out) {
                if error == "render chunks used different encoder setups" {
                    let _ = std::fs::remove_dir_all(&pieces.dir);
                    return Err(format!("ffmpeg: {error}"));
                }
                return Err(error);
            }
            self.render.limit.lock().spent += joining.elapsed();
            if record.prints.iter().any(|print| *print != 0) {
                if let Err(error) = record.write(&self.out.with_extension("prints")) {
                    crate::diag::warn(
                        "effects",
                        &format!("its frames' names weren't kept: {error}"),
                    );
                }
            }
            return Ok(Outcome::Ready);
        }
    }

    /// The page names no more of its pictures.
    fn unnamed(&self) {
        let _ = self
            .page
            .evaluate("window.__editPrints?.stop()", Duration::from_secs(10));
    }

    /// Frame `index` drawn in the page, not shot: its name.
    fn name_at(&self, index: u64) -> Result<Print, String> {
        let said = crate::browser::sought(self.page, index as f64 / self.frame.fps, self.waits)?;
        Ok(said.get("print").and_then(name_of).unwrap_or(0))
    }

    /// The names of `indexes`, just drawn in this order by whatever draws here.
    fn names(&self, indexes: &[u64]) -> Vec<Print> {
        let mut names = vec![0; indexes.len()];
        if self.base.is_none() {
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
            let index = (time * self.frame.fps).round() as u64;
            if let Ok(at) = indexes.binary_search(&index) {
                if let Some(slot) = names.get_mut(at) {
                    *slot = name;
                }
            }
        }
        names
    }

    /// What frame `index` of the page looks like now, against frame `at` of `video`: why they differ, if they do.
    fn differs(
        &self,
        video: &Path,
        at: u64,
        index: u64,
        stacked: bool,
    ) -> Result<Option<String>, String> {
        crate::browser::seek(self.page, index as f64 / self.frame.fps, self.waits)?;
        let png = self.page.shot(
            self.frame.width,
            self.frame.height,
            1.0,
            Duration::from_secs(60),
        )?;
        Ok(
            match prints::looks_like(&png, video, at, &self.rate, stacked) {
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
    fn take(
        &self,
        pieces: &Pieces,
        index: u64,
        known: &Known,
        stacked: bool,
    ) -> Result<Taken, String> {
        if known.is_empty() {
            return Ok(Taken::Nowhere);
        }
        let range = pieces.range(index);
        let count = range.end - range.start;
        let mut names = vec![0; usize::try_from(count).unwrap_or(0)];
        let ends = [0, count - 1, count / 2];
        let rest = (1..count).filter(|at| !ends.contains(at));
        let mut found = None;
        for at in ends.into_iter().chain(rest) {
            if self.render.cancelled() {
                return Err("cancelled".into());
            }
            let name = self.name_at(range.start + at)?;
            if let Some(slot) = usize::try_from(at).ok().and_then(|at| names.get_mut(at)) {
                *slot = name;
            }
            let found = found.get_or_insert_with(|| known.from(name, count));
            known.narrow(found, at, name);
            if found.is_empty() {
                self.names(&[]);
                return Ok(Taken::Nowhere);
            }
        }
        self.names(&[]);
        let Some((from, start)) = found.and_then(|found| {
            let (at, start) = found.first().copied()?;
            Some((known.get(at)?, start))
        }) else {
            return Ok(Taken::Nowhere);
        };
        let partial = pieces.dir.join("piece.partial.mp4");
        let _ = std::fs::remove_file(&partial);
        // A chunk of this render that's the same all through is linked; anything else is cut out.
        let whole = start == 0 && from.prints.len() as u64 == count;
        if !(whole && std::fs::hard_link(&from.video, &partial).is_ok()) {
            if let Err(error) = prints::cut(&from.video, start, count, &self.rate, &partial) {
                crate::diag::warn(
                    "effects",
                    &format!("{}: taking frames drawn before: {error}", self.render.name),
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
        // An older helper doesn't say.
        let mut unsaid = false;
        match page.webkit() {
            Some(helper) => helper.frames(indexes, frame.fps, dir, self.waits.seek, |landed| {
                alpha |= landed.alpha.unwrap_or(false);
                unsaid |= landed.alpha.is_none();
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
                || unsaid
                    && indexes.iter().any(|index| {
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
        resumed.join(&out).unwrap();
        assert!(complete(&out, 4));
    }
}
