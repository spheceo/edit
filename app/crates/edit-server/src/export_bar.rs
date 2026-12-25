//! What an export's bar says, and the room it needs (exports.ts's bar and room, export_prep.ts).
//!
//! The bar (Nov 21, a MacBook Air): an export killed at 29.9% was carried on by itself a second later, reused 6 of
//! its 26 chunks and came out right, but its bar went back to 1%, crawled, and went from 77% to 100% at the end; a
//! fresh export's join said 100% all the while. The engine's fraction counts only the chunks it has left to make
//! (render.rs `export_chunked`: their share of the frames, and 5% for the sound when it's mixed again) and says
//! nothing while it joins. What it writes says the rest, read here without the engine knowing: its plan and the
//! chunks already there (`plan-v1.json`, a file per chunk made, the last export's manifest), the list it joins from,
//! and its file growing as it's joined. So the chunks made before count as done from the start, the join and the
//! sound's mix are said and the join has the end of the bar to itself, and the bar never goes back within an export.
//! Prep (cutting cloud excerpts, copying their sound: Slice 5's) fills the first fifth (`PREP`).
//!
//! The room (#37): its file (and its chunks before they're joined), a share's review copy beside its chunks, and the
//! last export fetched back from the cloud so its unchanged chunks are copied, asked for once and alike at its start,
//! as it starts rendering and when the disk runs out under it, with a margin of a tenth or a gigabyte.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use edit_engine::export::{ExportOptions, Format, Plan, Quality};
use serde_json::Value;

use crate::export_capacity::THIS_MACHINE;

/// The end of the bar a chunked export's join fills.
pub const JOIN_SHARE: f64 = 0.06;
/// The sound mix's share of the engine's fraction when it's mixed again (render.rs `sound_share`).
pub const SOUND_SHARE: f64 = 0.05;
/// Of the join's end of the bar, what its copy fills (by the bytes written); its +faststart pass and frame count the rest.
const JOIN_COPY: f64 = 0.45;
/// A plan written this long before the engine job started is still its own (a disk that keeps times to the second).
const PLAN_SLACK_MS: f64 = 2_000.0;
/// How often the bar looks at what the engine has written.
pub const LOOK_EVERY_MS: u64 = 500;
/// Said while the engine joins its chunks into the file, and while the sound's mix goes on after the picture is done.
pub const JOINING: &str = "joining the pieces into one file";
pub const MIXING: &str = "mixing the sound";
/// How much of the bar prep may fill. The encode takes whatever is left.
pub const PREP: f64 = 0.2;

fn clamp(ratio: f64) -> f64 {
    if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Prep (`prep` 0–1, or `None` when this export has none) fills `PREP`; once the encode reports it fills the rest.
pub fn shown_progress(prep: Option<f64>, encode: Option<f64>) -> f64 {
    let head = prep.map_or(0.0, |prep| clamp(prep) * PREP);
    match (prep, encode) {
        (_, None) => head,
        (None, Some(encode)) => clamp(encode),
        (Some(_), Some(encode)) => head + (1.0 - PREP) * clamp(encode),
    }
}

/// Milliseconds since the epoch a file was last written.
fn modified_ms(meta: &std::fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |since| since.as_secs_f64() * 1000.0)
}

/// Now, in milliseconds since the epoch (as file times are).
pub fn now_ms_f() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |since| since.as_secs_f64() * 1000.0)
}

/// The chunks the last whole export was joined from (`manifest-v1.json`): its file, size, rate and each chunk.
#[derive(Clone, Debug, PartialEq)]
pub struct LastChunks {
    pub output: PathBuf,
    pub size: u64,
    pub fps: f64,
    /// Each chunk's key, first frame in the file and length.
    pub chunks: Vec<(String, i64, i64)>,
}

/// The last export's chunks in `folder`, when its manifest reads whole.
pub fn last_chunks(folder: &Path) -> Option<LastChunks> {
    let text = std::fs::read_to_string(folder.join("manifest-v1.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let output = PathBuf::from(value.get("output")?.as_str()?);
    let size = value.get("size")?.as_u64()?;
    let fps = value.get("fps")?.as_f64()?;
    let listed = value.get("chunks")?.as_array()?;
    let chunks: Vec<(String, i64, i64)> = listed
        .iter()
        .filter_map(|one| {
            Some((
                one.get("key")?.as_str()?.to_owned(),
                one.get("at")?.as_i64()?,
                one.get("frames")?.as_i64()?,
            ))
        })
        .collect();
    (chunks.len() == listed.len() && !chunks.is_empty()).then_some(LastChunks {
        output,
        size,
        fps,
        chunks,
    })
}

/// An engine job's chunks as it planned them (`plan-v1.json`, chunks.rs `write_plan`).
#[derive(Clone, Debug, PartialEq)]
pub struct ChunkPlan {
    pub extension: String,
    /// Each chunk's key and frames `[start, end)`.
    pub chunks: Vec<(String, i64, i64)>,
    pub frames: i64,
}

/// The plan in a chunk folder, as it reads.
pub fn read_plan(folder: &Path) -> Option<ChunkPlan> {
    let text = std::fs::read_to_string(folder.join("plan-v1.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let extension = value.get("extension")?.as_str()?.to_owned();
    let chunks: Vec<(String, i64, i64)> = value
        .get("chunks")?
        .as_array()?
        .iter()
        .filter_map(|one| {
            Some((
                one.get("key")?.as_str()?.to_owned(),
                one.get("start")?.as_i64()?,
                one.get("end")?.as_i64()?,
            ))
        })
        .collect();
    let frames = chunks
        .iter()
        .map(|(_, start, end)| (end - start).max(0))
        .sum();
    Some(ChunkPlan {
        extension,
        chunks,
        frames,
    })
}

/// The plan in chunk folder `dir` and the share of its frames already made: chunk files from before `since` (any,
/// with `since` `None`), and the chunks the engine copies out of the last export. `None` with no plan, or one older
/// than `since` (another run's).
pub fn made_share(
    dir: &Path,
    since: Option<f64>,
    last: Option<&LastChunks>,
) -> Option<(ChunkPlan, f64)> {
    let meta = std::fs::metadata(dir.join("plan-v1.json")).ok()?;
    if since.is_some_and(|since| modified_ms(&meta) < since - PLAN_SLACK_MS) {
        return None;
    }
    let plan = read_plan(dir)?;
    if plan.frames <= 0 {
        return None;
    }
    let old: HashMap<&str, i64> = match last {
        Some(last) if std::fs::metadata(&last.output).is_ok_and(|meta| meta.len() == last.size) => {
            last.chunks
                .iter()
                .map(|(key, _, frames)| (key.as_str(), *frames))
                .collect()
        }
        _ => HashMap::new(),
    };
    let mut made = 0;
    for (key, start, end) in &plan.chunks {
        let frames = (end - start).max(0);
        match std::fs::metadata(dir.join(format!("{key}.{}", plan.extension))) {
            Ok(own) => {
                if since.is_none_or(|since| modified_ms(&own) < since) {
                    made += frames;
                }
            }
            Err(_) => {
                if since.is_some() && old.get(key.as_str()) == Some(&frames) {
                    made += frames;
                }
            }
        }
    }
    let share = made as f64 / plan.frames as f64;
    Some((plan, share))
}

struct Join {
    at: f64,
    expected: f64,
    written: u64,
    grew: f64,
    copied: Option<f64>,
}

/// One export's bar (0–1 of its encode; `shown_progress` adds its prep).
pub struct ExportBar {
    folder: PathBuf,
    /// The share of the video made before this engine job; `None` until its plan is read.
    pub made: Option<f64>,
    plan: Option<ChunkPlan>,
    settled: bool,
    since: f64,
    engine: f64,
    heard: bool,
    mixing: bool,
    picture: bool,
    mix_done: bool,
    join: Option<Join>,
    last_read: Option<LastChunks>,
    partial: PathBuf,
}

impl ExportBar {
    pub fn new(folder: PathBuf, audio: bool) -> Self {
        Self {
            folder,
            made: None,
            plan: None,
            settled: false,
            since: 0.0,
            engine: 0.0,
            heard: false,
            mixing: audio,
            picture: false,
            mix_done: false,
            join: None,
            last_read: None,
            partial: PathBuf::new(),
        }
    }

    /// A new engine job starts (`since`: the time just before it did), making `partial`.
    pub fn engine_begins(&mut self, since: f64, partial: PathBuf) {
        self.partial = partial;
        self.made = None;
        self.plan = None;
        self.settled = false;
        self.since = since;
        self.engine = 0.0;
        self.heard = false;
        self.picture = false;
        self.mix_done = false;
        self.join = None;
    }

    /// The engine's fraction (0–1).
    pub fn hear(&mut self, fraction: f64) {
        self.engine = clamp(fraction);
        self.heard = true;
    }

    /// Whether the bar can be said: its plan read, or none to read.
    pub fn ready(&self) -> bool {
        self.plan.is_some() || self.settled
    }

    /// The encode's share of the bar now, 0–1.
    pub fn encode(&self) -> f64 {
        if self.plan.is_none() {
            return self.engine;
        }
        let made = self.made.unwrap_or(0.0);
        let sound = if self.mixing { SOUND_SHARE } else { 0.0 };
        let render = if self.join.is_some() {
            1.0
        } else {
            (self.engine + (1.0 - sound) * made).min(1.0)
        };
        (1.0 - JOIN_SHARE) * render + JOIN_SHARE * self.joined()
    }

    /// What it's on, when it's past its frames: the sound's mix after the picture, or the join.
    pub fn phase(&self) -> Option<&'static str> {
        if self.join.is_some() {
            Some(JOINING)
        } else if self.picture && self.mixing && !self.mix_done {
            Some(MIXING)
        } else {
            None
        }
    }

    fn joined(&self) -> f64 {
        let Some(join) = &self.join else {
            return 0.0;
        };
        let copy = if join.expected > 0.0 {
            (join.written as f64 / join.expected).min(1.0)
        } else {
            0.0
        };
        let Some(copied) = join.copied else {
            return JOIN_COPY * copy;
        };
        let took = (copied - join.at).max(1_000.0);
        let rest = 1.0 - (-(now_ms_f() - copied) / took).exp();
        (JOIN_COPY + (1.0 - JOIN_COPY) * rest).min(0.99)
    }

    fn chunk_file(&self, plan: &ChunkPlan, key: &str) -> PathBuf {
        self.folder.join(format!("{key}.{}", plan.extension))
    }

    /// Looks at what the engine has written: its plan, the sound's mix, the join.
    pub fn look(&mut self) {
        if self.plan.is_none() && !self.settled {
            let heard_before = self.heard;
            self.last_read = last_chunks(&self.folder);
            match made_share(&self.folder, Some(self.since), self.last_read.as_ref()) {
                Some((plan, made)) => {
                    self.plan = Some(plan);
                    self.made = Some(made);
                }
                None if heard_before => self.settled = true,
                None => {}
            }
        }
        let Some(plan) = self.plan.clone() else {
            return;
        };
        let mut sound = self.partial.as_os_str().to_owned();
        sound.push(".sound.m4a");
        let sound = PathBuf::from(sound);
        if !self.mix_done {
            let with = |ending: &str| {
                let mut path = sound.as_os_str().to_owned();
                path.push(ending);
                PathBuf::from(path).exists()
            };
            let mixed = sound.exists();
            if mixed {
                self.mix_done = true;
            }
            if mixed || with(".mixing.m4a") || with(".mix.f32") {
                self.mixing = true;
            }
        }
        if self.join.is_none() {
            let mut list = self.partial.as_os_str().to_owned();
            list.push(".chunks.txt");
            if PathBuf::from(list).exists() {
                let sizes: Vec<Option<u64>> = plan
                    .chunks
                    .iter()
                    .map(|(key, _, _)| {
                        std::fs::metadata(self.chunk_file(&plan, key))
                            .ok()
                            .map(|meta| meta.len())
                    })
                    .collect();
                let last_frames: i64 = self.last_read.as_ref().map_or(0, |last| {
                    last.chunks.iter().map(|(_, _, frames)| frames).sum()
                });
                let old = match &self.last_read {
                    Some(last) if last_frames > 0 => {
                        let missing: i64 = plan
                            .chunks
                            .iter()
                            .zip(&sizes)
                            .filter(|(_, size)| size.is_none())
                            .map(|((_, start, end), _)| end - start)
                            .sum();
                        missing as f64 * (last.size as f64 / last_frames as f64)
                    }
                    _ => 0.0,
                };
                let own: u64 = sizes.iter().flatten().sum();
                let heard = std::fs::metadata(&sound).map_or(0, |meta| meta.len());
                let now = now_ms_f();
                self.join = Some(Join {
                    at: now,
                    expected: own as f64 + old + heard as f64,
                    written: 0,
                    grew: now,
                    copied: None,
                });
            } else if self.mixing
                && !self.mix_done
                && !self.picture
                && self.engine >= (1.0 - SOUND_SHARE) * (1.0 - self.made.unwrap_or(0.0)) - 0.005
            {
                let copied: Vec<&str> = self
                    .last_read
                    .as_ref()
                    .map(|last| last.chunks.iter().map(|(key, _, _)| key.as_str()).collect())
                    .unwrap_or_default();
                self.picture = plan.chunks.iter().all(|(key, _, _)| {
                    self.chunk_file(&plan, key).exists() || copied.contains(&key.as_str())
                });
            }
        }
        let partial = self.partial.clone();
        if let Some(join) = self.join.as_mut() {
            let now = now_ms_f();
            let written = std::fs::metadata(&partial).map_or(0, |meta| meta.len());
            if written > join.written {
                join.written = written;
                join.grew = now;
            }
            let still = join.written > 0 && now - join.grew >= 3.0 * LOOK_EVERY_MS as f64;
            if join.copied.is_none()
                && (join.expected <= 0.0 || join.written as f64 >= join.expected * 0.98 || still)
            {
                join.copied = Some(now);
            }
        }
    }

    /// The bytes the join has written so far (0 before it starts): the engine says nothing while it joins, so its
    /// watcher counts the file growing as the export moving. A 2.5-hour export joined onto a USB disk at ~25 MB/s
    /// took 6 minutes of the 8 its watcher allowed (JJ, Dec 18).
    pub fn joined_bytes(&self) -> u64 {
        self.join.as_ref().map_or(0, |join| join.written)
    }
}

// ---------------------------------------------------------------- the room

const GB: f64 = 1e9;

/// What an export writes, for the room it needs: its file, a share's review copy, the last export fetched back, and
/// the share of its chunks already written (only the rest is asked for again).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sizes {
    pub bytes: u64,
    pub review: u64,
    pub restore: u64,
    pub made: f64,
}

/// About how many bytes an export's file is, by the engine's own rate (export.rs `video_bitrate`) and its sound.
/// Audio and stills are small: 0.
pub fn export_bytes(options: &ExportOptions, plan: &Plan, fps: f64) -> u64 {
    if !matches!(options.format, Format::H264 | Format::Hevc | Format::Prores) {
        return 0;
    }
    let seconds = ((plan.end - plan.start) as f64 / fps.max(1.0)).max(0.0);
    let pixels = f64::from(plan.width) * f64::from(plan.height) * fps;
    let bits = match options.quality {
        Quality::High => 0.14,
        Quality::Balanced => 0.08,
        Quality::Small => 0.045,
    };
    let video = if options.format == Format::Prores {
        pixels * 2.5
    } else if let Some(target) = options.target_mb {
        target * 8_000_000.0 / seconds.max(1.0)
    } else {
        pixels
            * bits
            * if options.format == Format::Hevc {
                0.6
            } else {
                1.0
            }
    };
    let audio = if plan.audio { 256_000.0 } else { 0.0 };
    ((video + audio) / 8.0 * seconds).ceil() as u64
}

/// About how big an export's file is: the last export like it here, scaled to this one's length and a quarter more,
/// when that's less than `export_bytes`' reckoning; else that.
pub fn expected_bytes(
    options: &ExportOptions,
    plan: &Plan,
    fps: f64,
    last: Option<&LastChunks>,
) -> u64 {
    let estimate = export_bytes(options, plan, fps);
    let Some(last) = last else {
        return estimate;
    };
    if estimate == 0 || last.size == 0 || last.fps <= 0.0 || options.target_mb.is_some() {
        return estimate;
    }
    let wanted = if options.format == Format::Prores {
        "mov"
    } else {
        "mp4"
    };
    let same_kind = last
        .output
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case(wanted));
    if !same_kind {
        return estimate;
    }
    let frames: i64 = last
        .chunks
        .iter()
        .map(|(_, _, frames)| frames.max(&0))
        .sum();
    if frames <= 0 {
        return estimate;
    }
    let per_second = last.size as f64 / (frames as f64 / last.fps);
    let seconds = ((plan.end - plan.start) as f64 / fps.max(1.0)).max(0.0);
    estimate.min((per_second * seconds * 1.25).ceil() as u64)
}

/// About how big a share's review copy of `seconds` is (720p at 3 Mbit/s, the sound at 128k).
pub fn review_bytes(seconds: f64) -> u64 {
    (seconds * ((3_000_000.0 + 128_000.0) / 8.0) * 1.1).ceil() as u64
}

/// The disk a path is on (its nearest folder that's there); `None` when it can't be told.
pub fn device_of(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mut at = Some(path);
        while let Some(path) = at {
            if let Ok(meta) = std::fs::metadata(path) {
                return Some(meta.dev());
            }
            at = path.parent();
        }
        None
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// The room an export needs on each disk it writes to: its chunks still to write and a review copy in `cache`, its
/// joined file and the last export fetched back in `output_dir`, with a margin; both on one disk, one sum.
pub fn export_need(
    sizes: Sizes,
    cache: &Path,
    output_dir: &Path,
    device: &dyn Fn(&Path) -> Option<u64>,
) -> Vec<(PathBuf, f64)> {
    let margin = (sizes.bytes as f64 * 0.1).max(GB);
    let chunks = sizes.bytes as f64 * (1.0 - clamp(sizes.made));
    let mut need: Vec<(Option<u64>, PathBuf, f64)> = Vec::new();
    for (path, more) in [
        (cache, chunks + sizes.review as f64),
        (output_dir, sizes.bytes as f64 + sizes.restore as f64),
    ] {
        let disk = device(path);
        match need
            .iter_mut()
            .find(|(had, _, _)| had.is_some() && *had == disk)
        {
            Some(had) => had.2 += more,
            None => need.push((disk, path.to_path_buf(), margin + more)),
        }
    }
    need.into_iter()
        .map(|(_, path, bytes)| (path, bytes))
        .collect()
}

/// The free bytes an export needs on the cache's disk.
pub fn room_wanted(
    sizes: Sizes,
    cache: &Path,
    output_dir: &Path,
    device: &dyn Fn(&Path) -> Option<u64>,
) -> u64 {
    let disk = device(cache);
    export_need(sizes, cache, output_dir, device)
        .into_iter()
        .find(|(path, _)| device(path) == disk)
        .map_or(0, |(_, bytes)| bytes.ceil() as u64)
}

/// How many bytes the disks are short of for an export (0: there's room).
pub fn room_short(
    sizes: Sizes,
    cache: &Path,
    output_dir: &Path,
    free: &dyn Fn(&Path) -> u64,
    device: &dyn Fn(&Path) -> Option<u64>,
) -> u64 {
    if sizes.bytes == 0 && sizes.review == 0 && sizes.restore == 0 {
        return 0;
    }
    export_need(sizes, cache, output_dir, device)
        .into_iter()
        .map(|(path, wanted)| (wanted - free(&path) as f64).max(0.0).ceil() as u64)
        .max()
        .unwrap_or(0)
}

/// Gigabytes as storage.ts `gb` says them: two decimals under 10 GB, one up to 100, whole past; trailing zeros trimmed.
pub fn gb(bytes: f64) -> String {
    let value = bytes.max(0.0) / GB;
    let trimmed = |text: String| {
        if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.').to_owned()
        } else {
            text
        }
    };
    if bytes >= 100.0 * GB {
        format!("{}", value.round())
    } else if bytes >= 10.0 * GB {
        trimmed(format!("{value:.1}"))
    } else {
        trimmed(format!("{value:.2}"))
    }
}

/// "<what> needs about X GB free and this computer has Y GB. Free some space, then <then>." (storage.ts `roomLine`). What
/// it needs is rounded up and what's there down, so a hair short never reads as the same number twice (#245: "needs
/// about 3.4 GB free and this Mac has 3.4 GB").
pub fn room_line(what: &str, need: f64, has: f64, then: &str) -> String {
    let step = |bytes: f64| match bytes {
        bytes if bytes >= 100.0 * GB => GB,
        bytes if bytes >= 10.0 * GB => GB / 10.0,
        _ => GB / 100.0,
    };
    let has = has.max(0.0);
    format!(
        "{what} needs about {} GB free and {THIS_MACHINE} has {} GB. Free some space, then {then}.",
        gb((need / step(need) - 1e-6).ceil() * step(need)),
        gb((has / step(has) + 1e-6).floor() * step(has))
    )
}

/// Why the disks can't hold an export, or `None`: in one line with the numbers, before anything is written.
pub fn room_for(
    sizes: Sizes,
    cache: &Path,
    output_dir: &Path,
    free: &dyn Fn(&Path) -> u64,
    device: &dyn Fn(&Path) -> Option<u64>,
) -> Option<String> {
    if sizes.bytes == 0 && sizes.review == 0 && sizes.restore == 0 {
        return None;
    }
    for (path, wanted) in export_need(sizes, cache, output_dir, device) {
        let has = free(&path) as f64;
        if has < wanted {
            let what = if path == cache || device(&path) == device(cache) {
                "This export".to_owned()
            } else {
                format!("This export (into {})", path.display())
            };
            return Some(room_line(
                &what,
                wanted,
                has,
                "export it again, or export a shorter span, a smaller size or a lower quality",
            ));
        }
    }
    None
}

/// What a person is told when work needs `short` bytes more than the disk has.
pub fn disk_full(short: u64) -> String {
    format!(
        "Your disk is full: free about {} GB, then press Retry.",
        (short as f64 / GB).ceil().max(1.0)
    )
}

/// Whether a failure is the disk running out.
pub fn out_of_space(said: &str) -> bool {
    let lower = said.to_lowercase();
    lower.contains("enospc")
        || lower.contains("no space left on device")
        || lower.contains("disk is full")
}

/// Progress of both preparation queues. Show the one with more items left,
/// preferring footage on a tie. Counts can arrive after the plan changed.
pub fn prep_line(video: (usize, usize), sound: (usize, usize)) -> Option<(String, f64)> {
    let (v, n) = video;
    let (s, m) = sound;
    if n == 0 && m == 0 {
        return None;
    }
    let (name, done, total) =
        if n == 0 || (m > 0 && (m as i128 - s as i128) > (n as i128 - v as i128)) {
            ("copying the sound", s, m)
        } else {
            ("cutting the footage", v, n)
        };
    let fraction = (v.min(n) as f64 + s.min(m) as f64) / (n as f64 + m as f64);
    Some((format!("{name}, {} of {total}", done.min(total)), fraction))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hair_short_of_room_never_reads_as_the_same_number_twice() {
        let said = room_line(
            "Drawing it",
            3.4021 * GB,
            3.3987 * GB,
            "it goes on by itself",
        );
        assert_eq!(said, format!("Drawing it needs about 3.41 GB free and {THIS_MACHINE} has 3.39 GB. Free some space, then it goes on by itself."));
        let said = room_line("Drawing it", 41.02 * GB, 40.98 * GB, "again");
        assert!(
            said.contains("about 41.1 GB") && said.contains("has 40.9 GB"),
            "{said}"
        );
    }

    #[test]
    fn preparation_shows_the_larger_backlog_and_weights_each_file_equally() {
        assert_eq!(prep_line((0, 0), (0, 0)), None);
        assert_eq!(
            prep_line((3, 4), (1, 4)),
            Some(("copying the sound, 1 of 4".into(), 0.5))
        );
        assert_eq!(
            prep_line((1, 2), (3, 4)),
            Some(("cutting the footage, 1 of 2".into(), 4. / 6.))
        );
        assert_eq!(
            prep_line((0, 0), (4, 3)),
            Some(("copying the sound, 3 of 3".into(), 1.))
        );
    }

    #[test]
    fn prep_fills_a_fifth_and_the_encode_the_rest() {
        assert_eq!(shown_progress(None, Some(0.5)), 0.5);
        assert!((shown_progress(Some(0.5), None) - 0.1).abs() < 1e-9);
        assert!((shown_progress(Some(1.0), Some(0.5)) - 0.6).abs() < 1e-9);
        assert_eq!(shown_progress(Some(1.0), Some(1.0)), 1.0);
    }

    #[test]
    fn room_is_one_sum_on_one_disk_and_said_with_its_numbers() {
        let one = |_: &Path| Some(1);
        let sizes = Sizes {
            bytes: 5_000_000_000,
            ..Sizes::default()
        };
        let need = export_need(sizes, Path::new("/cache"), Path::new("/out"), &one);
        assert_eq!(need.len(), 1);
        assert_eq!(need[0].1, 1e9 + 5e9 + 5e9);
        let said = room_for(
            sizes,
            Path::new("/cache"),
            Path::new("/out"),
            &|_| 2_000_000_000,
            &one,
        )
        .unwrap();
        assert_eq!(said, format!("This export needs about 11 GB free and {THIS_MACHINE} has 2 GB. Free some space, then export it again, or export a shorter span, a smaller size or a lower quality."));
        assert_eq!(
            room_short(
                sizes,
                Path::new("/cache"),
                Path::new("/out"),
                &|_| 2_000_000_000,
                &one
            ),
            9_000_000_000
        );
        // Half its chunks made: only the rest asked for again.
        let half = Sizes { made: 0.5, ..sizes };
        assert_eq!(
            room_wanted(half, Path::new("/cache"), Path::new("/out"), &one),
            8_500_000_000
        );
        assert_eq!(gb(2.96e9), "2.96");
        assert_eq!(gb(3e9), "3");
        assert_eq!(gb(12.5e9), "12.5");
        assert_eq!(
            disk_full(1),
            "Your disk is full: free about 1 GB, then press Retry."
        );
    }

    #[test]
    fn a_files_size_follows_the_last_export_like_it() {
        let options = ExportOptions::default();
        let plan = Plan {
            start: 0,
            end: 300,
            width: 1920,
            height: 1080,
            audio: true,
            focus: None,
        };
        let estimate = export_bytes(&options, &plan, 30.0);
        assert!(estimate > 0);
        let last = LastChunks {
            output: PathBuf::from("/x/a.mp4"),
            size: 1_000_000,
            fps: 30.0,
            chunks: vec![("k".to_owned(), 0, 300)],
        };
        assert_eq!(
            expected_bytes(&options, &plan, 30.0, Some(&last)),
            1_250_000
        );
        let mov = LastChunks {
            output: PathBuf::from("/x/a.mov"),
            ..last
        };
        assert_eq!(expected_bytes(&options, &plan, 30.0, Some(&mov)), estimate);
    }

    #[test]
    fn a_join_growing_is_heard_after_its_copy_is_called_done() {
        let dir = tempfile::tempdir().unwrap();
        let since = now_ms_f() - 1_000.0;
        std::fs::write(
            dir.path().join("plan-v1.json"),
            r#"{"version":1,"extension":"mp4","chunks":[{"start":0,"end":100,"key":"a"}]}"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("a.mp4"), b"x").unwrap();
        let partial = dir.path().join("out.partial.mp4");
        std::fs::write(dir.path().join("out.partial.mp4.chunks.txt"), b"").unwrap();
        let mut bar = ExportBar::new(dir.path().to_path_buf(), false);
        bar.engine_begins(since, partial.clone());
        bar.look();
        assert_eq!(bar.joined_bytes(), 0);
        // Past what its chunks hold (its copy said done), still written to: the index, the rest of a slow disk.
        std::fs::write(&partial, vec![0u8; 10]).unwrap();
        bar.look();
        assert_eq!(bar.phase(), Some(JOINING));
        std::fs::write(&partial, vec![0u8; 20]).unwrap();
        bar.look();
        assert_eq!(bar.joined_bytes(), 20);
    }

    #[test]
    fn chunks_made_before_count_as_done() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("plan-v1.json"),
            r#"{"version":1,"extension":"mp4","chunks":[{"start":0,"end":100,"key":"a"},{"start":100,"end":400,"key":"b"}]}"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("a.mp4"), b"x").unwrap();
        let (plan, made) = made_share(dir.path(), None, None).unwrap();
        assert_eq!(plan.frames, 400);
        assert!((made - 0.25).abs() < 1e-9);
        // A job that started before the plan was written: none of its chunks are from before it.
        assert_eq!(
            made_share(dir.path(), Some(now_ms_f() + 60_000.0), None),
            None
        );
    }
}
