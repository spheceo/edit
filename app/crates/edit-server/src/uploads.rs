//! What people drop into a project, whatever it is (apps/server/src/uploads.ts). Video, sound and pictures Edit reads
//! are imported as they are; other pictures (HEIC, AVIF, PSD, RAW…) become PNGs, other video and sound (WMV, FLV,
//! MPG, WMA, AMR…) MP4 or M4A, each beside the project's media (`converted/`); anything else (a PDF, a Doc, a text
//! file) is kept as one of the project's files (`files/`). Each upload is remembered (`uploads.json` in the project's
//! media folder, its last 500) so the agent's context can say what the person added.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::diag;
use crate::files::write_atomic;
use crate::media::{extension, is_image_path, is_media_path};

/// Pictures FFmpeg reads that Edit doesn't play: made PNGs (`sips` on a Mac).
pub const PICTURES: &[&str] = &[
    "heic", "heif", "avif", "psd", "ico", "icns", "jp2", "tga", "exr", "dng", "cr2", "cr3", "nef",
    "arw", "orf", "rw2", "raf", "srw", "pef",
];
/// Text a file's words are read from as they are.
const PLAIN: &[&str] = &[
    "txt", "md", "markdown", "csv", "tsv", "json", "srt", "vtt", "xml", "yaml", "yml", "log",
];
/// Documents macOS's `textutil` reads.
const DOCUMENTS: &[&str] = &[
    "doc",
    "docx",
    "rtf",
    "rtfd",
    "odt",
    "html",
    "htm",
    "webarchive",
    "wordml",
];
/// The longest a conversion may take before it's ended.
const TOOL_TIME: Duration = Duration::from_secs(120);
/// How many uploads are remembered.
const KEPT: usize = 500;
/// The most one upload may be.
pub const LIMIT: u64 = 100 * 1024 * 1024 * 1024;
/// An upload that sends nothing for this long is abandoned.
pub const IDLE: Duration = Duration::from_secs(60);

fn list_of(dir: &Path) -> PathBuf {
    dir.join("uploads.json")
}

/// One upload, as uploads.json keeps it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Uploaded {
    /// When it landed (ms).
    pub at: u64,
    /// The name it was dropped with.
    pub name: String,
    /// The media it became, or none for a file kept as it is.
    pub media: Option<String>,
    /// A file kept as it is: where it is.
    pub file: Option<String>,
    /// Converted from this extension (a HEIC made PNG).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

impl Uploaded {
    pub fn new(
        at: u64,
        name: &str,
        media: Option<&str>,
        file: Option<&Path>,
        from: Option<&str>,
    ) -> Self {
        Self {
            at,
            name: name.to_owned(),
            media: media.map(str::to_owned),
            file: file.map(|file| file.to_string_lossy().into_owned()),
            from: from.map(str::to_owned),
        }
    }
}

/// What was uploaded to the project whose media folder is `dir`, oldest first.
pub fn list(dir: &Path) -> Vec<Uploaded> {
    std::fs::read(list_of(dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<Value>>(&bytes).ok())
        .map(|rows| {
            rows.into_iter()
                .filter_map(|row| serde_json::from_value(row).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Remembers an upload (`JSON.stringify(…, null, 1)`, its last 500).
pub fn remember(dir: &Path, entry: Uploaded) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut rows = list(dir);
    rows.push(entry);
    let skip = rows.len().saturating_sub(KEPT);
    let rows: Vec<Uploaded> = rows.into_iter().skip(skip).collect();
    let mut out = Vec::new();
    let mut writer = serde_json::Serializer::with_formatter(
        &mut out,
        serde_json::ser::PrettyFormatter::with_indent(b" "),
    );
    rows.serialize(&mut writer).map_err(std::io::Error::other)?;
    write_atomic(&list_of(dir), &out)
}

/// `remember`, a failure only said in the log.
pub fn note(dir: &Path, entry: Uploaded) {
    if let Err(error) = remember(dir, entry) {
        diag::warn("upload", &format!("noting what was added: {error}"));
    }
}

/// How a dropped file goes in.
#[derive(Clone, Debug, PartialEq)]
pub enum Plan {
    /// As media: the file itself, or what it was converted to (`from`: the extension it had).
    Media { path: PathBuf, from: Option<String> },
    /// Kept as one of the project's files.
    File,
}

/// A tool's run: whether it ended well, and its output (its last three lines of complaint when it didn't).
fn run(argv: &[String]) -> (bool, String) {
    match crate::process::run(argv, TOOL_TIME) {
        Ok(done) if done.status.success() => (true, done.stdout_text()),
        Ok(done) => {
            let said = done.stderr_text();
            let lines: Vec<&str> = said.trim().lines().collect();
            let skip = lines.len().saturating_sub(3);
            (false, lines.get(skip..).unwrap_or(&[]).join(" "))
        }
        Err(error) => (false, error.to_string()),
    }
}

fn tool(name: &str) -> String {
    let path = if name == "ffprobe" {
        edit_engine::util::ffprobe()
    } else {
        edit_engine::util::ffmpeg()
    };
    path.to_string_lossy().into_owned()
}

/// Which streams a file has, as FFmpeg reads it (none when it can't): video, audio, and the video's frames.
fn streams(path: &Path) -> (bool, bool, u64) {
    let (ok, out) = run(&[
        tool("ffprobe"),
        "-v".to_owned(),
        "error".to_owned(),
        "-show_entries".to_owned(),
        "stream=codec_type,nb_frames,codec_name".to_owned(),
        "-of".to_owned(),
        "json".to_owned(),
        path.to_string_lossy().into_owned(),
    ]);
    if !ok {
        return (false, false, 0);
    }
    let found = serde_json::from_str::<Value>(&out)
        .ok()
        .and_then(|said| said.get("streams").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    let kind = |one: &Value| {
        one.get("codec_type")
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let video = found
        .iter()
        .find(|one| kind(one).as_deref() == Some("video"));
    let frames = video
        .and_then(|one| one.get("nb_frames"))
        .and_then(|frames| match frames {
            Value::String(text) => text.parse::<u64>().ok(),
            other => other.as_u64(),
        })
        .unwrap_or(0);
    (
        video.is_some(),
        found
            .iter()
            .any(|one| kind(one).as_deref() == Some("audio")),
        frames,
    )
}

/// `dir/wanted`, or `dir/<stem> 2.<ext>`, ` 3`… when that's taken.
fn free(dir: &Path, wanted: &str) -> PathBuf {
    let mut made = dir.join(wanted);
    let mut n = 2;
    while made.exists() {
        made = dir.join(numbered(wanted, n));
        n += 1;
    }
    made
}

/// `name` with ` n` before its extension (uploads.ts `name.replace(/(\.[^.]+)?$/, …)`).
pub fn numbered(name: &str, n: u32) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !ext.is_empty() => format!("{stem} {n}.{ext}"),
        _ => format!("{name} {n}"),
    }
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "upload".to_owned())
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// How `path` goes into the project (blocking: it may convert it): Edit's own media as it is; another picture as a
/// PNG, another video or sound as MP4 or M4A, made in `dir`; else kept as a file.
pub fn plan(path: &Path, dir: &Path) -> Plan {
    let ext = extension(path);
    if is_media_path(path) || is_image_path(path) {
        return Plan::Media {
            path: path.to_path_buf(),
            from: None,
        };
    }
    let stem = file_stem(path);
    if std::fs::create_dir_all(dir).is_err() {
        return Plan::File;
    }
    let source = path.to_string_lossy().into_owned();
    let made_as = |out: PathBuf| Plan::Media {
        path: out,
        from: Some(ext.clone()),
    };
    if PICTURES.contains(&ext.as_str()) {
        let out = free(dir, &format!("{stem}.png"));
        let target = out.to_string_lossy().into_owned();
        let argv: Vec<String> = if cfg!(target_os = "macos") {
            [
                "/usr/bin/sips",
                "-s",
                "format",
                "png",
                &source,
                "--out",
                &target,
            ]
            .map(str::to_owned)
            .to_vec()
        } else {
            vec![
                tool("ffmpeg"),
                "-v".into(),
                "error".into(),
                "-y".into(),
                "-i".into(),
                source.clone(),
                "-frames:v".into(),
                "1".into(),
                "-update".into(),
                "1".into(),
                target,
            ]
        };
        let (ok, said) = run(&argv);
        if ok && out.exists() {
            return made_as(out);
        }
        let _ = std::fs::remove_file(&out);
        diag::warn(
            "upload",
            &format!(
                "{}: not made a picture ({said}); kept as a file",
                file_name(path)
            ),
        );
        return Plan::File;
    }
    // A text or document never goes through FFmpeg (it reads some text as pictures).
    if PLAIN.contains(&ext.as_str()) || DOCUMENTS.contains(&ext.as_str()) || ext == "pdf" {
        return Plan::File;
    }
    let (video, audio, frames) = streams(path);
    let ffmpeg = |rest: &[&str], out: &Path| {
        let mut argv = vec![
            tool("ffmpeg"),
            "-v".to_owned(),
            "error".to_owned(),
            "-y".to_owned(),
            "-i".to_owned(),
            source.clone(),
        ];
        argv.extend(rest.iter().map(|arg| (*arg).to_owned()));
        argv.push(out.to_string_lossy().into_owned());
        run(&argv)
    };
    if video && frames != 1 {
        let out = free(dir, &format!("{stem}.mp4"));
        let mut rest = vec!["-map", "0:v:0"];
        if audio {
            rest.extend(["-map", "0:a:0", "-c:a", "aac", "-b:a", "256k"]);
        }
        rest.extend([
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "18",
            "-pix_fmt",
            "yuv420p",
            "-vf",
            "scale=trunc(iw/2)*2:trunc(ih/2)*2",
            "-movflags",
            "+faststart",
        ]);
        let (ok, said) = ffmpeg(&rest, &out);
        if ok {
            return made_as(out);
        }
        let _ = std::fs::remove_file(&out);
        diag::warn(
            "upload",
            &format!(
                "{}: not made a video ({said}); kept as a file",
                file_name(path)
            ),
        );
        return Plan::File;
    }
    if video {
        let out = free(dir, &format!("{stem}.png"));
        if ffmpeg(&["-frames:v", "1"], &out).0 {
            return made_as(out);
        }
        let _ = std::fs::remove_file(&out);
    }
    if audio {
        let out = free(dir, &format!("{stem}.m4a"));
        let (ok, said) = ffmpeg(&["-vn", "-c:a", "aac", "-b:a", "256k"], &out);
        if ok {
            return made_as(out);
        }
        let _ = std::fs::remove_file(&out);
        diag::warn(
            "upload",
            &format!(
                "{}: not made a sound ({said}); kept as a file",
                file_name(path)
            ),
        );
    }
    Plan::File
}

/// `dir/name`, or `dir/<stem>-2.<ext>`, `-3`… when taken, made empty so two uploads never pick one name (routes.ts
/// `reserveUpload`).
pub fn reserve(dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let path = Path::new(name);
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "upload".to_owned());
    let ext = path
        .extension()
        .map(|ext| ext.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut n = 1_u64;
    loop {
        let candidate = dir.join(match (n, ext.is_empty()) {
            (1, _) => name.to_owned(),
            (_, true) => format!("{stem}-{n}"),
            (_, false) => format!("{stem}-{n}.{ext}"),
        });
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(_) => return Ok(candidate),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(error) => return Err(error),
        }
    }
}

/// Keeps `from` as one of the project's files in `<dir>/files`, under `name` or the next free ` n` of it: moved
/// (`moved`) or copied. Where it's kept.
pub fn keep_file(dir: &Path, from: &Path, name: &str, moved: bool) -> std::io::Result<PathBuf> {
    let files = dir.join("files");
    std::fs::create_dir_all(&files)?;
    let mut n = 2;
    let mut kept = files.join(name);
    loop {
        if moved {
            if !kept.exists() {
                std::fs::rename(from, &kept)?;
                return Ok(kept);
            }
        } else {
            // Never over a file of the same name, even one another import is copying meanwhile.
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&kept)
            {
                Ok(mut out) => {
                    let mut input = std::fs::File::open(from)?;
                    if let Err(error) = std::io::copy(&mut input, &mut out) {
                        drop(out);
                        let _ = std::fs::remove_file(&kept);
                        return Err(error);
                    }
                    return Ok(kept);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        kept = files.join(numbered(name, n));
        n += 1;
    }
}

/// What a body's stream gives: bytes, or why it stopped.
pub type Piece = Result<axum::body::Bytes, String>;

/// Writes a stream of `pieces` to `path` (made new), stopping at the announced `size`; nothing for `IDLE` gives up
/// (uploads.ts `receive`). The file is written and synced on a thread of its own, so the async workers never wait on
/// the disk. The bytes written.
pub async fn stream_to_file<S>(
    mut pieces: S,
    path: &Path,
    size: Option<u64>,
    limit: u64,
) -> Result<u64, String>
where
    S: futures_util::Stream<Item = Piece> + Unpin,
{
    use futures_util::StreamExt;
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| error.to_string())?;
    // A few pieces in flight at most: a slow disk slows the upload instead of filling memory.
    let (send, receive) = std::sync::mpsc::sync_channel::<axum::body::Bytes>(8);
    let (done, written) = tokio::sync::oneshot::channel::<Result<(), String>>();
    std::thread::Builder::new()
        .name("upload-writer".to_owned())
        .spawn(move || {
            use std::io::Write;
            let mut file = file;
            let mut result = Ok(());
            // Ends when the sender is dropped: the stream ended or was given up.
            while let Ok(piece) = receive.recv() {
                if let Err(error) = file.write_all(&piece) {
                    result = Err(error.to_string());
                    break;
                }
            }
            if result.is_ok() {
                result = file.sync_all().map_err(|error| error.to_string());
            }
            let _ = done.send(result);
        })
        .map_err(|error| error.to_string())?;
    let mut received: u64 = 0;
    let streamed: Result<(), String> = async {
        while size.is_none_or(|size| received < size) {
            let next = match tokio::time::timeout(IDLE, pieces.next()).await {
                Err(_) => return Err("no data for a minute".to_owned()),
                Ok(None) => break,
                Ok(Some(next)) => next?,
            };
            received += next.len() as u64;
            if received > limit || size.is_some_and(|size| received > size) {
                return Err("upload exceeds its size limit".to_owned());
            }
            let queued = match send.try_send(next) {
                Ok(()) => true,
                Err(std::sync::mpsc::TrySendError::Full(piece)) => {
                    // The writer's queue full (a slow disk): waited for on the blocking pool, never on this worker.
                    let sender = send.clone();
                    tokio::task::spawn_blocking(move || sender.send(piece).is_ok())
                        .await
                        .unwrap_or(false)
                }
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => false,
            };
            if !queued {
                return Err("the file stopped being written".to_owned());
            }
        }
        Ok(())
    }
    .await;
    drop(send);
    let wrote = written
        .await
        .unwrap_or_else(|_| Err("the file's writer stopped".to_owned()));
    streamed?;
    wrote?;
    if let Some(size) = size {
        if size != received {
            return Err(format!("received {received} of {size} bytes"));
        }
    }
    Ok(received)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_numbered_as_bun_numbers_them() {
        assert_eq!(numbered("a.pdf", 2), "a 2.pdf");
        assert_eq!(numbered("notes", 3), "notes 3");
        assert_eq!(numbered("a.b.c", 2), "a.b 2.c");
    }

    #[test]
    fn uploads_are_reserved_by_the_next_free_name() {
        let dir = tempfile::tempdir().unwrap();
        let first = reserve(dir.path(), "clip.mp4").unwrap();
        let second = reserve(dir.path(), "clip.mp4").unwrap();
        let bare = reserve(dir.path(), "noext").unwrap();
        let bare2 = reserve(dir.path(), "noext").unwrap();
        assert_eq!(first.file_name().unwrap(), "clip.mp4");
        assert_eq!(second.file_name().unwrap(), "clip-2.mp4");
        assert_eq!(bare.file_name().unwrap(), "noext");
        assert_eq!(bare2.file_name().unwrap(), "noext-2");
    }

    #[test]
    fn uploads_are_remembered_one_space_indented() {
        let dir = tempfile::tempdir().unwrap();
        remember(
            dir.path(),
            Uploaded::new(5, "a.png", Some("m1"), None, Some("heic")),
        )
        .unwrap();
        let text = std::fs::read_to_string(dir.path().join("uploads.json")).unwrap();
        assert_eq!(
            text,
            "[\n {\n  \"at\": 5,\n  \"name\": \"a.png\",\n  \"media\": \"m1\",\n  \"file\": null,\n  \"from\": \"heic\"\n }\n]"
        );
        assert_eq!(list(dir.path()).len(), 1);
    }

    #[test]
    fn documents_are_kept_as_files() {
        let dir = tempfile::tempdir().unwrap();
        let doc = dir.path().join("brief.pdf");
        std::fs::write(&doc, b"%PDF").unwrap();
        assert_eq!(plan(&doc, &dir.path().join("converted")), Plan::File);
        let clip = dir.path().join("a.mp4");
        assert_eq!(
            plan(&clip, &dir.path().join("converted")),
            Plan::Media {
                path: clip.clone(),
                from: None
            }
        );
    }
}
