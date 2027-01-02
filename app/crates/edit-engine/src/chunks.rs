//! Chunked exports (Oct 18): a re-export redoes only what changed.
//!
//! Re-exports are common (15-Year-Old was exported six times, Mom & Teen
//! three) and each redid the whole picture, 5 to 16 minutes. So the picture
//! is encoded in chunks, each its own file starting on a keyframe, named by
//! what's on screen in it: every frame's scene (`evaluate_seen`) with clip ids
//! left out and media named by their content (`media_key`), the picture's
//! settings, its encoder profile (`export::EncoderProfile::key`) and the
//! version of what drawing and encoding mean ([`RENDER_VERSION`]). A chunk ends
//! on a cut whose frame's hash is a multiple of [`CUT_EVERY`] (one cut in
//! four), at least `MIN_SECONDS` in and at most `MAX_SECONDS`: content decides
//! where chunks end, so trimming a clip changes the chunk around it and the
//! ones after keep their boundaries rather than every chunk after the trim
//! changing.
//!
//! Nov 30 (the render farm): chunks were up to 120 s and keyed by a hash of
//! the code that draws them (`EDIT_RENDER_SOURCE`, build.rs), so a one-line
//! change redid up to two minutes, and every nightly changed every key and
//! threw every kept chunk away. Now a chunk is at most 30 s (the unit a farm
//! machine takes, and what a change costs), and it's keyed by
//! [`RENDER_VERSION`], bumped by hand when what an export looks like changes;
//! a test (`the_render_version_is_looked_at_when_the_render_code_changes`)
//! fails when that code changes, so whoever changed it decides.
//!
//! Chunks are also kept by content, whatever export made them, in the chunk
//! cache ([`cache_dir`], `<cache>/render-chunks/<key>.mp4`): what the farm and
//! the idle pre-render (apps/server/src/export_farm.ts) render into, and where
//! an export looks after its own folder. The server keeps that folder within
//! its budget, and the shared profile's chunks also in R2 (`edit/render-chunks/`),
//! so any machine reuses any machine's.
//!
//! The finished file is the chunks joined without re-encoding (FFmpeg's
//! concat), and the export remembers where each chunk sits in it
//! (`<cache>/export-chunks/<project>/manifest-v1.json`). A re-export copies
//! the chunks that didn't change out of that file (nothing extra is kept on
//! disk) and renders the rest; the sound too when nothing heard changed. The
//! chunks of an export that stopped part-way (cancelled, Edit quit) stay in
//! that folder, so running it again carries on.
//!
//! That folder and its manifest are the last *whole* export's alone (Nov 23,
//! Boyfriends, 2 h 6 min: every picture-beneath a graphic, every range and
//! motion sample was an export of the same project into the same folder, so
//! each replaced the manifest with its own few frames and deleted the files of
//! whatever ran beside it; a re-export reused 0 of 159 chunks, failed on its
//! own deleted chunks and went round whole in 47 minutes). An export of a part
//! has a folder of its own (`render::chunk_name`), and one export at a time
//! works in a folder ([`take`]).

use std::collections::{BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use edit_core::{evaluate_seen, Layer, Project, Scene};
use serde::{Deserialize, Serialize};

use crate::export::Plan;

/// A chunk is at least this long unless the export is shorter...
pub const MIN_SECONDS: f64 = 10.0;
/// ...and at most this long.
pub const MAX_SECONDS: f64 = 30.0;
/// A chunk may end on a cut whose frame's hash is a multiple of this.
pub const CUT_EVERY: u64 = 4;
/// What drawing and encoding a frame mean. Bump it by hand when a change
/// makes an export look different (the compositor, effects, text, colour,
/// encoder settings): every chunk is made again. A change that doesn't leaves
/// every kept chunk good, whatever the build.
pub const RENDER_VERSION: u32 = 7;
/// A new layout of the manifest or the keys is a new version.
const VERSION: u32 = 1;
pub const MANIFEST: &str = "manifest-v1.json";
const PLAN: &str = "plan-v1.json";
/// The file being joined beside its render ([`Joining`]).
pub const JOINING: &str = "joining-v1.json";

/// Frames `[start, end)` of the timeline and what's in them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chunk {
    pub start: i64,
    pub end: i64,
    pub key: String,
}

impl Chunk {
    pub fn frames(&self) -> i64 {
        self.end - self.start
    }
}

/// What a file holds, as a key: its `media_key`; for a cloud original read
/// through a presigned URL (new every export), its object without the
/// signature: objects are named by their content and never change.
pub fn content_key(path: &Path) -> String {
    crate::util::url_object(path).unwrap_or_else(|| crate::media::media_key(path))
}

fn hasher(seed: &str) -> std::collections::hash_map::DefaultHasher {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    seed.hash(&mut hasher);
    hasher
}

/// A frame's content: the scene without clip ids, its media by content.
fn frame_hash(scene: &Scene, key: &mut dyn FnMut(&str) -> String) -> u64 {
    let mut hasher = hasher("frame");
    frame_text(scene, key).hash(&mut hasher);
    hasher.finish()
}

/// What `frame_hash` hashes.
fn frame_text(scene: &Scene, key: &mut dyn FnMut(&str) -> String) -> String {
    let mut scene = scene.clone();
    for layer in &mut scene.layers {
        match layer {
            Layer::Video {
                clip,
                media,
                media_size,
                masks,
                ..
            } => {
                clip.clear();
                *media = key(media);
                // Only the masks need the source's size; without masks it's left out below.
                if masks.is_empty() {
                    *media_size = [0, 0];
                }
            }
            Layer::Text { clip, .. } => clip.clear(),
            Layer::Waveform { clip, sources, .. } => {
                clip.clear();
                for source in sources {
                    source.media = key(&source.media);
                }
            }
            // A glitch's pattern is seeded by the frame's place on the
            // timeline; with no glitch it draws nothing, so it isn't part of
            // what's on screen. Kept, it made every frame under a blur or a
            // vignette new when the timeline shifted: card 1's teasers grew
            // 2.1 s and 105 of its 127 chunks were rendered again (Oct 29).
            Layer::Adjustment { glitch, .. } => {
                if glitch.amount == 0.0 {
                    glitch.seed = 0.0;
                }
            }
            Layer::Solid { .. } => {}
        }
    }
    // A layer with no masks hashes as it did before media masks existed (#182), so the update that brought them
    // didn't make every chunk of every edit new: their empty fields are taken out of what's hashed.
    format!("{scene:?}").replace(", media_size: [0, 0], masks: []", "")
}

/// The clips on screen, in order: a change is a cut, where a chunk may end.
fn clips(scene: &Scene) -> Vec<&str> {
    scene
        .layers
        .iter()
        .filter_map(|layer| match layer {
            Layer::Video { clip, .. } | Layer::Text { clip, .. } | Layer::Waveform { clip, .. } => {
                Some(clip.as_str())
            }
            Layer::Adjustment { .. } | Layer::Solid { .. } => None,
        })
        .collect()
}

/// Splits `plan`'s frames into chunks keyed by their content and `settings`
/// (whatever else changes the encoded picture: size, codec, bitrate, encoder
/// profile). `contents`
/// names media by what they are, where the server knows it (exports.ts
/// `contentsOf`: a graphic by its code, footage by its cloud source): the same
/// picture attached again, or read from another place, keeps its chunks. Media
/// it doesn't name are keyed by their file, as before.
pub fn split(
    project: &Project,
    plan: &Plan,
    settings: &str,
    contents: &HashMap<String, String>,
) -> Vec<Chunk> {
    let fps = project.fps();
    let shortest = (MIN_SECONDS * fps).round() as i64;
    let longest = (MAX_SECONDS * fps).round() as i64;
    let mut keys: HashMap<String, String> = HashMap::new();
    let mut key = |media: &str| -> String {
        keys.entry(media.to_owned())
            .or_insert_with(|| {
                if let Some(content) = contents.get(media) {
                    return content.clone();
                }
                project.media(media).map_or_else(
                    || format!("missing:{media}"),
                    |found| content_key(Path::new(&found.path)),
                )
            })
            .clone()
    };
    let begin = || {
        let mut one = hasher("render");
        RENDER_VERSION.hash(&mut one);
        VERSION.hash(&mut one);
        settings.hash(&mut one);
        let mut two = hasher("second");
        settings.hash(&mut two);
        (one, two)
    };
    let mut out = Vec::new();
    let mut start = plan.start;
    let mut hashes = begin();
    let mut previous: Vec<String> = Vec::new();
    for frame in plan.start..plan.end {
        let scene = evaluate_seen(project, frame);
        let hash = frame_hash(&scene, &mut key);
        let now: Vec<String> = clips(&scene).into_iter().map(str::to_owned).collect();
        let length = frame - start;
        let cut = now != previous;
        if length >= longest || (length >= shortest && cut && hash.is_multiple_of(CUT_EVERY)) {
            out.push(finish(start, frame, hashes));
            start = frame;
            hashes = begin();
        }
        hashes.0.write_u64(hash);
        hashes
            .1
            .write_u64(hash.rotate_left(17) ^ 0x9e37_79b9_7f4a_7c15);
        previous = now;
    }
    out.push(finish(start, plan.end, hashes));
    out
}

fn finish(
    start: i64,
    end: i64,
    (mut one, mut two): (
        std::collections::hash_map::DefaultHasher,
        std::collections::hash_map::DefaultHasher,
    ),
) -> Chunk {
    (end - start).hash(&mut one);
    (end - start).hash(&mut two);
    Chunk {
        start,
        end,
        key: format!("{:016x}{:016x}", one.finish(), two.finish()),
    }
}

/// One chunk of a finished export: where it sits in the file (frames).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    pub key: String,
    pub at: i64,
    pub frames: i64,
}

/// The last finished export of a project, as the next one can reuse it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub output: PathBuf,
    /// The file as it was written: changed or gone, nothing is reused.
    pub size: u64,
    pub modified_ns: u64,
    pub fps: f64,
    pub chunks: Vec<Saved>,
    /// The sound's key, when the file has sound.
    pub sound: Option<String>,
    /// The whole file's key ([`whole_key`]): the same again is a twin of it, not a join.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whole: Option<String>,
}

/// Everything a joined file is made of: its chunks in order, its sound, its chapters and its format.
pub fn whole_key(
    chunks: &[Chunk],
    sound: Option<&str>,
    chapters: Option<&str>,
    format: &str,
) -> String {
    let mut hashes = (
        std::collections::hash_map::DefaultHasher::new(),
        std::collections::hash_map::DefaultHasher::new(),
    );
    1_u8.hash(&mut hashes.1);
    for hash in [&mut hashes.0, &mut hashes.1] {
        (VERSION, format, sound, chapters, chunks.len()).hash(hash);
        for chunk in chunks {
            (&chunk.key, chunk.frames()).hash(hash);
        }
    }
    format!("{:016x}{:016x}", hashes.0.finish(), hashes.1.finish())
}

/// The folder a project's chunks and manifest live in.
pub fn folder(cache: &Path, project: &str) -> PathBuf {
    let safe: String = project
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    cache.join("export-chunks").join(safe)
}

fn stamp(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some((meta.len(), u64::try_from(modified.as_nanos()).ok()?))
}

impl Manifest {
    /// The last export's manifest when its file is still as it was written.
    pub fn load(dir: &Path, fps: f64) -> Option<Manifest> {
        Self::load_with_archive(dir, fps, None)
    }

    pub(crate) fn load_with_archive(
        dir: &Path,
        fps: f64,
        archive: Option<(&Manifest, &Path)>,
    ) -> Option<Manifest> {
        let text = std::fs::read_to_string(dir.join(MANIFEST)).ok()?;
        let mut manifest: Manifest = serde_json::from_str(&text).ok()?;
        if let Some((prior, copy)) = archive {
            if *prior == manifest && !manifest.output.try_exists().ok()? {
                let (len, ns) = stamp(copy)?;
                if len != manifest.size {
                    return None;
                }
                manifest.output = copy.to_owned();
                manifest.modified_ns = ns;
            }
        }
        let (size, modified_ns) = stamp(&manifest.output)?;
        (manifest.version == VERSION
            && manifest.fps == fps
            && manifest.size == size
            && manifest.modified_ns == modified_ns)
            .then_some(manifest)
    }

    /// Remembers `output` (finished, in its place) as made of `chunks`.
    pub fn save(
        dir: &Path,
        output: &Path,
        fps: f64,
        chunks: &[Chunk],
        sound: Option<String>,
        whole: String,
    ) -> Result<(), String> {
        let (size, modified_ns) = stamp(output).ok_or("the export isn't there")?;
        let first = chunks.first().map_or(0, |chunk| chunk.start);
        let manifest = Manifest {
            version: VERSION,
            output: output.to_owned(),
            size,
            modified_ns,
            fps,
            chunks: chunks
                .iter()
                .map(|chunk| Saved {
                    key: chunk.key.clone(),
                    at: chunk.start - first,
                    frames: chunk.frames(),
                })
                .collect(),
            sound,
            whole: Some(whole),
        };
        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
        let text = serde_json::to_string(&manifest).map_err(|error| error.to_string())?;
        crate::util::write_cache(&dir.join(MANIFEST), text.as_bytes())
            .map_err(|error| error.to_string())
    }

    /// Where chunk `key` sits in the file, if it's there.
    pub fn find(&self, key: &str) -> Option<&Saved> {
        self.chunks.iter().find(|saved| saved.key == key)
    }
}

fn manifest_in(dir: &Path) -> Option<Manifest> {
    serde_json::from_str(&std::fs::read_to_string(dir.join(MANIFEST)).ok()?).ok()
}

/// The whole-file key of the last export made in `dir` ([`whole_key`]).
pub fn whole_of(dir: &Path) -> Option<String> {
    manifest_in(dir)?.whole
}

/// The file of the last export made in `dir`.
pub fn output_of(dir: &Path) -> Option<PathBuf> {
    manifest_in(dir).map(|manifest| manifest.output)
}

/// Chunk folders an export of this process is working in.
static IN_USE: parking_lot::Mutex<BTreeSet<PathBuf>> = parking_lot::Mutex::new(BTreeSet::new());
/// How long an export waits for the one before it to leave its folder (a
/// cancelled one winding down), before working in a folder of its own.
const WAIT_FOR_FOLDER: Duration = Duration::from_secs(20);

/// A chunk folder held by one export, let go when dropped.
#[derive(Debug)]
pub struct Folder {
    dir: PathBuf,
    /// The asked-for folder was busy: this one is the export's alone, kept for
    /// nothing after it, and no record of it is left.
    pub private: bool,
}

impl Folder {
    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        if self.private {
            let _ = std::fs::remove_dir_all(&self.dir);
        } else {
            IN_USE.lock().remove(&self.dir);
        }
    }
}

/// Takes chunk folder `dir` for one export. An export tidies its folder as it
/// starts and ends, so two in one delete each other's chunks ("No such file or
/// directory" at each one's next write, Nov 23). One still busy after a short
/// wait (an engine stuck on another job never lets go) leaves this export a
/// folder of its own beside it: it reuses nothing, and it can't be held up.
pub fn take(dir: &Path, cancel: &AtomicBool) -> Result<Folder, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let began = Instant::now();
    loop {
        crate::util::check_cancel_flag(cancel)?;
        if IN_USE.lock().insert(dir.to_owned()) {
            return Ok(Folder {
                dir: dir.to_owned(),
                private: false,
            });
        }
        if began.elapsed() >= WAIT_FOR_FOLDER {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut name = dir.file_name().unwrap_or_default().to_os_string();
    name.push(format!(
        "_beside-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    crate::log::warn(
        "export",
        format!(
            "another export is still in {}: this one works beside it",
            dir.display()
        ),
    );
    Ok(Folder {
        dir: dir.with_file_name(name),
        private: true,
    })
}

/// A chunk made by an earlier run (finished: written to `.partial` first).
pub fn made(dir: &Path, key: &str, extension: &str) -> PathBuf {
    dir.join(format!("{key}.{extension}"))
}

/// The chunk cache: chunks by content, whatever export made them.
pub fn cache_dir(cache: &Path) -> PathBuf {
    cache.join("render-chunks")
}

/// Chunk `key` in the chunk cache, when it's there.
pub fn cached(cache: &Path, key: &str, extension: &str) -> Option<PathBuf> {
    let file = made(&cache_dir(cache), key, extension);
    file.is_file().then_some(file)
}

/// The chunks an export is making, written as it starts
/// (`plan-v1.json`: each one's frames and key, and the files' extension), so
/// smooth playback can serve every chunk the moment its file is there.
pub fn write_plan(dir: &Path, chunks: &[Chunk], extension: &str) -> Result<(), String> {
    let text = serde_json::json!({
        "version": VERSION,
        "extension": extension,
        "chunks": chunks
            .iter()
            .map(|chunk| serde_json::json!({"start": chunk.start, "end": chunk.end, "key": chunk.key}))
            .collect::<Vec<_>>(),
    })
    .to_string();
    crate::util::write_cache(&dir.join(PLAN), text.as_bytes()).map_err(|error| error.to_string())
}

/// A file being joined beside its render (growing.rs), for a review link to be made of as it's written
/// (edit-server's reviews/ahead.rs): the file, its room at the front, its sound (there once it's mixed) and where each
/// chunk's picture is, its own file (there once it's rendered) or a stretch of the last export.
pub struct Joining<'a> {
    pub output: &'a Path,
    pub room: u64,
    pub fps: f64,
    pub sound: Option<&'a Path>,
    pub list: &'a [Chunk],
    pub pieces: &'a [(Piece, i64)],
}

impl Joining<'_> {
    /// Written into the chunk folder; the next export's `tidy` takes it away.
    pub fn write(&self, dir: &Path) -> Result<(), String> {
        let chunks: Vec<serde_json::Value> = self
            .list
            .iter()
            .zip(self.pieces)
            .map(|(chunk, (piece, frames))| match piece {
                Piece::File(file) => {
                    serde_json::json!({"key": chunk.key, "frames": frames, "file": file})
                }
                Piece::Old { file, at } => {
                    serde_json::json!({"key": chunk.key, "frames": frames, "file": file, "at": at})
                }
            })
            .collect();
        let text = serde_json::json!({
            "output": self.output,
            "room": self.room,
            "fps": self.fps,
            "sound": self.sound,
            "chunks": chunks,
        })
        .to_string();
        crate::util::write_cache(&dir.join(JOINING), text.as_bytes())
            .map_err(|error| error.to_string())
    }
}

/// Where `chunk` comes in an export focused on frame `focus`: the one
/// holding it and those after, in order, then those before, nearest first.
pub fn focus_order(chunk: &Chunk, focus: i64) -> (u8, i64) {
    if chunk.end > focus {
        (0, chunk.start)
    } else {
        (1, -chunk.start)
    }
}

/// Removes everything in `dir` but the manifest and the chunks in `keep`.
pub fn tidy(dir: &Path, keep: &[&Chunk], extension: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == MANIFEST || name == PLAN {
            continue;
        }
        if keep
            .iter()
            .any(|chunk| name == format!("{}.{extension}", chunk.key))
        {
            continue;
        }
        let _ = std::fs::remove_file(entry.path());
    }
}

/// Where a chunk's frames come from.
#[derive(Clone, Debug, PartialEq)]
pub enum Piece {
    /// A file of its own (rendered now or by an earlier run).
    File(PathBuf),
    /// Copied out of the last export, `at` frames in.
    Old { file: PathBuf, at: i64 },
}

/// What a stretch copied out of the last export needs to know of it: how
/// far a keyframe's decoding time leads its presentation (the out point of a
/// stretch is the next chunk's keyframe's decoding time, not its frame's), and
/// where its keyframes are shown (seconds), so each stretch starts on its own.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OldFile {
    pub lead: f64,
    pub keyframes: Vec<f64>,
}

/// Use the MP4/MOV sync samples and timing tables to locate the cuts in the
/// last export, without reading its picture data. Fragmented files and
/// unsupported indexes still use the cancellable FFmpeg probe.
pub fn old_file(file: &Path) -> Result<OldFile, String> {
    match crate::probe::with_indexed_picture(file, |packets| old_picture(packets)) {
        Ok(old) => Ok(old),
        Err(_) => old_file_from_packets(file),
    }
}

fn old_file_from_packets(file: &Path) -> Result<OldFile, String> {
    old_picture(crate::probe::packets(
        file,
        "v:0",
        crate::probe::PROBE_LIMIT,
    )?)
}

fn old_picture(packets: impl IntoIterator<Item = crate::probe::Packet>) -> Result<OldFile, String> {
    let mut old = OldFile::default();
    for (index, packet) in packets.into_iter().enumerate() {
        if index % 4096 == 0 {
            crate::util::check_cancel()?;
        }
        let Some(pts) = packet.pts else { continue };
        if index == 0 {
            old.lead = (pts - packet.dts.unwrap_or(pts)).max(0.0);
        }
        if packet.key {
            old.keyframes.push(pts);
        }
    }
    crate::util::check_cancel()?;
    edit_formats::reject_if(old.keyframes.is_empty(), "the last export has no picture")?;
    Ok(old)
}

/// FFmpeg reads a file relative to the list's directory. Both the cleanup
/// and export lists can already include that directory in a relative path.
/// A growing export also lists HTTP addresses for pieces still being made.
pub(crate) fn concat_path(path: &Path) -> Result<String, String> {
    let absolute;
    let name = if crate::util::is_url(path) || path.is_absolute() {
        path
    } else {
        absolute = std::path::absolute(path).map_err(|error| format!("join path: {error}"))?;
        &absolute
    };
    let name = name
        .to_str()
        .filter(|s| !s.contains(['\r', '\n']))
        .ok_or("The video path cannot be written to a concat list")?;
    Ok(format!("'{}'", name.replace('\'', "'\\''")))
}

/// The concat demuxer adds microseconds. Round the two positions on the
/// source clock so fractional frames do not accumulate across long exports.
pub(crate) fn concat_duration(first: i64, end: i64, fps: f64) -> f64 {
    let at = |frame: i64| (frame as f64 * 1_000_000. / fps).round();
    (at(end) - at(first)) / 1_000_000.
}

/// The concat list joining `pieces` (with their chunks' lengths) at `fps`;
/// `old` is the last export's ([`old_file`]), when anything comes from it.
/// Fails when a stretch to copy doesn't start on one of its keyframes.
pub fn concat_list(pieces: &[(Piece, i64)], fps: f64, old: &OldFile) -> Result<String, String> {
    // Only the picture (track 1 in a chunk and in the joined file): the last
    // export's sound starts early (AAC's priming), and concat would shift the
    // picture by that much if it counted it.
    let mut text = String::from("ffconcat version 1.0\nstream\nexact_stream_id 1\n");
    // A reused stretch has its own seek points and lead from the old file.
    let fresh = pieces.iter().all(|(p, _)| matches!(p, Piece::File(_)));
    let mut at = 0_i64;
    for (piece, frames) in pieces {
        let duration = if fresh {
            let end = at.checked_add(*frames).ok_or("Export is too long")?;
            let seconds = concat_duration(at, end, fps);
            at = end;
            seconds
        } else {
            *frames as f64 / fps
        };
        match piece {
            Piece::File(path) => {
                text.push_str(&format!(
                    "file {}\nduration {duration}\n",
                    concat_path(path)?
                ));
            }
            Piece::Old { file, at } => {
                // Just past the keyframe the chunk starts on, as the file has
                // it: seeking to its exact time can land on the keyframe
                // before (a stretch copied out of 97 s came out 12 frames
                // long), and copies drift from the frame's own time by ticks.
                let shown = *at as f64 / fps;
                let keyframe = old
                    .keyframes
                    .iter()
                    .copied()
                    .find(|time| (time - shown).abs() < 0.5 / fps)
                    .ok_or_else(|| format!("the last export has no keyframe at frame {at}"))?;
                let inpoint = keyframe + 0.000_002;
                // Stops before the next chunk's keyframe, which is decoded
                // `lead` before it's shown; half a frame for rounding.
                let outpoint = (*at + frames) as f64 / fps - old.lead - 0.5 / fps;
                text.push_str(&format!(
                    "file {}\ninpoint {inpoint}\noutpoint {outpoint}\nduration {duration}\n",
                    concat_path(file)?
                ));
            }
        }
    }
    Ok(text)
}

/// Where `list` doesn't lay its chunks end to end over `[start, end)`: a gap, an overlap (a boundary twice) or a
/// chunk listed twice, said with its frames; none when it does. A join of such a list has more or fewer frames than
/// the plan, which only its count said ("joined 33826 frames, not 33786", Marc).
pub fn not_end_to_end(list: &[Chunk], start: i64, end: i64) -> Option<String> {
    let mut at = start;
    for (index, chunk) in list.iter().enumerate() {
        if chunk.start != at || chunk.end <= chunk.start {
            return Some(format!(
                "chunk {} of {} is frames {}–{}, where the one before ended at {at}",
                index + 1,
                list.len(),
                chunk.start,
                chunk.end
            ));
        }
        at = chunk.end;
    }
    (at != end).then(|| format!("the chunks end at frame {at}, not {end}"))
}

/// Each piece of a join whose frames, as the join reads it (a chunk's file from its index, a stretch of the last
/// export through a concat list of its own, `scratch`), aren't the ones its place says: its index and what's off.
/// Read when a joined export's count is wrong, so its failure names the piece instead of only the total.
pub fn pieces_off(
    pieces: &[(Piece, i64)],
    fps: f64,
    old: &OldFile,
    scratch: &Path,
) -> Vec<(usize, String)> {
    let mut off = Vec::new();
    for (index, (piece, frames)) in pieces.iter().enumerate() {
        if crate::util::cancelled() {
            break;
        }
        let found = match piece {
            Piece::File(path) => frames_indexed(path),
            Piece::Old { .. } => concat_list(&[(piece.clone(), *frames)], fps, old)
                .and_then(|text| std::fs::write(scratch, text).map_err(|error| error.to_string()))
                .and_then(|()| frames_listed(scratch)),
        };
        match found {
            Ok(count) if count == *frames => {}
            Ok(count) => off.push((index, format!("has {count} frames, not {frames}"))),
            Err(error) => off.push((index, error)),
        }
    }
    let _ = std::fs::remove_file(scratch);
    off
}

/// The picture packets a concat list (`concat_list`) gives, as the join reads them.
fn frames_listed(list: &Path) -> Result<i64, String> {
    crate::probe::count_listed(list, crate::probe::PROBE_LIMIT)
        .map(|count| count as i64)
        .map_err(|error| format!("its frames couldn't be counted ({error})"))
}

/// The video packets in `file`'s first picture stream (read, not decoded).
pub fn frames_in(file: &Path) -> Result<i64, String> {
    crate::probe::count_packets(file, "v:0", crate::probe::PROBE_LIMIT)
        .map(|count| count as i64)
        .map_err(|error| format!("couldn't count the export's frames ({error})"))
}

/// The frames `file`'s first picture stream says it has, read from its
/// index (the sample table: nothing demuxed or decoded, a few ms); a file
/// with no picture, or one that won't open, has none to give.
pub fn frames_indexed(file: &Path) -> Result<i64, String> {
    if let Ok(frames) = crate::probe::indexed_picture_count(file) {
        return Ok(frames);
    }
    crate::util::check_cancel()?;
    let info = crate::probe::info(file).map_err(|_| "it doesn't open".to_owned())?;
    let video = info.selected("v:0").ok_or("it has no picture")?;
    match video.nb_frames.filter(|&frames| frames != 0) {
        Some(frames) => Ok(frames),
        // No count in its index (never one of Edit's chunks, which are
        // plain MP4/MOV): counted packet by packet instead.
        None => frames_in(file),
    }
}

/// Which of the kept chunk files (each with the frames its place in the plan
/// says it holds) aren't whole, and why: checked from their indexes, a few at
/// a time. A kept chunk is reused for days, so a short or long one would
/// spoil every export of its stretch until it went.
pub fn not_whole(kept: &[(PathBuf, i64)]) -> Vec<(PathBuf, String)> {
    let mut bad = Vec::new();
    for batch in kept.chunks(8) {
        if crate::util::cancelled() {
            break;
        }
        let decoders = crate::util::decoders();
        let found: Vec<Option<(PathBuf, String)>> = std::thread::scope(|scope| {
            let running: Vec<_> = batch
                .iter()
                .map(|(file, frames)| {
                    let decoders = decoders.clone();
                    scope.spawn(move || {
                        crate::util::with_decoders(decoders, || match frames_indexed(file) {
                            Ok(count) if count == *frames => None,
                            Ok(count) => {
                                Some((file.clone(), format!("it has {count} frames, not {frames}")))
                            }
                            Err(error) => Some((file.clone(), error)),
                        })
                    })
                })
                .collect();
            running
                .into_iter()
                .map(|thread| {
                    thread
                        .join()
                        .unwrap_or_else(|_| Some((PathBuf::new(), "its check failed".to_owned())))
                })
                .collect()
        });
        bad.extend(found.into_iter().flatten());
    }
    bad
}

/// The picture's codec setup (SPS/PPS) in `file`, hashed: chunks joined
/// without re-encoding must all have the same.
pub fn setup_hash(file: &Path) -> Result<String, String> {
    let info = crate::probe::info(file)?;
    let video = info.selected("v:0").ok_or("a chunk has no picture")?;
    let setup = crate::probe::picture_setup(file)?.ok_or("a chunk has no picture")?;
    Ok(format!(
        "{},{},{},{}",
        video.codec.as_deref().unwrap_or("none"),
        video.width.unwrap_or(0),
        video.height.unwrap_or(0),
        crate::probe::crc32_text(&setup)
    ))
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_focused_export_makes_the_chunk_at_the_playhead_first_then_on_then_back() {
        let chunk = |start: i64, end: i64| Chunk {
            start,
            end,
            key: format!("{start}"),
        };
        let mut todo = [
            chunk(0, 300),
            chunk(300, 600),
            chunk(600, 900),
            chunk(900, 1200),
        ];
        todo.sort_by_key(|one| focus_order(one, 450));
        let order: Vec<i64> = todo.iter().map(|one| one.start).collect();
        assert_eq!(order, vec![300, 600, 900, 0]);
        let dir = std::env::temp_dir().join(format!("edit-chunks-plan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        write_plan(&dir, &todo, "mp4").unwrap();
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(PLAN)).unwrap()).unwrap();
        assert_eq!(written["chunks"][0]["start"], 300);
        assert_eq!(written["extension"], "mp4");
        // The plan stays when the folder is tidied.
        tidy(&dir, &[], "mp4");
        assert!(dir.join(PLAN).exists());
        std::fs::remove_dir_all(dir).ok();
    }

    use super::*;

    #[test]
    fn a_relative_work_folder_is_resolved_once_in_the_join_list() {
        let path = Path::new("exports/finished/it's a clip.mp4");
        let absolute = std::env::current_dir().unwrap().join(path);
        assert_eq!(concat_path(path).unwrap(), concat_path(&absolute).unwrap());
        assert!(concat_path(path).unwrap().ends_with("it'\\''s a clip.mp4'"));
        for broken in ["two\nlines", "two\rlines"] {
            assert!(concat_path(Path::new(broken)).is_err());
        }
    }

    #[test]
    fn a_growing_join_keeps_the_chunk_address_until_the_file_is_ready() {
        let address = "http://127.0.0.1:7123/join/1.mp4";
        let pieces = [
            (Piece::File("exports/first.mp4".into()), 30),
            (Piece::File(address.into()), 30),
        ];
        let old = OldFile {
            lead: 0.,
            keyframes: Vec::new(),
        };
        let list = concat_list(&pieces, 30., &old).unwrap();
        assert!(list.contains(&concat_path(Path::new("exports/first.mp4")).unwrap()));
        let expected = format!("file '{address}'");
        assert!(list.lines().any(|line| line == expected));
        assert!(concat_path(Path::new(&format!("{address}\nfile 'other'"))).is_err());
    }

    #[test]
    fn fresh_pieces_stay_on_their_clock_for_an_hour() {
        let file = Piece::File("clip.mp4".into());
        let mut pieces = vec![(file.clone(), 299); 360];
        pieces.push((file, 360));
        let old = OldFile {
            lead: 0.,
            keyframes: vec![],
        };
        for fps in [30., 30_000. / 1001., 24_000. / 1001., 60.] {
            let text = concat_list(&pieces, fps, &old).unwrap();
            let mut lengths = text.lines().filter_map(|l| l.strip_prefix("duration "));
            let (mut us, mut frame) = (0_i64, 0_i64);
            for (_, length) in &pieces {
                // ffconcat reads up to six decimal places.
                let value = lengths.next().unwrap();
                let (s, f) = value.split_once('.').unwrap_or((value, ""));
                assert!(f.len() <= 6);
                us += s.parse::<i64>().unwrap() * 1_000_000
                    + format!("{f:0<6}").parse::<i64>().unwrap();
                frame += length;
                assert_eq!(us, (frame as f64 * 1_000_000. / fps).round() as i64);
            }
            assert_eq!(lengths.next(), None);
        }
    }

    #[test]
    fn a_concat_list_copies_old_stretches_up_to_the_next_keyframe() {
        let pieces = vec![
            (Piece::File(PathBuf::from("/c/a b.mp4")), 120),
            (
                Piece::Old {
                    file: PathBuf::from("/out/it's.mp4"),
                    at: 120,
                },
                120,
            ),
        ];
        let old = OldFile {
            lead: 1.0 / 30.0,
            keyframes: vec![0.0, 2.0, 4.0001],
        };
        let text = concat_list(&pieces, 30.0, &old).unwrap();
        assert!(text.contains("file '/c/a b.mp4'\nduration 4\n"));
        assert!(text.contains("file '/out/it'\\''s.mp4'\ninpoint 4.000102\noutpoint 7.95"));
        assert!(text.contains("duration 4\n"));
        // A stretch that doesn't start on a keyframe can't be copied.
        let none = OldFile {
            lead: 0.0,
            keyframes: vec![0.0],
        };
        assert!(concat_list(&pieces, 30.0, &none).is_err());
    }

    #[test]
    fn a_cloud_original_is_keyed_by_its_object_not_its_signature() {
        let one = Path::new("https://r2.example/edit/originals/sha256/ab/x.mp4?X-Amz-Signature=1");
        let two = Path::new("https://r2.example/edit/originals/sha256/ab/x.mp4?X-Amz-Signature=2");
        assert_eq!(content_key(one), content_key(two));
        assert_eq!(
            content_key(one),
            "https://r2.example/edit/originals/sha256/ab/x.mp4"
        );
        // Proxies read through this server's preview path: each its own, whatever the port.
        let a =
            Path::new("http://127.0.0.1:7700/api/cloud/preview?key=edit%2Fproxies%2Fdrive%2Fa.mp4");
        let b =
            Path::new("http://127.0.0.1:7710/api/cloud/preview?key=edit%2Fproxies%2Fdrive%2Fb.mp4");
        assert_eq!(content_key(a), "cloud:edit/proxies/drive/a.mp4");
        assert_ne!(content_key(a), content_key(b));
        assert_eq!(
            content_key(Path::new(
                "http://127.0.0.1:7710/api/cloud/preview?key=edit%2Fproxies%2Fdrive%2Fa.mp4"
            )),
            content_key(a)
        );
    }

    #[test]
    fn a_frame_under_a_blur_hashes_the_same_wherever_it_is_on_the_timeline() {
        use edit_core::{
            evaluate_seen, Blur, Clip, ClipColor, ClipContent, Glitch, Grade, Media, MediaKind,
            Settings, Shake, Transform,
        };
        let project = |at: i64| {
            let mut project = Project::new("p".into(), "t".into(), Settings::default());
            project.media.push(Media {
                id: "m1".into(),
                name: "a.mp4".into(),
                path: "https://r2.example/edit/originals/a.mp4".into(),
                kind: MediaKind::Video,
                duration: 600.0,
                width: 1920,
                height: 1080,
                fps: 30.0,
                has_audio: true,
                markers: Vec::new(),
                masks: Vec::new(),
                cloud: None,
                origin: None,
                library: None,
                effect: None,
                effect_key: None,
                effect_from: None,
                typing: Vec::new(),
                stacked_alpha: false,
                cleans: None,
                cleaned_from: None,
                cleaned_ranges: None,
                moved_clips: None,
                replaced: None,
                spoken_by: None,
            });
            let (v1, v2) = (project.tracks[0].id.clone(), project.tracks[1].id.clone());
            let clip = |id: &str, track: String, content: ClipContent| Clip {
                id: id.into(),
                track,
                start: at,
                duration: 900,
                color: ClipColor::Blue,
                name: None,
                link: None,
                fade_in: 0,
                fade_out: 0,
                keyframes: Default::default(),
                person: None,
                parent: None,
                track_lost: None,
                content,
            };
            project.clips.push(clip(
                "c1",
                v1,
                ClipContent::Video {
                    media: "m1".into(),
                    source_in: 10.0,
                    speed: 1.0,
                    transform: Transform::default(),
                    opacity: 1.0,
                    crop: Default::default(),
                    frame: None,
                    blend: Default::default(),
                },
            ));
            project.clips.push(clip(
                "c2",
                v2,
                ClipContent::Adjustment {
                    grade: Grade::default(),
                    shake: Shake::default(),
                    glitch: Glitch::default(),
                    blur: Blur {
                        radius: 30.0,
                        width: 200.0,
                        height: 100.0,
                        ..Blur::default()
                    },
                    opacity: 1.0,
                },
            ));
            project
        };
        let key = |media: &str| media.to_owned();
        let (before, after) = (project(0), project(63));
        for frame in [0, 100, 500] {
            assert_eq!(
                frame_hash(&evaluate_seen(&before, frame), &mut { key }),
                frame_hash(&evaluate_seen(&after, frame + 63), &mut { key }),
            );
        }
    }

    /// Footage with no masks hashes as before masks existed, so the update that brought them reused every chunk;
    /// a mask makes the frame new.
    #[test]
    fn unmasked_footage_hashes_as_before_media_masks() {
        let mut project = cut_project(&[("m1", "/a.mp4")]);
        let key = |media: &str| media.to_owned();
        let text = frame_text(&edit_core::evaluate_seen(&project, 10), &mut { key });
        assert!(
            !text.contains("media_size") && !text.contains("masks"),
            "{text}"
        );
        assert!(text.contains("stacked: false }"), "{text}");
        let plain = frame_hash(&edit_core::evaluate_seen(&project, 10), &mut { key });
        project.media[0].masks.push(edit_core::MediaMask {
            x: 0.1,
            y: 0.1,
            width: 0.2,
            height: 0.2,
            radius: 20.0,
            ..Default::default()
        });
        assert_ne!(
            frame_hash(&edit_core::evaluate_seen(&project, 10), &mut { key }),
            plain
        );
    }

    /// A project of ten-second clips, one per entry of `media` (id, file).
    fn cut_project(media: &[(&str, &str)]) -> Project {
        use edit_core::{Clip, ClipColor, ClipContent, Media, MediaKind, Settings, Transform};
        let mut project = Project::new("p".into(), "t".into(), Settings::default());
        let track = project.tracks[0].id.clone();
        for (at, (id, path)) in media.iter().enumerate() {
            if project.media(id).is_none() {
                project.media.push(Media {
                    id: (*id).into(),
                    name: "a.mp4".into(),
                    path: (*path).into(),
                    kind: MediaKind::Video,
                    duration: 6000.0,
                    width: 1920,
                    height: 1080,
                    fps: 30.0,
                    has_audio: false,
                    markers: Vec::new(),
                    masks: Vec::new(),
                    cloud: None,
                    origin: None,
                    library: None,
                    effect: None,
                    effect_key: None,
                    effect_from: None,
                    typing: Vec::new(),
                    stacked_alpha: false,
                    cleans: None,
                    cleaned_from: None,
                    cleaned_ranges: None,
                    moved_clips: None,
                    replaced: None,
                    spoken_by: None,
                });
            }
            project.clips.push(Clip {
                id: format!("c{at}"),
                track: track.clone(),
                start: at as i64 * 300,
                duration: 300,
                color: ClipColor::Blue,
                name: None,
                link: None,
                fade_in: 0,
                fade_out: 0,
                keyframes: Default::default(),
                person: None,
                parent: None,
                track_lost: None,
                content: ClipContent::Video {
                    media: (*id).into(),
                    source_in: at as f64 * 10.0,
                    speed: 1.0,
                    transform: Transform::default(),
                    opacity: 1.0,
                    crop: Default::default(),
                    frame: None,
                    blend: Default::default(),
                },
            });
        }
        project
    }

    fn whole(project: &Project) -> Plan {
        Plan {
            start: 0,
            end: project.duration(),
            width: 1920,
            height: 1080,
            audio: false,
            focus: None,
        }
    }

    fn named(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(id, content)| ((*id).to_owned(), (*content).to_owned()))
            .collect()
    }

    #[test]
    fn the_same_content_keeps_its_chunks_under_a_new_id_or_a_new_place() {
        let first: Vec<(&str, &str)> = (0..40).map(|_| ("m1", "/local/render.mp4")).collect();
        let again: Vec<(&str, &str)> = (0..40)
            .map(|_| ("m9", "https://r2.example/edit/exports/render.mp4?sig=2"))
            .collect();
        let (one, two) = (cut_project(&first), cut_project(&again));
        let before = split(
            &one,
            &whole(&one),
            "s",
            &named(&[("m1", "effect:subs:abc")]),
        );
        let after = split(
            &two,
            &whole(&two),
            "s",
            &named(&[("m9", "effect:subs:abc")]),
        );
        assert_eq!(before, after);
        // Named differently it's another picture, whatever its file.
        let changed = split(
            &one,
            &whole(&one),
            "s",
            &named(&[("m1", "effect:subs:def")]),
        );
        assert!(before.iter().all(|chunk| !changed.contains(chunk)));
    }

    #[test]
    fn a_clip_changed_later_leaves_the_chunks_before_it() {
        let mut media: Vec<(&str, &str)> = (0..60).map(|_| ("m1", "/a.mp4")).collect();
        let contents = named(&[("m1", "cloud:a"), ("m2", "cloud:b")]);
        let one = cut_project(&media);
        let before = split(&one, &whole(&one), "s", &contents);
        media[50] = ("m2", "/b.mp4");
        let two = cut_project(&media);
        let after = split(&two, &whole(&two), "s", &contents);
        let changed_at = 50 * 300;
        // A chunk ending right at the change is decided by the changed frame's hash.
        let early: Vec<&Chunk> = before
            .iter()
            .filter(|chunk| chunk.end < changed_at)
            .collect();
        assert!(!early.is_empty());
        assert!(early.iter().all(|chunk| after.contains(chunk)));
        assert_ne!(before, after);
    }

    #[test]
    fn one_export_at_a_time_works_in_a_folder() {
        let dir = std::env::temp_dir().join(format!("edit-chunk-hold-{}", std::process::id()));
        let cancel = AtomicBool::new(false);
        let held = take(&dir, &cancel).unwrap();
        assert!(!held.private);
        // Cancelled while it waits, it says so at once.
        let stopped = AtomicBool::new(true);
        assert_eq!(take(&dir, &stopped).unwrap_err(), "cancelled");
        drop(held);
        let again = take(&dir, &cancel).unwrap();
        assert_eq!(again.dir(), dir);
        assert!(!again.private);
    }

    #[test]
    fn a_chunk_list_not_end_to_end_is_named() {
        let chunk = |start, end| Chunk {
            start,
            end,
            key: format!("{start}"),
        };
        assert_eq!(
            not_end_to_end(&[chunk(10, 40), chunk(40, 90)], 10, 90),
            None
        );
        // A boundary twice (an overlap), a chunk listed twice, a gap, a short end.
        assert_eq!(
            not_end_to_end(&[chunk(10, 40), chunk(30, 90)], 10, 90).unwrap(),
            "chunk 2 of 2 is frames 30–90, where the one before ended at 40"
        );
        assert!(not_end_to_end(&[chunk(10, 40), chunk(10, 40), chunk(40, 90)], 10, 90).is_some());
        assert!(not_end_to_end(&[chunk(10, 40), chunk(50, 90)], 10, 90).is_some());
        assert_eq!(
            not_end_to_end(&[chunk(10, 40)], 10, 90).unwrap(),
            "the chunks end at frame 40, not 90"
        );
    }

    #[test]
    fn the_last_exports_index_gives_the_same_keyframes_and_lead_as_packets() {
        let dir = std::env::temp_dir().join(format!("edit-old-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let chapters = dir.join("chapters.txt");
        // Cover the MP4 Edit actually makes: FFmpeg writes a chapter track,
        // which the general-purpose native probe hands back to FFmpeg.
        std::fs::write(
            &chapters,
            ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=10000\ntitle=One\n",
        )
        .unwrap();
        let file = dir.join("export.mp4");
        assert!(crate::util::ffmpeg_command()
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=320x180:rate=30:duration=10",
                "-i"
            ])
            .arg(&chapters)
            .args([
                "-map",
                "0:v",
                "-map_chapters",
                "1",
                "-c:v",
                "libx264",
                "-threads",
                "2",
                "-pix_fmt",
                "yuv420p",
                "-g",
                "15",
                "-keyint_min",
                "15",
                "-sc_threshold",
                "0",
                "-bf",
                "2",
                "-movflags",
                "+faststart"
            ])
            .arg(&file)
            .status()
            .unwrap()
            .success());
        assert!(crate::probe::not_native(&file).is_some_and(|reason| reason.contains("chapter")));

        let start = std::time::Instant::now();
        let indexed =
            crate::probe::with_indexed_picture(&file, |packets| old_picture(packets)).unwrap();
        let index_time = start.elapsed();
        let start = std::time::Instant::now();
        let demuxed = old_file_from_packets(&file).unwrap();
        eprintln!(
            "MP4 index: {index_time:?}, packet probe: {:?}",
            start.elapsed()
        );

        assert!(indexed.lead > 0.0, "the fixture must have reordered frames");
        assert_eq!(indexed.keyframes.len(), 20);
        assert_eq!(indexed, demuxed);
        assert_eq!(old_file(&file).unwrap(), demuxed);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The code that draws and encodes an export, as build.rs hashes it, when
    /// [`RENDER_VERSION`] was last looked at. A failure here means that code
    /// changed: if exports now look different (a fix in the compositor, an
    /// effect, text, colour, the encoders' settings), bump `RENDER_VERSION`
    /// (and `mix::SOUND_VERSION` for the sound) so no chunk made before is
    /// reused; either way, set these to the hashes said.
    const RENDER_SOURCE_SEEN: &str = "57435c341a71d51c";
    const SOUND_SOURCE_SEEN: &str = "e8e32397aa5baf3d";

    #[test]
    fn the_render_version_is_looked_at_when_the_render_code_changes() {
        let (render, sound) = (env!("EDIT_RENDER_SOURCE"), env!("EDIT_SOUND_SOURCE"));
        assert!(
            render == RENDER_SOURCE_SEEN && sound == SOUND_SOURCE_SEEN,
            "the code that draws or mixes an export changed: if exports now look or sound different, bump \
             chunks::RENDER_VERSION or mix::SOUND_VERSION; either way set chunks.rs's RENDER_SOURCE_SEEN to \
             {render:?} and SOUND_SOURCE_SEEN to {sound:?}"
        );
    }

    #[test]
    fn archive_cannot_replace_a_newer_manifest_or_a_changed_local_file() {
        let dir = std::env::temp_dir().join(format!("edit-archive-reuse-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let output = dir.join("user.mp4");
        let copy = dir.join("archive.mp4");
        let saved = Manifest {
            version: VERSION,
            output: output.clone(),
            size: 5,
            modified_ns: 12,
            fps: 30.,
            chunks: vec![Saved {
                key: "key".into(),
                at: 0,
                frames: 10,
            }],
            sound: None,
            whole: None,
        };
        let save = |prior: &Manifest| {
            std::fs::write(dir.join(MANIFEST), serde_json::to_vec(prior).unwrap()).unwrap()
        };
        save(&saved);
        let load = || Manifest::load_with_archive(&dir, 30., Some((&saved, &copy)));
        std::fs::write(&copy, b"bad").unwrap();
        assert!(load().is_none());
        std::fs::write(&copy, b"video").unwrap();
        assert_eq!(load().unwrap().output, copy);
        assert!(!output.exists());
        assert!(Manifest::load(&dir, 30.).is_none());
        let mut newer = saved.clone();
        newer.modified_ns += 1;
        save(&newer);
        assert!(load().is_none());
        save(&saved);
        std::fs::write(&output, b"other").unwrap();
        assert!(load().is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn tidy_keeps_the_manifest_and_the_chunks_asked_for() {
        let dir = std::env::temp_dir().join(format!("edit-chunks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in [MANIFEST, "aa.mp4", "bb.mp4", "cc.mp4.partial"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let keep = Chunk {
            start: 0,
            end: 1,
            key: "aa".to_owned(),
        };
        tidy(&dir, &[&keep], "mp4");
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, vec!["aa.mp4".to_owned(), MANIFEST.to_owned()]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
