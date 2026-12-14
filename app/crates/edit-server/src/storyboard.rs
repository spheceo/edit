//! The small frames the progress bar shows as the pointer moves over it (apps/server/src/storyboard.ts; Sphe, Nov 12:
//! "try to really work on the precision of the images that show up when we hover"): sheets of 100 cut from the smooth
//! render's keyframes in a single pass, made the first time the bar asks for this render and kept beside it until the
//! next one. The exact frame under a resting pointer still comes from the frame route.
//!
//!   GET /api/projects/{id}/storyboard?v=<stamp>        {state: "making"} | {state: "ready", stamp, columns, rows, width, height, times}
//!   GET /api/projects/{id}/storyboard/{n}.jpg?v=<stamp> sheet n (from 0)

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::files::write_atomic;
use crate::App;

/// A sheet's frames across and down.
pub const COLUMNS: u32 = 10;
pub const ROWS: u32 = 10;
/// A frame's size on a sheet (px).
pub const WIDTH: u32 = 192;
/// How long reading its keyframes and FFmpeg each may take over a render.
const TOOL_TIME: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Board {
    /// The render it was cut from.
    pub stamp: String,
    pub columns: u32,
    pub rows: u32,
    pub width: u32,
    pub height: u32,
    /// Each frame's time in the edit (seconds), in sheet order.
    pub times: Vec<f64>,
}

/// What `board` answers.
pub enum Answer {
    Ready(Board),
    Making,
    Failed,
    None,
}

#[derive(Default)]
struct Cutting {
    making: HashSet<PathBuf>,
    /// Renders whose sheets couldn't be cut, by path: its stamp (a new render tries afresh).
    failed: HashMap<PathBuf, String>,
}

fn cutting() -> &'static Mutex<Cutting> {
    static CUTTING: OnceLock<Mutex<Cutting>> = OnceLock::new();
    CUTTING.get_or_init(|| Mutex::new(Cutting::default()))
}

/// The folder a render's sheets are cut into.
pub fn folder(path: &Path, stamp: &str) -> PathBuf {
    let text = path.to_string_lossy();
    PathBuf::from(format!(
        "{}.storyboard-{stamp}",
        text.strip_suffix(".mp4").unwrap_or(&text)
    ))
}

/// Cuts the sheets of `path` into its folder: the keyframes' times, then the frames, then the index that says it's done.
fn make(id: &str, path: &Path, stamp: &str, width: u32, height: u32) -> Result<(), String> {
    let into = folder(path, stamp);
    std::fs::create_dir_all(&into).map_err(|error| error.to_string())?;
    let cut = (|| -> Result<usize, String> {
        let mut times: Vec<f64> = edit_engine::probe::packets(path, "v", TOOL_TIME)?
            .into_iter()
            .filter(|packet| packet.key)
            .filter_map(|packet| packet.pts)
            .collect();
        times.sort_by(f64::total_cmp);
        let ffmpeg = edit_engine::util::ffmpeg().to_string_lossy().into_owned();
        let argv: Vec<String> = [
            ffmpeg.as_str(),
            "-v",
            "error",
            "-y",
            "-skip_frame",
            "nokey",
            "-i",
            &path.to_string_lossy(),
            "-an",
            "-vf",
            &format!("scale={width}:{height},tile={COLUMNS}x{ROWS}"),
            "-fps_mode",
            "passthrough",
            "-q:v",
            "5",
            &into.join("sheet-%03d.jpg").to_string_lossy(),
        ]
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect();
        let output = crate::process::run(&argv, TOOL_TIME).map_err(|error| error.to_string())?;
        if !output.status.success() {
            return Err(crate::process::last_line(
                &output.stderr_text(),
                "FFmpeg couldn't cut the frames",
            ));
        }
        let count = times.len();
        let board = Board {
            stamp: stamp.to_owned(),
            columns: COLUMNS,
            rows: ROWS,
            width,
            height,
            times,
        };
        write_atomic(
            &into.join("board.json"),
            &serde_json::to_vec(&board).unwrap_or_default(),
        )
        .map_err(|error| error.to_string())?;
        Ok(count)
    })();
    let count = match cut {
        Ok(count) => count,
        Err(error) => {
            // Half-cut sheets aren't kept.
            let _ = std::fs::remove_dir_all(&into);
            return Err(error);
        }
    };
    // The renders before this one: their sheets go.
    if let (Some(home), Some(own)) = (path.parent(), into.file_name()) {
        let stem = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let prefix = format!("{}.storyboard-", stem.strip_suffix(".mp4").unwrap_or(&stem));
        if let Ok(names) = std::fs::read_dir(home) {
            for entry in names.flatten() {
                let name = entry.file_name();
                if name.to_string_lossy().starts_with(&prefix) && name != own {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
        }
    }
    crate::diag::info(
        "playback",
        &format!("{id}: the progress bar's {count} frames cut from the smooth render"),
    );
    Ok(())
}

/// The board for `id`'s render `stamp`: ready, being cut (started now if it wasn't), failed, or none.
pub fn board(app: &Arc<App>, id: &str, stamp: &str) -> Answer {
    let Some((path, ready)) = crate::playback::ready_file(app, id) else {
        return Answer::None;
    };
    if ready != stamp {
        return Answer::None;
    }
    let saved: Option<Board> = std::fs::read(folder(&path, stamp).join("board.json"))
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok());
    if let Some(saved) = saved {
        return Answer::Ready(saved);
    }
    let mut cuts = cutting().lock();
    if cuts.failed.get(&path).map(String::as_str) == Some(stamp) {
        return Answer::Failed;
    }
    if cuts.making.insert(path.clone()) {
        let (width, height) = match app.store.get(id) {
            Some(live) => {
                let settings = &live.project.settings;
                let height = (f64::from(WIDTH) * f64::from(settings.height)
                    / f64::from(settings.width.max(1))
                    / 2.0)
                    .round()
                    * 2.0;
                (WIDTH, (height as u32).max(2))
            }
            None => (WIDTH, 108),
        };
        let (id, stamp) = (id.to_owned(), stamp.to_owned());
        let spawned = std::thread::Builder::new()
            .name(format!("storyboard {id}"))
            .spawn({
                let path = path.clone();
                move || {
                    edit_engine::util::background_thread();
                    let made = make(&id, &path, &stamp, width, height);
                    let mut cuts = cutting().lock();
                    cuts.making.remove(&path);
                    if let Err(error) = made {
                        crate::diag::warn(
                            "playback",
                            &format!("{id}: the progress bar's frames weren't cut: {error}"),
                        );
                        cuts.failed.insert(path, stamp);
                    }
                }
            });
        if spawned.is_err() {
            cuts.making.remove(&path);
        }
    }
    Answer::Making
}

/// Sheet `n` (from 0) of `id`'s render `stamp`, when it's there.
pub fn sheet(app: &App, id: &str, stamp: &str, n: u32) -> Option<PathBuf> {
    let (path, ready) = crate::playback::ready_file(app, id)?;
    if ready != stamp {
        return None;
    }
    let sheet = folder(&path, stamp).join(format!("sheet-{:03}.jpg", n + 1));
    crate::files::is_file(&sheet).then_some(sheet)
}
