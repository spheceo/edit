//! Cut only the stretches of cloud originals an export uses, aligned to
//! whole source frames. Audio can outlast the picture in the last cell.
//! Keep a video-only copy that covers every requested frame and advertise
//! only the time it covers. Never run a project-supplied URL as an input.
use crate::{cloud_media, file_pins, process::Group, App};
use edit_core::{ClipContent, MediaKind, Project};
use edit_engine::{
    excerpts::{self, Excerpt},
    probe, util,
};
use parking_lot::Mutex;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, LazyLock, Weak,
    },
    time::{Duration, Instant},
};

const CELL: f64 = 30.;
const LANES: usize = 6;
const PAD: f64 = 0.5;
const UNTIL_END: f64 = 1e9;
const DEADLINE: Duration = Duration::from_secs(600);
const STALL: Duration = Duration::from_secs(180);

#[derive(Debug)]
struct Cell {
    path: PathBuf,
    url: String,
    first: i64,
    from: f64,
    to: f64,
    needed_to: f64,
    last: bool,
}

fn key(original: &str, rate: f64, index: u64) -> Option<String> {
    if !crate::cloud::valid_key(original) {
        return None;
    }
    let ext = match cloud_media::extension_of(original).as_str() {
        "mov" => "mov",
        "mp4" | "m4v"
            if Path::new(original).extension().is_some_and(|e| {
                e.eq_ignore_ascii_case("mp4") || e.eq_ignore_ascii_case("m4v")
            }) =>
        {
            "mp4"
        }
        _ => return None,
    };
    Some(format!(
        "edit/excerpts/{}/cells-30-{rate:.3}/{index}.{ext}",
        original.strip_prefix("edit/")?
    ))
}

// Padding selects extra cells for decoding. It must never extend the
// advertised interval past a cell's actual end if the next cut failed.
fn final_cell(to: f64, duration: f64) -> bool {
    duration > 0. && to >= duration
}

#[allow(clippy::cast_precision_loss)]
fn bounds(index: u64, rate: f64, duration: f64) -> (f64, f64) {
    let rate = if rate > 0. { rate } else { 30. };
    let from = ((index as f64) * CELL * rate + 1e-6).floor() / rate;
    let end = (index as f64 + 1.) * CELL;
    (
        from,
        if duration > 0. {
            end.min(duration)
        } else {
            end
        },
    )
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::cast_possible_truncation
)]
fn cells(app: &App, p: &Project, from: i64, to: i64) -> Vec<Cell> {
    let cache = app.store.cache_dir();
    let mut found = HashMap::<PathBuf, Cell>::new();
    let fps = p.fps();
    if fps <= 0. || !fps.is_finite() {
        return vec![];
    }
    let sources: HashMap<_, _> = p
        .media
        .iter()
        .filter_map(|m| {
            if m.kind != MediaKind::Video {
                return None;
            }
            let original = &super::originals::streamed(app, m)?.original;
            key(original, m.fps, 0)?;
            Some((&m.id, (m, original)))
        })
        .collect();
    if sources.is_empty() {
        return vec![];
    }
    for clip in &p.clips {
        let ClipContent::Video {
            media,
            source_in,
            speed,
            ..
        } = &clip.content
        else {
            continue;
        };
        let Some(&(item, original)) = sources.get(media) else {
            continue;
        };
        let first = clip.start.max(from);
        let end = clip.end().min(to);
        if end <= first {
            continue;
        }
        let at = |f: i64| *source_in + f.saturating_sub(clip.start) as f64 / fps * *speed;
        let (a, b) = (at(first), at(end));
        let low = (a.min(b) - PAD).max(0.);
        let mut high = a.max(b) + PAD;
        if item.duration > 0. {
            high = high.min(item.duration);
        }
        if !high.is_finite() || high < low {
            continue;
        }
        let first_cell = (low / CELL) as u64;
        let last_cell = (high / CELL) as u64;
        // Invalid time ranges cannot allocate unbounded preparation work.
        if last_cell.saturating_sub(first_cell) > 10_000 {
            continue;
        }
        for index in first_cell..=last_cell {
            let (from, to) = bounds(index, item.fps, item.duration);
            if to <= from {
                continue;
            }
            let Some(name) = key(original, item.fps, index) else {
                continue;
            };
            let path = cloud_media::local_path(&cache, &name);
            if let Some(cell) = found.get_mut(&path) {
                cell.first = cell.first.min(first);
                cell.needed_to = cell.needed_to.max(high.min(to));
                continue;
            }
            if found.len() >= 10_000 {
                return vec![];
            }
            found.insert(
                path.clone(),
                Cell {
                    path,
                    url: item.path.clone(),
                    first,
                    from,
                    to,
                    needed_to: high.min(to),
                    last: final_cell(to, item.duration),
                },
            );
        }
    }
    let mut out: Vec<_> = found.into_values().collect();
    out.sort_by(|a, b| {
        a.first
            .cmp(&b.first)
            .then_with(|| a.from.total_cmp(&b.from))
            .then_with(|| a.path.cmp(&b.path))
    });
    out
}

fn covered_to(cell: &Cell, seconds: f64) -> Option<f64> {
    let end = cell.from + seconds;
    if !seconds.is_finite() || seconds <= 0. || end > cell.to + 1.5 {
        return None;
    }
    if end >= cell.to - 0.001 {
        return Some(if cell.last { UNTIL_END } else { cell.to });
    }
    // The project records the container duration, but this file has only
    // picture. Its shorter tail must still cover every cut, including padding.
    (cell.last && end >= cell.needed_to).then_some(end)
}

fn usable(path: &Path, cell: &Cell, stop: &AtomicBool) -> Option<f64> {
    if stop.load(Ordering::Acquire) || !path.is_file() {
        return None;
    }
    let info = probe::info_within(path, Duration::from_secs(60)).ok()?;
    let video = info.first(probe::Kind::Video)?;
    covered_to(cell, video.duration.or(info.format.duration)?)
}

fn cut(cell: &Cell, stop: &AtomicBool) -> Option<f64> {
    let folder = cell.path.parent()?;
    std::fs::create_dir_all(folder).ok()?;
    let ext = cell.path.extension()?.to_str()?;
    let file = tempfile::Builder::new()
        .prefix(".cut-")
        .suffix(&format!(".{ext}"))
        .tempfile_in(folder)
        .ok()?
        .into_temp_path();
    let input = Path::new(&cell.url);
    let mut command = util::ffmpeg_command();
    command
        .args([
            "-v",
            "error",
            "-nostdin",
            "-y",
            "-ss",
            &format!("{:.6}", cell.from),
            "-protocol_whitelist",
            util::protocols(input),
        ])
        .args(util::url_args(input))
        .arg("-i")
        .arg(input)
        .args([
            "-t",
            &format!("{:.6}", cell.to - cell.from),
            "-map",
            "0:v:0",
            "-c:v",
            "copy",
            "-an",
            "-sn",
            "-dn",
        ])
        .arg(&file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    run(command, &file, stop, DEADLINE)?;
    let to = usable(&file, cell, stop)?;
    if stop.load(Ordering::Acquire) {
        return None;
    }
    file.persist(&cell.path).ok()?;
    Some(to)
}

pub(super) fn run(
    command: std::process::Command,
    file: &Path,
    stop: &AtomicBool,
    deadline: Duration,
) -> Option<()> {
    if stop.load(Ordering::Acquire) {
        return None;
    }
    let mut child = Group::spawn(command).ok()?;
    let start = Instant::now();
    let mut moved = start;
    let mut bytes = 0;
    loop {
        if stop.load(Ordering::Acquire) || start.elapsed() >= deadline || moved.elapsed() >= STALL {
            return None;
        }
        if let Some(status) = child.try_wait().ok()? {
            if !status.success() {
                return None;
            }
            break;
        }
        let len = file.metadata().ok()?.len();
        if len > bytes {
            moved = Instant::now();
            bytes = len;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Some(())
}

pub(super) fn gate(path: &Path) -> Arc<Mutex<()>> {
    static CUTS: LazyLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = LazyLock::new(Mutex::default);
    let mut cuts = CUTS.lock();
    cuts.retain(|_, gate| gate.strong_count() > 0);
    let gate = cuts.get(path).and_then(Weak::upgrade).unwrap_or_default();
    cuts.insert(path.to_owned(), Arc::downgrade(&gate));
    gate
}
fn ensure(cell: &Cell, stop: &AtomicBool) -> Option<()> {
    let object = excerpts::object_of(Path::new(&cell.url))?;
    let gate = gate(&cell.path);
    let _guard = loop {
        if stop.load(Ordering::Acquire) {
            return None;
        }
        if let Some(guard) = gate.try_lock_for(Duration::from_millis(200)) {
            break guard;
        }
    };
    let to = usable(&cell.path, cell, stop).or_else(|| {
        if stop.load(Ordering::Acquire)
            || crate::cache_cleanup::free_bytes(cell.path.ancestors().find(|p| p.is_dir())?)
                < crate::cache_cleanup::KEEP_FREE_BYTES
        {
            return None;
        }
        cut(cell, stop)
    })?;
    excerpts::add(
        &object,
        [Excerpt {
            from: cell.from,
            to,
            path: cell.path.clone(),
        }],
    );
    Some(())
}

// Runs from the export worker, never a Tokio worker. Keep the source files
// alive for the full lifetime of the engine, including queueing and retries.
pub(super) fn prepare(
    app: &App,
    project: &Project,
    start: i64,
    end: i64,
    stop: &AtomicBool,
    progress: impl Fn(usize, usize) + Sync,
) -> file_pins::Pins {
    let work = cells(app, project, start, end);
    let pins = file_pins::pin(work.iter().map(|c| &c.path));
    progress(0, work.len());
    if work.is_empty() {
        return pins;
    }
    let next = AtomicUsize::new(0);
    let finished = Mutex::new(0);
    std::thread::scope(|s| {
        for _ in 0..LANES.min(work.len()) {
            let _ = std::thread::Builder::new()
                .name("export excerpt".into())
                .spawn_scoped(s, || {
                    while !stop.load(Ordering::Acquire) {
                        let Some(cell) = work.get(next.fetch_add(1, Ordering::Relaxed)) else {
                            break;
                        };
                        let _ = ensure(cell, stop);
                        let mut done = finished.lock();
                        *done += 1;
                        progress(*done, work.len());
                    }
                });
        }
    });
    pins
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_final_video_cell_can_cover_the_cut_even_when_the_sound_lasts_longer() {
        let mut cell = Cell {
            path: "14.mp4".into(),
            url: String::new(),
            first: 0,
            from: 420.,
            to: 434.889125,
            needed_to: 425.37,
            last: true,
        };
        let picture = 446. / 30.;
        assert_eq!(covered_to(&cell, picture), Some(cell.from + picture));
        assert_eq!(covered_to(&cell, 5.), None);
        cell.last = false;
        assert_eq!(covered_to(&cell, picture), None);
        cell.last = true;
        cell.needed_to = cell.to;
        assert_eq!(covered_to(&cell, picture), None);
        assert_eq!(covered_to(&cell, cell.to - cell.from), Some(UNTIL_END));
    }

    #[test]
    fn excerpt_names_and_frame_grids_match_legacy_cache() {
        assert_eq!(
            key("edit/originals/a.MOV", 29.97, 2).unwrap(),
            "edit/excerpts/originals/a.MOV/cells-30-29.970/2.mov"
        );
        assert!(key("edit/originals/a.webm", 24., 0).is_none());
        assert!(key("edit/../a.mp4", 24., 0).is_none());
        assert_eq!(bounds(1, 30., 36.5), (30., 36.5));
        assert!(!final_cell(bounds(0, 30., 30.4).1, 30.4));
        assert!(final_cell(bounds(1, 30., 30.4).1, 30.4));
        assert!(!final_cell(30., 0.));
        let rate = 30000. / 1001.;
        let (at, end) = bounds(1, rate, 90.);
        assert!((at - 899. / rate).abs() < 1e-8);
        assert_eq!(end, 60.);
    }
    #[test]
    fn a_cancelled_cut_keeps_the_file_and_a_verified_stream_copy_is_video_only() {
        let home = tempfile::tempdir().unwrap();
        let input = home.path().join("in.mp4");
        assert!(util::ffmpeg_command()
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=128x72:d=4:r=30",
                "-f",
                "lavfi",
                "-i",
                "sine=d=4",
                "-c:v",
                "libx264",
                "-g",
                "60",
                "-c:a",
                "aac"
            ])
            .arg(&input)
            .status()
            .unwrap()
            .success());
        let cell = Cell {
            path: home.path().join("1.mp4"),
            url: input.to_string_lossy().into_owned(),
            from: 1.,
            to: 3.,
            needed_to: 3.,
            first: 0,
            last: false,
        };
        let stop = AtomicBool::new(false);
        cut(&cell, &stop).unwrap();
        let info = probe::info(&cell.path).unwrap();
        assert!(info.first(probe::Kind::Audio).is_none());
        let before = std::fs::read(&cell.path).unwrap();
        stop.store(true, Ordering::Release);
        assert!(cut(&cell, &stop).is_none());
        assert_eq!(std::fs::read(&cell.path).unwrap(), before);
    }
}
