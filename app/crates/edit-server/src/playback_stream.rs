//! Smooth playback by chunk (apps/server/src/playback_stream.ts): the viewer plays the render a chunk at a time as
//! each lands, instead of waiting for the whole file, and an edit swaps only the chunks it changed.
//!
//! The render is a chunked export (edit-engine's chunks.rs) into the project's own chunk folder (`<project>.playback`):
//! it writes the chunks it will make as it starts (`plan-v1.json`), makes the one at the viewer's playhead first
//! (`Plan.focus`), then on from there, then those before, each to `<key>.mp4` as it's done, and once joined remembers
//! where each sits in the file (`manifest-v1.json`). Here `…/playback/stream` says which chunks there are and which are
//! ready, `…/playback/segment/{key}` gives one as a fragmented MP4 (picture only, remuxed as it's asked for: a key is
//! what's in it, so it never changes), and `…/playback/sound` the render's sound (the mix the export made first, then
//! the joined file's).
//!
//! A phone (AVPlayer) plays the render under way as HLS: `…/playback/live.m3u8?rev=&from=` is an EVENT playlist of
//! the chunks made from the one holding frame `from` on, in a row, growing as each lands and ended once the last is
//! in; each chunk, `…/playback/hls/{rev}/{key}.ts`, is an MPEG-TS of its picture and its stretch of the render's sound
//! (whole AAC frames off an ADTS copy of the mix), stamped at its own place in the edit so they play on one clock. A
//! chunk is listed only once the sound is mixed too, so none is ever heard silent. One planned and not made yet, or
//! one FFmpeg couldn't read just now, answers 503 with `Retry-After: 1`; a revision whose render isn't here, 410.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use edit_engine::chunks::Manifest;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{json, Value};

/// Seconds under every HLS chunk's clock: the first chunk's B-frames start decoding before 0.
const HLS_BASE: f64 = 10.0;
/// How long FFmpeg may take over one chunk.
const CHUNK_TIME: Duration = Duration::from_secs(60);

/// What the render of one revision is, as playback.rs knows it (its `lookup`).
#[derive(Clone, Debug)]
pub struct Found {
    pub output: PathBuf,
    pub heard: bool,
    pub fps: f64,
    /// When the render under way started (ms): a chunk plan older than this is another render's.
    pub since: Option<u64>,
    /// The render kept from before (`keep_previous`).
    pub previous: bool,
}

/// One chunk planned: frames `[start, end)` of the edit and its key.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct PlanChunk {
    pub start: i64,
    pub end: i64,
    pub key: String,
}

#[derive(Clone, Debug, Deserialize)]
struct Planned {
    extension: String,
    chunks: Vec<PlanChunk>,
}

struct Source {
    path: PathBuf,
    at: i64,
    frames: i64,
}

/// The render's chunk folder: the engine's `chunks::folder` for `<project>.playback`.
pub fn chunk_dir(cache: &Path, id: &str) -> PathBuf {
    edit_engine::chunks::folder(cache, &format!("{id}.playback"))
}

fn with_ending(path: &Path, ending: &str) -> PathBuf {
    let text = path.to_string_lossy();
    PathBuf::from(format!(
        "{}{ending}",
        text.strip_suffix(".mp4").unwrap_or(&text)
    ))
}

/// The render kept from before the one at `output`, beside it, played until the viewer moves on.
pub fn previous_of(output: &Path) -> PathBuf {
    with_ending(output, ".previous.mp4")
}

/// The kept render's manifest, beside its file.
fn previous_manifest(previous: &Path) -> PathBuf {
    with_ending(previous, ".manifest.json")
}

/// The manifest at `path`, when its file is still as it was written.
fn manifest_at(path: &Path) -> Option<Manifest> {
    let manifest: Manifest = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let size = std::fs::metadata(&manifest.output).ok()?.len();
    (size == manifest.size).then_some(manifest)
}

fn manifest_of(dir: &Path) -> Option<Manifest> {
    manifest_at(&dir.join("manifest-v1.json"))
}

fn planned_by(manifest: &Manifest) -> Planned {
    Planned {
        extension: "mp4".to_owned(),
        chunks: manifest
            .chunks
            .iter()
            .map(|one| PlanChunk {
                start: one.at,
                end: one.at + one.frames,
                key: one.key.clone(),
            })
            .collect(),
    }
}

fn read_plan(dir: &Path) -> Option<Planned> {
    serde_json::from_slice(&std::fs::read(dir.join("plan-v1.json")).ok()?).ok()
}

/// Where chunk `key`'s picture is: its own file, or a stretch of the joined render.
fn source_of(
    dir: &Path,
    planned: &Planned,
    manifest: Option<&Manifest>,
    key: &str,
) -> Option<Source> {
    let chunk = planned.chunks.iter().find(|one| one.key == key)?;
    let own = dir.join(format!("{key}.{}", planned.extension));
    if crate::files::is_file(&own) {
        return Some(Source {
            path: own,
            at: 0,
            frames: chunk.end - chunk.start,
        });
    }
    let manifest = manifest?;
    let saved = manifest.chunks.iter().find(|one| one.key == key)?;
    Some(Source {
        path: manifest.output.clone(),
        at: saved.at,
        frames: saved.frames,
    })
}

fn modified_ms(path: &Path) -> Option<f64> {
    let at = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(at.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs_f64() * 1000.0)
}

/// A picture's MediaSource codec (`avc1.<profile><constraints><level>`), read from the file.
fn codec_of(path: &Path) -> Option<String> {
    static CODECS: OnceLock<Mutex<HashMap<PathBuf, String>>> = OnceLock::new();
    let codecs = CODECS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(known) = codecs.lock().get(path) {
        return Some(known.clone());
    }
    let info = edit_engine::probe::info(path).ok()?;
    let stream = info.first(edit_engine::probe::Kind::Video)?;
    if stream.codec.as_deref() != Some("h264") {
        return None;
    }
    let level = u8::try_from(stream.level?).ok()?;
    let (profile, constraints): (u8, u8) = match stream.profile.as_deref() {
        Some("Baseline") => (0x42, 0x00),
        Some("Constrained Baseline") => (0x42, 0x40),
        Some("Main") => (0x4d, 0x00),
        _ => (0x64, 0x00),
    };
    let codec = format!("avc1.{profile:02x}{constraints:02x}{level:02x}");
    codecs.lock().insert(path.to_path_buf(), codec.clone());
    Some(codec)
}

/// The render's sound file now: the joined render's once it's there, else the mix beside the render being made (the
/// export's partial file is `<output>.<pid>-<project>.playback.partial.mp4`, its mix beside it with `.sound.m4a`).
fn sound_of(id: &str, output: &Path, manifest: Option<&Manifest>) -> Option<PathBuf> {
    if let Some(manifest) = manifest {
        if manifest.sound.is_some() && crate::files::is_file(&manifest.output) {
            return Some(manifest.output.clone());
        }
    }
    let folder = output.parent()?;
    let stem = output.file_name()?.to_string_lossy().into_owned();
    let mix = folder.join(format!(
        "{stem}.{}-{id}.playback.partial.mp4.sound.m4a",
        std::process::id()
    ));
    crate::files::is_file(&mix).then_some(mix)
}

/// The chunks of the render of one revision: by its plan while under way (one older than the render is another
/// render's), by its manifest once made.
fn chunks_of(
    cache: &Path,
    id: &str,
    output: &Path,
    since: Option<u64>,
    previous: bool,
) -> Option<(PathBuf, Planned, Option<Manifest>)> {
    let dir = chunk_dir(cache, id);
    let manifest = if previous {
        manifest_at(&previous_manifest(output))
    } else {
        manifest_of(&dir)
    };
    let planned = match since {
        Some(since) => {
            let written = modified_ms(&dir.join("plan-v1.json"))?;
            if written >= since as f64 {
                read_plan(&dir)?
            } else {
                return None;
            }
        }
        None => planned_by(manifest.as_ref()?),
    };
    Some((dir, planned, manifest))
}

/// What the render of one revision has to play now (`GET …/playback/stream`).
pub fn stream(cache: &Path, id: &str, found: &Found) -> Value {
    let Some((dir, planned, manifest)) =
        chunks_of(cache, id, &found.output, found.since, found.previous)
    else {
        return json!({ "segments": [], "codec": null, "sound": if found.heard { "pending" } else { "none" }, "soundUrl": null });
    };
    let segments: Vec<Value> = planned
        .chunks
        .iter()
        .map(|chunk| {
            let ready = source_of(&dir, &planned, manifest.as_ref(), &chunk.key).is_some();
            json!({ "start": chunk.start, "end": chunk.end, "key": chunk.key, "ready": ready })
        })
        .collect();
    let codec = planned
        .chunks
        .iter()
        .find_map(|chunk| source_of(&dir, &planned, manifest.as_ref(), &chunk.key))
        .and_then(|source| codec_of(&source.path));
    let url = if !found.heard {
        None
    } else if found.previous {
        address_of(
            id,
            manifest
                .as_ref()
                .filter(|manifest| manifest.sound.is_some())
                .map(|manifest| manifest.output.as_path()),
        )
    } else {
        sound_url(cache, id, &found.output)
    };
    let sound = if !found.heard {
        "none"
    } else if url.is_some() {
        "ready"
    } else {
        "pending"
    };
    json!({ "segments": segments, "codec": codec, "sound": sound, "soundUrl": url })
}

/// The chunks a phone can play now from frame `from` on: the one holding it and those made after it in a row; whether
/// that's all of them to the end.
pub fn playable(
    cache: &Path,
    id: &str,
    found: &Found,
    from: i64,
) -> Option<(Vec<PlanChunk>, bool)> {
    let (dir, planned, manifest) =
        chunks_of(cache, id, &found.output, found.since, found.previous)?;
    let sound_there = if found.previous {
        manifest
            .as_ref()
            .is_some_and(|manifest| manifest.sound.is_some())
    } else {
        sound_of(id, &found.output, manifest.as_ref()).is_some()
    };
    if found.heard && !sound_there {
        return Some((Vec::new(), false));
    }
    let mut ordered = planned.chunks.clone();
    ordered.sort_by_key(|chunk| chunk.start);
    let first = ordered
        .iter()
        .position(|chunk| chunk.end > from)
        .unwrap_or(0);
    let chunks: Vec<PlanChunk> = ordered
        .iter()
        .skip(first)
        .take_while(|chunk| source_of(&dir, &planned, manifest.as_ref(), &chunk.key).is_some())
        .cloned()
        .collect();
    let whole = first + chunks.len() == ordered.len();
    Some((chunks, whole))
}

/// The EVENT playlist of what `playable` gives: the chunks so far, and `#EXT-X-ENDLIST` once the last is in.
pub fn playlist(rev: u64, fps: f64, chunks: &[PlanChunk], whole: bool) -> String {
    let seconds = |chunk: &PlanChunk| (chunk.end - chunk.start) as f64 / fps;
    let longest = chunks.iter().map(seconds).fold(0.0_f64, f64::max);
    let target = longest.ceil().max(1.0) as u64;
    let mut lines = vec![
        "#EXTM3U".to_owned(),
        "#EXT-X-VERSION:3".to_owned(),
        "#EXT-X-PLAYLIST-TYPE:EVENT".to_owned(),
        format!("#EXT-X-TARGETDURATION:{target}"),
        "#EXT-X-MEDIA-SEQUENCE:0".to_owned(),
        "#EXT-X-START:TIME-OFFSET=0,PRECISE=YES".to_owned(),
        "#EXT-X-INDEPENDENT-SEGMENTS".to_owned(),
    ];
    for chunk in chunks {
        lines.push(format!("#EXTINF:{:.6},", seconds(chunk)));
        lines.push(format!("hls/{rev}/{}.ts", chunk.key));
    }
    if whole {
        lines.push("#EXT-X-ENDLIST".to_owned());
    }
    format!("{}\n", lines.join("\n"))
}

/// A chunk that can't be given yet: asked again in a second.
pub fn not_yet(said: &str) -> Response {
    let mut response = (StatusCode::SERVICE_UNAVAILABLE, said.to_owned()).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    response
}

fn error(status: StatusCode, said: &str) -> Response {
    (status, axum::Json(json!({ "error": said }))).into_response()
}

fn key_ok(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// FFmpeg run to its end with `input` on its stdin: what it wrote, whether it ended well, and what it said.
fn ffmpeg_bytes(
    args: &[String],
    input: Option<Vec<u8>>,
) -> Result<(Vec<u8>, bool, String), String> {
    let mut argv = vec![edit_engine::util::ffmpeg().to_string_lossy().into_owned()];
    argv.extend(args.iter().cloned());
    let mut command = crate::process::Group::command(&argv).map_err(|error| error.to_string())?;
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut group = crate::process::Group::spawn(command).map_err(|error| error.to_string())?;
    let writer = group
        .child()
        .stdin
        .take()
        .zip(input)
        .map(|(mut stdin, bytes)| {
            std::thread::spawn(move || {
                let _ = stdin.write_all(&bytes);
            })
        });
    let stdout = group.child().stdout.take();
    let stderr = group.child().stderr.take();
    let out = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = stdout {
            let _ = pipe.read_to_end(&mut bytes);
        }
        bytes
    });
    let said = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut pipe) = stderr {
            let _ = pipe.read_to_string(&mut text);
        }
        text
    });
    let status = group
        .wait_until(Instant::now() + CHUNK_TIME)
        .map_err(|error| error.to_string())?;
    let Some(status) = status else {
        group.kill();
        return Err("FFmpeg took too long".to_owned());
    };
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    Ok((
        out.join().unwrap_or_default(),
        status.success(),
        said.join().unwrap_or_default(),
    ))
}

/// A sound's AAC as ADTS (`<chunk folder>/sound-<version>.aac`), indexed: where each frame starts, the first's time,
/// and the rate.
struct Adts {
    path: PathBuf,
    offsets: Vec<usize>,
    first: f64,
    rate: f64,
}

fn adts_of(dir: &Path, sound: &Path) -> Result<Arc<Adts>, String> {
    static MADE: OnceLock<Mutex<HashMap<PathBuf, Arc<Adts>>>> = OnceLock::new();
    let made = MADE.get_or_init(|| Mutex::new(HashMap::new()));
    let path = dir.join(format!(
        "sound-{}.aac",
        version_of(sound).unwrap_or_else(|| "unknown".to_owned())
    ));
    if let Some(known) = made
        .lock()
        .get(&path)
        .filter(|_| crate::files::is_file(&path))
    {
        return Ok(Arc::clone(known));
    }
    let info = edit_engine::probe::info(sound)?;
    let rate = info
        .first(edit_engine::probe::Kind::Audio)
        .and_then(|stream| stream.sample_rate)
        .map(f64::from)
        .filter(|rate| *rate > 0.0)
        .ok_or("the sound has no rate")?;
    let first = edit_engine::probe::first_packet(sound, "a:0")?
        .and_then(|packet| packet.pts)
        .unwrap_or(0.0);
    let partial = PathBuf::from(format!("{}.{}.partial", path.display(), std::process::id()));
    let (_, ok, said) = ffmpeg_bytes(
        &[
            "-v",
            "error",
            "-nostdin",
            "-y",
            "-i",
            &sound.to_string_lossy(),
            "-map",
            "0:a:0",
            "-c",
            "copy",
            "-f",
            "adts",
            &partial.to_string_lossy(),
        ]
        .map(str::to_owned),
        None,
    )?;
    if !ok {
        let _ = std::fs::remove_file(&partial);
        return Err(crate::process::last_line(
            &said,
            "FFmpeg couldn't copy the sound",
        ));
    }
    std::fs::rename(&partial, &path).map_err(|error| error.to_string())?;
    let bytes = std::fs::read(&path).map_err(|error| error.to_string())?;
    let mut offsets = Vec::new();
    let mut at = 0;
    while at + 7 <= bytes.len() {
        let byte = |n: usize| usize::from(bytes.get(at + n).copied().unwrap_or(0));
        if byte(0) != 0xff || byte(1) & 0xf0 != 0xf0 {
            return Err("the sound's ADTS lost its frames".to_owned());
        }
        let length = ((byte(3) & 0x03) << 11) | (byte(4) << 3) | (byte(5) >> 5);
        if length < 7 {
            return Err("the sound's ADTS lost its frames".to_owned());
        }
        offsets.push(at);
        at += length;
    }
    offsets.push(bytes.len());
    let adts = Arc::new(Adts {
        path: path.clone(),
        offsets,
        first,
        rate,
    });
    made.lock().insert(path, Arc::clone(&adts));
    Ok(adts)
}

/// The sound's AAC frames for `[from, to)` seconds of the render, cut on its frames' own grid, and when the first starts.
fn sound_slice(dir: &Path, sound: &Path, from: f64, to: f64) -> Result<(Vec<u8>, f64), String> {
    let adts = adts_of(dir, sound)?;
    let frames = adts.offsets.len().saturating_sub(1);
    let frame = |seconds: f64| {
        let at = ((seconds - adts.first) * adts.rate / 1024.0)
            .round()
            .max(0.0) as usize;
        at.min(frames)
    };
    // Never the encoder's priming before 0.
    let start = frame(from.max(0.0));
    let end = frame(to).max(start);
    let (Some(&a), Some(&b)) = (adts.offsets.get(start), adts.offsets.get(end)) else {
        return Err("the sound is shorter than the chunk".to_owned());
    };
    let mut file = std::fs::File::open(&adts.path).map_err(|error| error.to_string())?;
    let mut bytes = vec![0; b - a];
    std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(a as u64))
        .map_err(|error| error.to_string())?;
    file.read_exact(&mut bytes)
        .map_err(|error| error.to_string())?;
    Ok((bytes, adts.first + start as f64 * 1024.0 / adts.rate))
}

/// Chunk `key` of the render as MPEG-TS for HLS: its picture copied and its stretch of the render's sound, both stamped
/// from the chunk's place in the edit. Blocking (FFmpeg).
pub fn hls_segment(cache: &Path, id: &str, key: &str, found: &Found) -> Response {
    if !key_ok(key) {
        return error(StatusCode::BAD_REQUEST, "not a chunk");
    }
    let Some((dir, planned, manifest)) =
        chunks_of(cache, id, &found.output, found.since, found.previous)
    else {
        return not_yet("that chunk isn't made yet");
    };
    let Some(chunk) = planned.chunks.iter().find(|one| one.key == key) else {
        return error(StatusCode::NOT_FOUND, "no such chunk in this render");
    };
    let Some(source) = source_of(&dir, &planned, manifest.as_ref(), key) else {
        return not_yet("that chunk isn't made yet");
    };
    let sound = if !found.heard {
        None
    } else if found.previous {
        manifest
            .as_ref()
            .filter(|manifest| manifest.sound.is_some())
            .map(|manifest| manifest.output.clone())
    } else {
        sound_of(id, &found.output, manifest.as_ref())
    };
    if found.heard && sound.is_none() {
        return not_yet("the sound isn't mixed yet");
    }
    let fps = found.fps.max(1.0);
    // Its place in the render: the render's frame 0 is the plan's first chunk's start.
    let first = planned
        .chunks
        .iter()
        .map(|one| one.start)
        .min()
        .unwrap_or(0);
    let at = (chunk.start - first) as f64 / fps;
    let heard = match &sound {
        Some(sound) => match sound_slice(&dir, sound, at, (chunk.end - first) as f64 / fps) {
            Ok(heard) => Some(heard),
            Err(said) => {
                crate::diag::warn(
                    "playback",
                    &format!("{id}: chunk {key}'s sound for HLS: {said}"),
                );
                return not_yet("that chunk couldn't be read just now");
            }
        },
        None => None,
    };
    let mut args: Vec<String> = ["-v", "error", "-nostdin"].map(str::to_owned).to_vec();
    if source.at > 0 {
        args.extend([
            "-ss".to_owned(),
            format!("{:.6}", (source.at as f64 + 0.5) / fps),
        ]);
    }
    let shift = HLS_BASE + at + if source.at > 0 { 0.5 / fps } else { 0.0 };
    args.extend([
        "-itsoffset".to_owned(),
        format!("{shift:.6}"),
        "-i".to_owned(),
        source.path.to_string_lossy().into_owned(),
    ]);
    let input = heard.map(|(bytes, start)| {
        args.extend([
            "-itsoffset".to_owned(),
            format!("{:.6}", HLS_BASE + start),
            "-f".to_owned(),
            "aac".to_owned(),
            "-i".to_owned(),
            "pipe:0".to_owned(),
        ]);
        bytes
    });
    let with_sound = input.is_some();
    args.extend([
        "-frames:v".to_owned(),
        source.frames.to_string(),
        "-map".to_owned(),
        "0:v:0".to_owned(),
    ]);
    if with_sound {
        args.extend(["-map".to_owned(), "1:a:0".to_owned()]);
    }
    args.extend(["-c", "copy", "-f", "mpegts", "pipe:1"].map(str::to_owned));
    match ffmpeg_bytes(&args, input) {
        Ok((bytes, true, _)) if !bytes.is_empty() => (
            [
                (header::CONTENT_TYPE, HeaderValue::from_static("video/mp2t")),
                (
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("private, max-age=3600"),
                ),
            ],
            bytes,
        )
            .into_response(),
        outcome => {
            let why = match outcome {
                Ok((_, true, _)) => "nothing written".to_owned(),
                Ok((_, false, said)) => format!(
                    "FFmpeg failed: {}",
                    said.trim().chars().take(200).collect::<String>()
                ),
                Err(said) => said,
            };
            crate::diag::warn(
                "playback",
                &format!("{id}: chunk {key} for HLS: {why}; asked again"),
            );
            not_yet("that chunk couldn't be read just now")
        }
    }
}

/// The frames in a fragmented MP4's bytes: every moof's trun sample counts, summed.
pub fn fragment_frames(bytes: &[u8]) -> u64 {
    fn be32(bytes: &[u8], at: usize) -> Option<u32> {
        bytes
            .get(at..at + 4)
            .and_then(|four| <[u8; 4]>::try_from(four).ok())
            .map(u32::from_be_bytes)
    }
    fn boxes(bytes: &[u8], from: usize, to: usize) -> Vec<(usize, usize, [u8; 4])> {
        let mut out = Vec::new();
        let mut at = from;
        while at + 8 <= to {
            let (Some(size), Some(kind)) = (
                be32(bytes, at),
                bytes
                    .get(at + 4..at + 8)
                    .and_then(|four| <[u8; 4]>::try_from(four).ok()),
            ) else {
                break;
            };
            let size = size as usize;
            if size < 8 || at + size > to {
                break;
            }
            out.push((at, size, kind));
            at += size;
        }
        out
    }
    let mut frames = 0_u64;
    for (moof, size, kind) in boxes(bytes, 0, bytes.len()) {
        if &kind != b"moof" {
            continue;
        }
        for (traf, size, kind) in boxes(bytes, moof + 8, moof + size) {
            if &kind != b"traf" {
                continue;
            }
            for (trun, size, kind) in boxes(bytes, traf + 8, traf + size) {
                if &kind == b"trun" && size >= 16 {
                    frames += u64::from(be32(bytes, trun + 12).unwrap_or(0));
                }
            }
        }
    }
    frames
}

/// Chunk `key` as a fragmented MP4 (picture only), answered only once FFmpeg has made all of its frames: one cut
/// short is a 503 asked again (the page keeps a chunk for good). Blocking (FFmpeg).
pub fn segment(cache: &Path, id: &str, key: &str, fps: f64, output: &Path) -> Response {
    if !key_ok(key) {
        return error(StatusCode::BAD_REQUEST, "not a chunk");
    }
    let dir = chunk_dir(cache, id);
    let manifest = manifest_of(&dir);
    let previous = manifest_at(&previous_manifest(&previous_of(output)));
    let plans = [
        (read_plan(&dir), manifest.as_ref()),
        (manifest.as_ref().map(planned_by), manifest.as_ref()),
        (previous.as_ref().map(planned_by), previous.as_ref()),
    ];
    let source = plans.iter().find_map(|(planned, from)| {
        planned
            .as_ref()
            .and_then(|planned| source_of(&dir, planned, *from, key))
    });
    let Some(source) = source else {
        return error(StatusCode::NOT_FOUND, "that chunk isn't made yet");
    };
    let fps = fps.max(1.0);
    let mut args: Vec<String> = ["-v", "error", "-nostdin"].map(str::to_owned).to_vec();
    if source.at > 0 {
        args.extend([
            "-ss".to_owned(),
            format!("{:.6}", (source.at as f64 + 0.5) / fps),
        ]);
    }
    args.extend([
        "-i".to_owned(),
        source.path.to_string_lossy().into_owned(),
        "-frames:v".to_owned(),
        source.frames.to_string(),
    ]);
    args.extend(
        [
            "-map",
            "0:v:0",
            "-c",
            "copy",
            "-movflags",
            "frag_keyframe+empty_moov+default_base_moof",
            "-f",
            "mp4",
            "pipe:1",
        ]
        .map(str::to_owned),
    );
    let made = ffmpeg_bytes(&args, None);
    let frames = match &made {
        Ok((bytes, true, _)) => fragment_frames(bytes),
        _ => 0,
    };
    let wanted = u64::try_from(source.frames).unwrap_or(0);
    match made {
        Ok((bytes, true, _)) if frames >= wanted => (
            [
                (header::CONTENT_TYPE, HeaderValue::from_static("video/mp4")),
                (
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("private, max-age=31536000, immutable"),
                ),
            ],
            bytes,
        )
            .into_response(),
        _ => {
            crate::diag::warn(
                "playback",
                &format!(
                    "{id}: chunk {key} for the viewer: {frames} of its {wanted} frames; asked again"
                ),
            );
            not_yet("that chunk couldn't be read just now")
        }
    }
}

/// The sound's address now, versioned by the file it reads (the mix, then the joined render).
pub fn sound_url(cache: &Path, id: &str, output: &Path) -> Option<String> {
    let manifest = manifest_of(&chunk_dir(cache, id));
    let path = sound_of(id, output, manifest.as_ref());
    address_of(id, path.as_deref())
}

/// A sound file's version: its size and when it was written (a hard link keeps both).
fn version_of(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let at = modified_ms(path)?;
    Some(format!("{}-{}", meta.len(), at.floor() as u64))
}

fn address_of(id: &str, path: Option<&Path>) -> Option<String> {
    let version = version_of(path?)?;
    Some(format!("{}/playback/sound?v={version}", url_base(id)))
}

/// Where an edit's render's routes are.
pub fn url_base(id: &str) -> String {
    if let Some(script) = crate::playback::cut::script_id(id) {
        return format!("/api/writer/scripts/{}", crate::exports::encode(script));
    }
    format!("/api/projects/{}", crate::exports::encode(id))
}

/// The sound file to serve for version `asked`: the kept render's when that's the one it names, else the render's now.
pub fn sound_path(cache: &Path, id: &str, output: &Path, asked: Option<&str>) -> Option<PathBuf> {
    let before = manifest_at(&previous_manifest(&previous_of(output)));
    if let (Some(asked), Some(before)) = (asked, before.as_ref()) {
        if before.sound.is_some() && version_of(&before.output).as_deref() == Some(asked) {
            return Some(before.output.clone());
        }
    }
    sound_of(id, output, manifest_of(&chunk_dir(cache, id)).as_ref())
}

/// Keeps the render about to be replaced playable until the viewer moves to the new one: its joined file hard-linked
/// to `previous` and its manifest kept beside it pointing there. One render back is all that's kept.
pub fn keep_previous(cache: &Path, id: &str, output: &Path, previous: &Path, whole: bool) -> bool {
    let _ = std::fs::remove_file(previous);
    let _ = std::fs::remove_file(previous_manifest(previous));
    if whole {
        return std::fs::hard_link(output, previous).is_ok();
    }
    let manifest = manifest_of(&chunk_dir(cache, id));
    let Some(mut manifest) = manifest.filter(|manifest| manifest.output == output) else {
        return false;
    };
    if std::fs::hard_link(output, previous).is_err() {
        return false;
    }
    manifest.output = previous.to_path_buf();
    let text = serde_json::to_vec(&manifest).unwrap_or_default();
    std::fs::write(previous_manifest(previous), text).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_playlist_lists_the_chunks_made_and_ends_once_whole() {
        let chunks = vec![
            PlanChunk {
                start: 0,
                end: 300,
                key: "a".to_owned(),
            },
            PlanChunk {
                start: 300,
                end: 450,
                key: "b".to_owned(),
            },
        ];
        let text = playlist(7, 30.0, &chunks, true);
        assert_eq!(
            text,
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-TARGETDURATION:10\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-START:TIME-OFFSET=0,PRECISE=YES\n#EXT-X-INDEPENDENT-SEGMENTS\n#EXTINF:10.000000,\nhls/7/a.ts\n#EXTINF:5.000000,\nhls/7/b.ts\n#EXT-X-ENDLIST\n"
        );
        assert!(!playlist(7, 30.0, &[], false).contains("ENDLIST"));
        assert!(playlist(7, 30.0, &[], false).contains("#EXT-X-TARGETDURATION:1\n"));
    }

    #[test]
    fn fragment_frames_counts_every_trun() {
        let boxed = |kind: &[u8; 4], body: &[u8]| {
            let mut out = u32::try_from(body.len() + 8)
                .unwrap()
                .to_be_bytes()
                .to_vec();
            out.extend_from_slice(kind);
            out.extend_from_slice(body);
            out
        };
        let mut trun_body = vec![0, 0, 0, 1];
        trun_body.extend_from_slice(&12_u32.to_be_bytes());
        let trun = boxed(b"trun", &trun_body);
        let traf = boxed(b"traf", &trun);
        let moof = boxed(b"moof", &traf);
        let mut file = boxed(b"ftyp", b"isom");
        file.extend(moof.clone());
        file.extend(moof);
        assert_eq!(fragment_frames(&file), 24);
        assert_eq!(fragment_frames(b"junk"), 0);
        assert_eq!(
            previous_of(Path::new("/c/p.mp4")),
            PathBuf::from("/c/p.previous.mp4")
        );
        assert_eq!(
            previous_manifest(Path::new("/c/p.previous.mp4")),
            PathBuf::from("/c/p.previous.manifest.json")
        );
    }
}
