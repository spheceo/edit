//! A share's files made and sent while its export still renders. The export is one file growing as its chunks land
//! (edit-engine's growing.rs), so beside it:
//! - each chunk's 720p piece is made as the chunk lands, and the pieces are joined with the export's sound into the
//!   review copy as they come (`<copy>.growing.mp4`, given the copy's own name when it's whole);
//! - the copy's parts go up as they're written, and behind them the full-quality file's (cloud/growing.rs).
//!
//! The link then waits only on what's left when the last chunk lands: the copy's last pieces, its check, the tails of
//! the uploads. Before, all of it began after the export: 547 s at the median, 1,146 at p90 (16 shares, December).
//!
//! All of it is a head start and none of it decides anything. The share's own steps run after the export as they
//! always did, on the finished files: a copy that isn't there or doesn't check out is made then, and an early part
//! whose bytes aren't the finished file's is sent again.

use super::{copy, Arc, Path, PathBuf, TOOL_MOST};
use crate::cloud::growing::{Growing, Written};
use crate::{App, ResultMessage};
use futures_util::StreamExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const LOOK: Duration = Duration::from_millis(200);

/// Where a share's files are expected to go. A guess the share checks: a note heard while it exports can make it a new
/// version, whose keys are others.
#[derive(Clone, Debug)]
pub(super) struct Keys {
    pub video: String,
    pub full: String,
}

/// What's made and sent ahead for one export of a share.
pub(super) struct Ahead {
    /// The export ended: `Some` with its file.
    exported: Arc<parking_lot::Mutex<Option<PathBuf>>>,
    ended: Arc<AtomicBool>,
    work: tokio::task::JoinHandle<Sent>,
}

/// The parts of a share's files that are up.
#[derive(Default)]
pub(super) struct Sent {
    pub video: Option<Growing>,
    pub full: Option<Growing>,
}

/// A file being joined beside its render, as the engine says it (`joining-v1.json`).
#[derive(Clone, Debug, serde::Deserialize)]
struct Joining {
    output: PathBuf,
    room: u64,
    fps: f64,
    sound: Option<PathBuf>,
    chunks: Vec<Chunk>,
}

#[derive(Clone, Debug, serde::Deserialize)]
struct Chunk {
    key: String,
    frames: i64,
    file: PathBuf,
    at: Option<i64>,
}

/// How many pieces are made at once beside the export: its own work comes first.
fn at_once() -> usize {
    if copy::HARDWARE {
        return 1;
    }
    let cores = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    (cores / 8).clamp(1, 3)
}

impl Ahead {
    /// Watches for the export about to start in chunk `folder`, and makes `copy` and sends to `keys` as it goes.
    pub fn begin(
        app: &Arc<App>,
        project: &str,
        folder: PathBuf,
        copy: PathBuf,
        keys: Keys,
        stop: Arc<AtomicBool>,
    ) -> Self {
        let manifest = folder.join(edit_engine::chunks::JOINING);
        let before = std::fs::read_to_string(&manifest).ok();
        let exported = Arc::new(parking_lot::Mutex::new(None));
        let ended = Arc::new(AtomicBool::new(false));
        let growing = copy.with_extension("growing.mp4");
        let _ = std::fs::remove_file(&growing);
        let making = Making {
            folder,
            copy,
            growing,
            stop,
            exported: Arc::clone(&exported),
            ended: Arc::clone(&ended),
        };
        let name = project.to_owned();
        let cloud = Arc::clone(&app.cloud);
        let work = tokio::spawn(async move {
            // A previous export can leave its manifest behind. Start both uploads
            // only when this export publishes one, so no uploader waits on a
            // cancelled share or an export that could reuse its last file.
            let one = loop {
                let ended = making.ended.load(Ordering::Acquire);
                let current = tokio::fs::read_to_string(&manifest).await.ok();
                if making.over() {
                    return Sent::default();
                }
                if let Some(one) = current
                    .filter(|now| before.as_ref() != Some(now))
                    .and_then(|now| serde_json::from_str::<Joining>(&now).ok())
                {
                    break one;
                }
                if ended {
                    return Sent::default();
                }
                tokio::time::sleep(LOOK).await;
            };
            let output = one.output.clone();
            let growing = making.growing.clone();
            let full = Written {
                head: one.room,
                behind: true,
            };
            let video = Written {
                head: room_of(&one),
                behind: false,
            };
            let exported = Arc::clone(&making.ended);
            let copied = Arc::new(AtomicBool::new(false));
            let done = crate::stop::CancelOnDrop::new(Arc::clone(&copied));
            let copy = tokio::spawn(async move {
                let _done = done;
                if let Err(why) = making.copy(&one).await {
                    let _ = tokio::fs::remove_file(&making.growing).await;
                    if !making.stop.load(Ordering::Acquire) {
                        crate::diag::warn!("review", "{name}: the review copy wasn't made beside its export ({why}); making it after");
                    }
                }
            });
            let (_, video, full) = tokio::join!(
                copy,
                cloud.upload_growing(&growing, &keys.video, video, &copied),
                cloud.upload_growing(&output, &keys.full, full, &exported),
            );
            Sent {
                video: video.ok(),
                full: full.ok(),
            }
        });
        Self {
            exported,
            ended,
            work,
        }
    }

    /// The export ended, with its file or without one.
    pub fn exported(&self, file: Option<&Path>) {
        *self.exported.lock() = file.map(Path::to_path_buf);
        self.ended.store(true, Ordering::Release);
    }

    /// Keep cancellation and the job heartbeat live until the early uploads settle.
    pub fn finished(&self) -> bool {
        self.work.is_finished()
    }

    pub async fn finish(self) -> Sent {
        self.work.await.unwrap_or_default()
    }

    /// Lets go of all of it: the share ended another way.
    pub fn drop_it(self, app: &Arc<App>) {
        self.exported(None);
        let app = Arc::clone(app);
        tokio::spawn(async move {
            let sent = self.finish().await;
            for one in [sent.video, sent.full].into_iter().flatten() {
                app.cloud.let_go(&one);
            }
        });
    }
}

/// The room kept at the front of the copy for its index.
#[allow(clippy::cast_precision_loss)]
fn room_of(one: &Joining) -> u64 {
    let frames = one.chunks.iter().map(|chunk| chunk.frames).sum::<i64>();
    edit_engine::render::index_room(frames, frames as f64 / one.fps.max(1.0))
}

struct Making {
    folder: PathBuf,
    copy: PathBuf,
    growing: PathBuf,
    stop: Arc<AtomicBool>,
    exported: Arc<parking_lot::Mutex<Option<PathBuf>>>,
    ended: Arc<AtomicBool>,
}

impl Making {
    /// Nothing more comes: the export ended without a file, or the share was cancelled.
    fn over(&self) -> bool {
        self.stop.load(Ordering::Acquire)
            || (self.ended.load(Ordering::Acquire) && self.exported.lock().is_none())
    }

    #[allow(clippy::cast_precision_loss)]
    async fn copy(&self, one: &Joining) -> Result<(), String> {
        if one.chunks.is_empty() || one.fps <= 0.0 {
            return Err("nothing to make it of".to_owned());
        }
        let dir = copy::pieces_dir(&self.folder);
        std::fs::create_dir_all(&dir).or_message()?;
        let feed = edit_engine::growing::Feed::open()?;
        let (mut list, mut pieces, mut start) = (String::new(), Vec::new(), 0_i64);
        let mut todo = Vec::new();
        for chunk in &one.chunks {
            let piece = dir.join(format!("{}.mp4", chunk.key));
            list.push_str(&format!("file '{}'\n", feed.address(&piece)));
            todo.push((chunk.clone(), piece.clone(), start));
            pieces.push(piece);
            start += chunk.frames;
        }
        let manifest = self.growing.with_extension("txt");
        std::fs::write(&manifest, list).or_message()?;
        let ours = dir.join("sound.m4a");
        let sound = one.sound.as_deref().map(|from| (from, feed.address(&ours)));
        let joined = async {
            let mut args = copy::command();
            args.extend(
                [
                    "-f",
                    "concat",
                    "-safe",
                    "0",
                    "-protocol_whitelist",
                    "file,crypto,data,http,tcp",
                    "-i",
                    &manifest.to_string_lossy(),
                ]
                .map(String::from),
            );
            if let Some((_, sound)) = &sound {
                args.extend(["-i".to_owned(), sound.clone()]);
                args.extend(["-map", "0:v:0", "-map", "1:a:0"].map(String::from));
                args.extend(["-c:a", "aac", "-b:a", "128k"].map(String::from));
            } else {
                args.extend(["-map", "0:v:0"].map(String::from));
            }
            args.extend(
                [
                    "-map_chapters",
                    "-1",
                    "-c:v",
                    "copy",
                    "-movflags",
                    "+hybrid_fragmented",
                    "-frag_duration",
                    "1000000",
                    "-moov_size",
                    &room_of(one).to_string(),
                    "-use_editlist",
                    "1",
                ]
                .map(String::from),
            );
            args.push(self.growing.to_string_lossy().into_owned());
            super::run_tool(args, &self.stop, TOOL_MOST)
                .await
                .map(|_| ())
        };
        let made = async {
            let mut making = futures_util::stream::iter(todo)
                .map(|(chunk, piece, start)| self.piece(one.fps, chunk, piece, start))
                .buffered(at_once());
            while let Some(made) = making.next().await {
                if made.is_err() {
                    feed.end();
                }
                made?;
            }
            Ok::<_, String>(())
        };
        let heard = async {
            if let Some((from, address)) = &sound {
                let there = self.sound(from, &ours, &feed, address).await;
                if there.is_err() {
                    feed.end();
                }
                there?;
            }
            Ok::<_, String>(())
        };
        let (made, heard, joined) = tokio::join!(made, heard, joined);
        let _ = std::fs::remove_file(&manifest);
        let _ = std::fs::remove_file(&ours);
        made?;
        heard?;
        joined?;
        let stopping = Arc::clone(&self.stop);
        let growing = self.growing.clone();
        let frames = start;
        crate::blocking(move || {
            copy::check_pieces(&pieces, &stopping)?;
            let written = edit_engine::chunks::frames_indexed(&growing)?;
            if written == frames {
                Ok(())
            } else {
                Err(format!("it has {written} frames, not {frames}"))
            }
        })
        .await??;
        std::fs::rename(&self.growing, &self.copy).or_message()
    }

    /// The export's sound as `ours`. The export takes its own away as it ends, and one whose chunks were mostly made
    /// before ends sooner than FFmpeg opens it here: then it's read out of the finished file.
    async fn sound(
        &self,
        from: &Path,
        ours: &Path,
        feed: &edit_engine::growing::Feed,
        address: &str,
    ) -> Result<(), String> {
        let _ = std::fs::remove_file(ours);
        loop {
            crate::reject_if(self.over(), "the export ended")?;
            if std::fs::hard_link(from, ours).is_ok() {
                return Ok(());
            }
            let exported = self.exported.lock().clone();
            if let Some(exported) = exported {
                feed.point(address, &exported);
                return Ok(());
            }
            // A folder that takes no links, or another drive's.
            let copying = ours.with_extension("partial.m4a");
            if tokio::fs::copy(from, &copying).await.is_ok() {
                return std::fs::rename(&copying, ours).or_message();
            }
            let _ = std::fs::remove_file(&copying);
            tokio::time::sleep(LOOK).await;
        }
    }

    /// One chunk's piece, made once the chunk is there: from its own file, held by a link of ours as the export's end
    /// takes the chunk away; else out of the file it was joined into.
    #[allow(clippy::cast_precision_loss)]
    async fn piece(
        &self,
        fps: f64,
        chunk: Chunk,
        piece: PathBuf,
        start: i64,
    ) -> Result<(), String> {
        if piece.is_file() {
            return Ok(());
        }
        if !chunk
            .key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return Err("a chunk's name isn't one".to_owned());
        }
        let behind = !self.ended.load(Ordering::Acquire);
        if let Some(at) = chunk.at {
            let at = Some(at as f64 / fps);
            return copy::piece(&chunk.file, at, chunk.frames, &piece, behind, &self.stop).await;
        }
        let ours = piece.with_extension("from.mp4");
        let _ = std::fs::remove_file(&ours);
        loop {
            crate::reject_if(self.over(), "the export ended")?;
            if std::fs::hard_link(&chunk.file, &ours).is_ok() {
                let made = copy::piece(&ours, None, chunk.frames, &piece, behind, &self.stop).await;
                let _ = std::fs::remove_file(&ours);
                return made;
            }
            let exported = self.exported.lock().clone();
            if let Some(exported) = exported {
                let at = Some(start as f64 / fps);
                return copy::piece(&exported, at, chunk.frames, &piece, false, &self.stop).await;
            }
            // A folder that takes no links: read where it is, while it's there.
            if chunk.file.is_file() {
                return copy::piece(&chunk.file, None, chunk.frames, &piece, behind, &self.stop)
                    .await;
            }
            tokio::time::sleep(LOOK).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancelling_before_the_first_chunk_leaves_neither_upload_waiting() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let start = || {
            Ahead::begin(
                &app,
                "one",
                home.path().to_path_buf(),
                home.path().join("copy.mp4"),
                Keys {
                    video: "edit/reviews/one/video.mp4".into(),
                    full: "edit/reviews/one/full.mp4".into(),
                },
                Arc::clone(&stop),
            )
        };
        for cancel in [false, true] {
            let ahead = start();
            if cancel {
                stop.store(true, Ordering::Release);
            } else {
                // A complete cached export has no new manifest.
                ahead.exported(Some(&home.path().join("export.mp4")));
            }
            let sent = tokio::time::timeout(Duration::from_secs(2), ahead.finish())
                .await
                .expect("no file to send");
            assert!(sent.full.is_none() && sent.video.is_none());
        }
    }
}
