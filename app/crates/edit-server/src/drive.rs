//! Exports on the team's Google Drive (drive.ts). A whole export of a subtitled video goes to the "Subtitles"
//! folder; an export asked for Drive goes to "Render"; one sent to a folder named (`edit export --drive <folder>`)
//! goes there, and the same name sent again with `--replace` gets new contents in the file it made before. Anyone
//! with the link may view a new file, and the project keeps the link (`project.drive`) for as long as the file is on
//! Drive: the UI asks for it (`checked`), which clears a link to a file deleted or trashed. Edit never deletes a file
//! on Drive.
//!
//! By default requests go through the relay's Google gateway (`<relay>/v1/google/www.googleapis.com/…`, the person's own
//! Edit sign-in), as the sound library's do (library.rs). The upload is Drive's resumable one: a session, kept with
//! its `drive` job as soon as Drive gives it, asked first after a cut (a restart, a dropped line), so an upload Drive
//! finished isn't sent again nor made a second file, and one part-way carries on from what Drive has.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use edit_core::{DriveFile, Project};
use futures_util::StreamExt;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};

use crate::files::now_ms;
use crate::App;

/// "Subtitles" (My Drive / [03] Media / Repack / Subtitles): subtitled videos.
const SUBTITLES_FOLDER: &str = "12q4jbYhXI53BYZtTwOxzFEOJV2d1wJTk";
/// "Render": every other edit.
const RENDER_FOLDER: &str = "15Fp5Zq_RKwYRohpE5t_uEho8T2Q1RwwL";
const API: &str = "https://www.googleapis.com/drive/v3";
const UPLOAD: &str = "https://www.googleapis.com/upload/drive/v3/files";
/// A link checked this recently isn't checked again.
const CHECKED_FOR_MS: u64 = 5 * 60 * 1000;
/// An upload that moves nothing for this long is stopped and tried again.
const STALL: Duration = Duration::from_secs(300);
const UPLOADS_FILE: &str = "drive-uploads.json";

/// Uploads running (the newest one's number by project, so an older one ending late doesn't replace its link), and
/// when each file was last found on Drive.
#[derive(Default)]
pub struct Drive {
    // Order project-row ownership changes and late progress callbacks.
    journal: Mutex<()>,
    uploads: Mutex<HashMap<String, u64>>,
    next: Mutex<u64>,
    checked_at: Mutex<HashMap<String, u64>>,
    uploaded: Mutex<Option<HashMap<String, String>>>,
}

static DRIVE: std::sync::LazyLock<Drive> = std::sync::LazyLock::new(Drive::default);

/// Whether any upload is running (an update waits for it), or project `id`'s.
pub fn uploading(id: Option<&str>) -> bool {
    let uploads = DRIVE.uploads.lock();
    match id {
        Some(id) => uploads.contains_key(id),
        None => !uploads.is_empty(),
    }
}

/// Where a project's exports go: subtitled videos to Subtitles, the rest to Render.
pub fn folder(subtitled: bool) -> &'static str {
    if subtitled {
        SUBTITLES_FOLDER
    } else {
        RENDER_FOLDER
    }
}

/// Where a Drive file opens.
pub fn view_url(file_id: &str) -> String {
    format!("https://drive.google.com/file/d/{file_id}/view")
}

/// A Drive folder's id from a link (`drive.google.com/drive/folders/<id>`) or given bare.
pub fn folder_id(text: &str) -> Option<String> {
    let trimmed = text.trim();
    fn valid(byte: u8) -> bool {
        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
    }
    if let Some(id) = trimmed
        .match_indices("/folders/")
        .find_map(|(start, marker)| {
            let tail = trimmed.get(start + marker.len()..)?;
            let len = tail.bytes().take(200).take_while(|b| valid(*b)).count();
            (len >= 10).then(|| tail.get(..len)).flatten()
        })
    {
        return Some(id.to_owned());
    }
    ((10..=200).contains(&trimmed.len()) && trimmed.bytes().all(valid)).then(|| trimmed.to_owned())
}

fn uploaded_key(project: &str, folder: &str, name: &str) -> String {
    format!("{project}\n{folder}\n{name}")
}

fn uploaded_read(home: &Path) -> HashMap<String, String> {
    std::fs::read(home.join(UPLOADS_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Map<String, Value>>(&bytes).ok())
        .map(|map| {
            map.into_iter()
                .filter_map(|(key, value)| value.as_str().map(|id| (key, id.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

/// The Drive file a custom-folder upload replaces, if this Edit made one there before.
pub fn replace_id(home: &Path, project: &str, folder: &str, name: &str) -> Option<String> {
    let mut kept = DRIVE.uploaded.lock();
    kept.get_or_insert_with(|| uploaded_read(home))
        .get(&uploaded_key(project, folder, name))
        .cloned()
}

/// Notes the file a custom-folder upload made, for a later `--replace`.
pub fn note_uploaded(home: &Path, project: &str, folder: &str, name: &str, file_id: &str) {
    let mut kept = DRIVE.uploaded.lock();
    let map = kept.get_or_insert_with(|| uploaded_read(home));
    map.insert(uploaded_key(project, folder, name), file_id.to_owned());
    let text = json!(map).to_string();
    let _ = crate::files::write_atomic(&home.join(UPLOADS_FILE), text.as_bytes());
}

/// The file's name on Drive: the project's, without a " (subtitles)" ending.
pub fn upload_name(project: &str, ext: &str) -> String {
    let mut name = project.trim().to_owned();
    for ending in ["(subtitles)", "(Subtitles)"] {
        if let Some(cut) = name.strip_suffix(ending) {
            name = cut.trim_end().to_owned();
            break;
        }
    }
    format!("{}.{ext}", if name.is_empty() { "Edit" } else { &name })
}

pub fn mime(path: &Path) -> &'static str {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("mov") => "video/quicktime",
        _ => "video/mp4",
    }
}

use crate::google::{signed, through};

fn drive_error(code: u16, body: &str) -> String {
    let message = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("error")?
                .get("message")?
                .as_str()
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "request failed".to_owned());
    match code {
        401 | 403 => format!("Google Drive refused the upload ({code}): {message}"),
        404 => "Google Drive can't find the Subtitles folder.".to_owned(),
        0 => format!("Google Drive didn't answer: {message}"),
        429 | 500..=599 => format!("Google Drive is busy ({code}): {message}"),
        _ => format!("Google Drive answered {code}: {message}"),
    }
}

/// The upload session's address, only ever Google's upload address or the gateway's way to it.
fn location(app: &App, headers: &reqwest::header::HeaderMap) -> Option<String> {
    let url = headers
        .get(reqwest::header::LOCATION)?
        .to_str()
        .ok()?
        .trim()
        .to_owned();
    session_address(app, &url).then_some(url)
}

// Persisted rows can outlive an account or relay change. Validate them
// exactly as a new Location header before sending any file bytes.
use crate::google::session_address;

/// How many bytes Drive has, from a 308's `Range: bytes=0-<last>` (none: nothing yet).
pub fn received(range: Option<&str>) -> u64 {
    range
        .and_then(|range| range.trim().split_once('='))
        .filter(|(unit, _)| unit.eq_ignore_ascii_case("bytes"))
        .and_then(|(_, bytes)| bytes.strip_prefix("0-"))
        .filter(|last| last.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|last| last.parse::<u64>().ok())
        .and_then(|last| last.checked_add(1))
        .unwrap_or(0)
}

/// A resumable upload session, kept with its job so a restart carries it on: for this file as it was.
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub uri: String,
    pub size: u64,
    pub mtime_ms: u64,
    pub replacing: Option<String>,
}

impl Session {
    fn json(&self) -> Value {
        json!({ "uri": self.uri, "size": self.size, "mtime_ms": self.mtime_ms, "replacing": self.replacing })
    }

    fn of(value: Option<&Value>) -> Option<Self> {
        let value = value?;
        Some(Self {
            uri: value.get("uri")?.as_str()?.to_owned(),
            size: value.get("size")?.as_u64()?,
            // Bun's fs.statSync.mtimeMs includes fractional milliseconds.
            mtime_ms: value
                .get("mtime_ms")?
                .as_f64()
                .filter(|ms| *ms >= 0. && ms.is_finite())? as u64,
            replacing: value
                .get("replacing")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
    }
}

/// Where an upload's session is kept: the one a restart cut short, and how a new one is noted.
pub type Keep = Arc<dyn Fn(Option<&Session>) + Send + Sync>;
pub type Progress = Arc<dyn Fn(f64) + Send + Sync>;

/// What a kept session says: done (Drive's answer), part-way from a byte, or gone.
enum Asked {
    Done(u16, String),
    From(u64),
    Gone,
}

async fn ask(app: &App, uri: &str, size: u64) -> Result<Asked, String> {
    let answer = app
        .google
        .http()
        .put(uri)
        .header(reqwest::header::CONTENT_RANGE, format!("bytes */{size}"))
        .header(reqwest::header::CONTENT_LENGTH, "0")
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(|error| drive_error(0, &crate::service::words(&error)))?;
    let code = answer.status().as_u16();
    let range = answer
        .headers()
        .get(reqwest::header::RANGE)
        .and_then(|range| range.to_str().ok())
        .map(str::to_owned);
    let body = answer.text().await.unwrap_or_default();
    Ok(match code {
        200 | 201 => Asked::Done(code, body),
        308 => Asked::From(received(range.as_deref())),
        429 | 500..=599 => return Err(drive_error(code, &body)),
        _ => Asked::Gone,
    })
}

/// Drive's resumable upload of `path` as `name` into `into` (or new contents of `replacing`, keeping its link; a new
/// file when that one is gone), then a link anyone can view. The session is kept (`keep`) as soon as Drive gives it.
#[allow(clippy::too_many_arguments)]
pub async fn upload(
    app: &App,
    path: &Path,
    name: &str,
    into: &str,
    replacing: Option<String>,
    progress: Option<Progress>,
    keep: Option<(Option<Session>, Keep)>,
) -> Result<DriveFile, String> {
    crate::drives::require(path).await?;
    let meta = tokio::fs::metadata(path)
        .await
        .map_err(|error| format!("can't read {}: {error}", path.display()))?;
    if !meta.is_file() || meta.len() == 0 {
        return Err("the Drive export is empty or not a file".into());
    }
    let size = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |at| at.as_millis() as u64);
    let kind = mime(path);
    let (saved, save) = match keep {
        Some((saved, save)) => (saved, Some(save)),
        None => (None, None),
    };
    let save = |session: Option<&Session>| {
        if let Some(save) = &save {
            save(session);
        }
    };
    let mut replaced = replacing.is_some();
    let mut current = saved.filter(|saved| {
        saved.size == size
            && saved.mtime_ms == mtime
            && (saved.replacing.is_none() || saved.replacing == replacing)
            && session_address(app, &saved.uri)
    });
    let mut tries = 0;
    let (code, body) = loop {
        tries += 1;
        let attempt: Result<(u16, String), String> = async {
            let mut from = 0;
            let mut address = None;
            if let Some(session) = &current {
                match ask(app, &session.uri, size).await? {
                    Asked::Done(code, body) => {
                        replaced = session.replacing.is_some();
                        return Ok((code, body));
                    }
                    Asked::From(at) if at < size => {
                        replaced = session.replacing.is_some();
                        address = Some(session.uri.clone());
                        from = at;
                    }
                    _ => {
                        current = None;
                        save(None);
                    }
                }
            }
            let address = match address {
                Some(address) => address,
                None => {
                    let (mut code, mut answer) = start_session(
                        app,
                        name,
                        into,
                        size,
                        kind,
                        if replaced { replacing.as_deref() } else { None },
                    )
                    .await?;
                    if replaced && code == 404 {
                        // Deleted on Drive since: a new file, and a new link.
                        (code, answer) = start_session(app, name, into, size, kind, None).await?;
                        replaced = false;
                    }
                    if code != 200 {
                        return Err(format!("fatal:{}", drive_error(code, &answer.1)));
                    }
                    let Some(address) = answer.0 else {
                        return Err("fatal:Google Drive didn't start the upload".to_owned());
                    };
                    let session = Session {
                        uri: address.clone(),
                        size,
                        mtime_ms: mtime,
                        replacing: if replaced { replacing.clone() } else { None },
                    };
                    save(Some(&session));
                    current = Some(session);
                    address
                }
            };
            if from > 0 {
                crate::diag::info(
                    "drive",
                    &format!("uploading {name}: carrying on from {from} of {size} bytes"),
                );
            }
            let current_file = tokio::fs::metadata(path).await.map_err(|e| e.to_string())?;
            if current_file.len() != size || current_file.modified().ok() != meta.modified().ok() {
                return Err("fatal:the export changed while sending it to Drive".into());
            }
            put(app, &address, path, kind, size, from, progress.clone()).await
        }
        .await;
        match attempt {
            Err(fatal) if fatal.starts_with("fatal:") => {
                return Err(fatal.trim_start_matches("fatal:").to_owned());
            }
            Ok((code, body))
                if !(code == 429 || code >= 500 || code == 0 || code == 308) || tries >= 3 =>
            {
                break (code, body);
            }
            Err(error) if tries >= 3 => return Err(error),
            Ok((code, body)) => {
                crate::diag::warn(
                    "drive",
                    &format!(
                        "uploading {name}, try {tries}: {}; trying again",
                        drive_error(code, &body)
                    ),
                );
            }
            Err(error) => crate::diag::warn(
                "drive",
                &format!("uploading {name}, try {tries}: {error}; trying again"),
            ),
        }
        tokio::time::sleep(Duration::from_millis(if cfg!(test) {
            10
        } else {
            2000 * tries
        }))
        .await;
    };
    if !(200..300).contains(&code) {
        return Err(drive_error(code, &body));
    }
    let Some(file_id) = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|value| value.get("id")?.as_str().map(str::to_owned))
    else {
        return Err("Google Drive didn't say what the uploaded file is".to_owned());
    };
    // A replaced file's link was shared when it was first uploaded.
    if !replaced {
        if let Err(error) = share(app, &file_id).await {
            crate::diag::warn(
                "drive",
                &format!("sharing {name} ({file_id}) by link: {error}"),
            );
        }
    }
    Ok(DriveFile {
        url: view_url(&file_id),
        file_id,
        name: name.to_owned(),
        uploaded_ms: now_ms(),
    })
}

/// Starts a session: its status, and the session's address (or Drive's answer).
async fn start_session(
    app: &App,
    name: &str,
    into: &str,
    size: u64,
    kind: &str,
    replace: Option<&str>,
) -> Result<(u16, (Option<String>, String)), String> {
    let (url, method, metadata) = match replace {
        Some(id) => (
            format!(
                "{UPLOAD}/{}?uploadType=resumable&supportsAllDrives=true&fields=id",
                crate::library::encode(id)
            ),
            reqwest::Method::PATCH,
            json!({ "name": name }),
        ),
        None => (
            format!("{UPLOAD}?uploadType=resumable&supportsAllDrives=true&fields=id"),
            reqwest::Method::POST,
            json!({ "name": name, "parents": [into] }),
        ),
    };
    let answer = app
        .google
        .http()
        .request(method, through(app, &url))
        .headers(signed(app).await?)
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/json; charset=UTF-8",
        )
        .header("X-Upload-Content-Type", kind)
        .header("X-Upload-Content-Length", size.to_string())
        .body(metadata.to_string())
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(|error| drive_error(0, &crate::service::words(&error)))?;
    let code = answer.status().as_u16();
    let address = location(app, answer.headers());
    let body = answer.text().await.unwrap_or_default();
    Ok((code, (address, body)))
}

/// PUTs the file to the session from byte `from` on, saying how far it is as it goes. Its status and body.
async fn put(
    app: &App,
    session: &str,
    path: &Path,
    kind: &str,
    size: u64,
    from: u64,
    progress: Option<Progress>,
) -> Result<(u16, String), String> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|error| format!("can't read {}: {error}", path.display()))?;
    file.seek(std::io::SeekFrom::Start(from))
        .await
        .map_err(|error| error.to_string())?;
    let sent = Arc::new(std::sync::atomic::AtomicU64::new(from));
    let counted = Arc::clone(&sent);
    let last = Arc::new(Mutex::new(-1.0_f64));
    let stream = futures_util::stream::unfold(file, |mut file| async move {
        let mut piece = vec![0u8; 1 << 20];
        match file.read(&mut piece).await {
            Ok(0) => None,
            Ok(read) => {
                piece.truncate(read);
                Some((Ok::<_, std::io::Error>(piece), file))
            }
            Err(error) => Some((Err(error), file)),
        }
    })
    .map(move |piece| {
        if let Ok(piece) = &piece {
            let now = counted.fetch_add(piece.len() as u64, std::sync::atomic::Ordering::AcqRel)
                + piece.len() as u64;
            if let (Some(progress), true) = (&progress, size > 0) {
                let share = now as f64 / size as f64;
                let mut last = last.lock();
                if share - *last >= 0.01 || (share >= 1.0 && *last < 1.0) {
                    *last = share;
                    progress(share);
                }
            }
        }
        piece
    });
    let mut request = app
        .google
        .http()
        .put(session)
        .header(reqwest::header::CONTENT_TYPE, kind)
        .header(
            reqwest::header::CONTENT_LENGTH,
            (size - from.min(size)).to_string(),
        );
    if from > 0 {
        request = request.header(
            reqwest::header::CONTENT_RANGE,
            format!("bytes {from}-{}/{size}", size.saturating_sub(1)),
        );
    }
    // The upload body may be polled again after EOF, when an unfused unfold would panic.
    let sending = request
        .body(reqwest::Body::wrap_stream(stream.fuse()))
        .send();
    // Nothing moving for five minutes is stopped as too slow (a passing failure, carried on from what Drive has).
    let watch = async {
        let mut seen = sent.load(std::sync::atomic::Ordering::Acquire);
        loop {
            tokio::time::sleep(STALL).await;
            let now = sent.load(std::sync::atomic::Ordering::Acquire);
            if now == seen {
                return;
            }
            seen = now;
        }
    };
    let answer = tokio::select! {
        answer = sending => answer.map_err(|error| format!("couldn't upload to Google Drive: {}", crate::service::words(&error)))?,
        () = watch => return Err("couldn't upload to Google Drive: nothing moved for five minutes".to_owned()),
    };
    let code = answer.status().as_u16();
    let body = answer.text().await.unwrap_or_default();
    Ok((code, body))
}

/// Lets anyone with the link view the file.
async fn share(app: &App, file_id: &str) -> Result<(), String> {
    let url = format!(
        "{API}/files/{}/permissions?supportsAllDrives=true",
        crate::library::encode(file_id)
    );
    let answer = app
        .google
        .http()
        .post(through(app, &url))
        .headers(signed(app).await?)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(r#"{"type":"anyone","role":"reader"}"#)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|error| crate::service::words(&error))?;
    let code = answer.status().as_u16();
    if code != 200 {
        return Err(drive_error(code, &answer.text().await.unwrap_or_default()));
    }
    Ok(())
}

/// Uploads `path` (an export of `project`) in the background, said as `{type: "drive", id, state, name, progress,
/// url | error}` events; on success the project links to it. Started from an export's thread or a request.
pub fn start(app: &Arc<App>, project: &Project, path: &str) {
    let handle = tokio::runtime::Handle::try_current()
        .ok()
        .or_else(|| app.effects.runtime());
    let Some(handle) = handle else {
        crate::diag::warn(
            "drive",
            &format!("{path}: no runtime to upload it to Drive on"),
        );
        return;
    };
    let id = project.id.clone();
    let ext = Path::new(path).extension().map_or_else(
        || "mp4".to_owned(),
        |ext| ext.to_string_lossy().to_lowercase(),
    );
    let name = upload_name(&project.name, &ext);
    let replacing = project.drive.as_ref().map(|file| file.file_id.clone());
    let into = folder(crate::exports::subtitle_video(project)).to_owned();
    let _begin = DRIVE.journal.lock();
    let number = {
        let mut next = DRIVE.next.lock();
        *next += 1;
        *next
    };
    let key = crate::jobs::key_of("drive", &id, "");
    let saved = app
        .jobs
        .get(&key)
        .filter(|job| job.args.get("path").and_then(Value::as_str) == Some(path))
        .and_then(|job| Session::of(job.args.get("session")));
    let mut args = Map::new();
    args.insert("path".to_owned(), json!(path));
    if let Some(saved) = &saved {
        args.insert("session".to_owned(), saved.json());
    }
    app.jobs.begin("drive", &id, args, "", None);
    DRIVE.uploads.lock().insert(id.clone(), number);
    let (app, path) = (Arc::clone(app), path.to_owned());
    handle.spawn(async move {
        let emit = |state: &str, extra: Value| {
            let mut event = json!({ "type": "drive", "id": id, "state": state, "name": name });
            if let (Some(event), Some(extra)) = (event.as_object_mut(), extra.as_object()) {
                event.extend(extra.clone());
            }
            app.store.events.emit_value(&event);
        };
        emit("uploading", json!({ "progress": 0.0 }));
        let (weak, beat_key) = (Arc::downgrade(&app), key.clone());
        let told = {
            let (id, name) = (id.clone(), name.clone());
            let weak = weak.clone();
            let beat_key = beat_key.clone();
            Arc::new(move |share: f64| {
                if let Some(app) = weak.upgrade() {
                    if DRIVE.uploads.lock().get(&id)!=Some(&number){return;}
                    app.jobs.beat(&beat_key);
                    app.store.events.emit_value(&json!({ "type": "drive", "id": id, "state": "uploading", "name": name, "progress": share }));
                }
            }) as Progress
        };
        let project_id=id.clone();
        let keep: Keep = Arc::new(move |session: Option<&Session>| {
            let _patch=DRIVE.journal.lock();
            if DRIVE.uploads.lock().get(&project_id)!=Some(&number){return;}
            if let Some(app) = weak.upgrade() {
                app.jobs.patch(&beat_key, {
                    let mut args = Map::new();
                    args.insert("session".to_owned(), session.map_or(Value::Null, Session::json));
                    args
                });
            }
        });
        let done = upload(&app, Path::new(&path), &name, &into, replacing, Some(told), Some((saved, keep))).await;
        let _finish=DRIVE.journal.lock();
        // The same project has one journal row across retries and re-exports.
        // A late completion must not clear a replacement's session or job.
        {
            let mut uploads=DRIVE.uploads.lock();
            if uploads.get(&id)!=Some(&number) {return;}
            uploads.remove(&id);
        }
        match done {
            Ok(file) => {
                {
                    let made = file.clone();
                    let saved = app.store.update(&id, "drive", move |project| {
                        project.drive = Some(made);
                        Ok(())
                    });
                    if let Err(error) = saved {
                        crate::diag::warn("drive", &format!("linking {id} to its Drive file: {error}"));
                        // Keep the completed session. A retry asks Drive for its
                        // existing id, never resends the file just to link it.
                        let retry=app.jobs.wait(&key,&crate::failure::Failure::new(error),None);
                        emit("waiting",json!({"retry_at":retry}));
                        return;
                    }
                }
                crate::diag::info("drive", &format!("uploaded {path} to Drive"));
                DRIVE.checked_at.lock().insert(file.file_id.clone(), now_ms());
                emit("done", json!({ "progress": 1.0, "url": file.url }));
                app.jobs.end(&key);
            }
            Err(error) => {
                let failure = crate::failure::Failure::new(error.clone());
                let waits = crate::failure::surely(&failure).is_some_and(crate::failure::waits_by_itself);
                if waits {
                    let at = app.jobs.wait(&key, &failure, None);
                    emit("waiting", json!({ "retry_at": at }));
                    return;
                }
                emit("failed", json!({ "error": error }));
                app.jobs.end(&key);
            }
        }
    });
}

/// Resume only the listed export: a path from the old journal alone
/// must not authorize uploading a different file that replaced it.
pub fn resumers(app: &Arc<App>) -> crate::jobs::Resumers {
    use crate::jobs::{Job, Resume, Resumers};
    let weak = Arc::downgrade(app);
    let mut out = Resumers::new();
    out.insert(
        "drive".to_owned(),
        Arc::new(move |job: Job| {
            let app = weak.upgrade();
            Box::pin(async move {
                let app = app.ok_or_else(|| Resume::Gone("Edit is stopping".into()))?;
                let path = job
                    .args
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| Resume::Gone("the Drive job has no path".into()))?;
                if uploading(Some(&job.project)) {
                    return Ok(());
                }
                crate::drives::require(Path::new(path))
                    .await
                    .map_err(Resume::from)?;
                let live = app
                    .store
                    .get(&job.project)
                    .ok_or_else(|| Resume::Gone("the project is gone".into()))?;
                let meta = tokio::fs::symlink_metadata(path)
                    .await
                    .map_err(|e| Resume::from(e.to_string()))?;
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok());
                let modified_ms = modified.map(|at| at.as_millis() as u64);
                let restored_stamp = modified
                    .filter(|_| {
                        crate::cache_cleanup::is_language_render(app.store.home(), Path::new(path))
                    })
                    .map(|at| at.as_nanos().to_string());
                if !meta.is_file()
                    || meta.len() == 0
                    || !app.exports.list(app.store.home(), &job.project).iter().any(
                        |(record, _)| {
                            record.path == path
                                && record.bytes == Some(meta.len())
                                && (modified_ms.is_some_and(|at| {
                                    at <= record.finished_ms.saturating_add(60_000)
                                }) || restored_stamp.as_deref().is_some_and(|stamp| {
                                    record.rest.get("archiveModifiedNs").and_then(Value::as_str)
                                        == Some(stamp)
                                }))
                        },
                    )
                    || Session::of(job.args.get("session"))
                        .is_some_and(|s| s.size != meta.len() || Some(s.mtime_ms) != modified_ms)
                {
                    return Err(Resume::Gone("the export was replaced or removed".into()));
                }
                start(&app, &live.project, path);
                Ok(())
            })
        }),
    );
    out
}

/// Whether the file is still on Drive (not deleted or trashed). An error: it couldn't be told.
pub fn answer_exists(code: u16, body: &str) -> Result<bool, String> {
    match code {
        404 => Ok(false),
        200 => Ok(!serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|value| value.get("trashed").and_then(Value::as_bool))
            .unwrap_or(false)),
        _ => Err(drive_error(code, body)),
    }
}

async fn exists(app: &App, file_id: &str) -> Result<bool, String> {
    let url = format!(
        "{API}/files/{}?fields=trashed&supportsAllDrives=true",
        crate::library::encode(file_id)
    );
    let answer = app
        .google
        .http()
        .get(through(app, &url))
        .headers(signed(app).await?)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|error| crate::service::words(&error))?;
    let code = answer.status().as_u16();
    answer_exists(code, &answer.text().await.unwrap_or_default())
}

/// The project's Drive link, after checking (at most every few minutes) that the file is still there; a link to a
/// deleted or trashed file is cleared.
pub async fn checked(app: &App, id: &str) -> Result<Option<DriveFile>, String> {
    let Some(live) = app.store.get(id) else {
        return Err("no such project".to_owned());
    };
    let Some(file) = live.project.drive.clone() else {
        return Ok(None);
    };
    let at = DRIVE.checked_at.lock().get(&file.file_id).copied();
    if at.is_some_and(|at| now_ms().saturating_sub(at) < CHECKED_FOR_MS) {
        return Ok(Some(file));
    }
    match exists(app, &file.file_id).await {
        Err(error) => {
            crate::diag::warn(
                "drive",
                &format!("checking {} ({id}) on Drive: {error}", file.name),
            );
            Ok(Some(file))
        }
        Ok(true) => {
            DRIVE
                .checked_at
                .lock()
                .insert(file.file_id.clone(), now_ms());
            Ok(Some(file))
        }
        Ok(false) => {
            crate::diag::info(
                "drive",
                &format!("{} is gone from Drive; unlinking it from {id}", file.name),
            );
            let gone = file.file_id.clone();
            app.store
                .update(id, "drive", move |project| {
                    if project
                        .drive
                        .as_ref()
                        .is_some_and(|one| one.file_id == gone)
                    {
                        project.drive = None;
                    }
                    Ok(())
                })
                .map_err(|error| error.to_string())?;
            Ok(None)
        }
    }
}

/// Forgets what was checked and what's uploading (tests).
pub fn forget() {
    DRIVE.checked_at.lock().clear();
    DRIVE.uploads.lock().clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bun_session_retains_submillisecond_metadata_at_file_precision() {
        let raw = json!({"uri":"https://www.googleapis.com/upload/drive/v3/files?upload_id=old","size":42,"mtime_ms":1234.987,"replacing":null});
        assert_eq!(Session::of(Some(&raw)).unwrap().mtime_ms, 1234);
    }

    #[test]
    fn names_and_folders_read_as_drive_ts_reads_them() {
        assert_eq!(upload_name("Judge (subtitles)", "mp4"), "Judge.mp4");
        assert_eq!(upload_name("  ", "mov"), "Edit.mov");
        assert_eq!(
            folder_id("https://drive.google.com/drive/folders/1AbCdEfGhIjK?usp=sharing").as_deref(),
            Some("1AbCdEfGhIjK")
        );
        assert_eq!(folder_id("1AbCdEfGhIjK").as_deref(), Some("1AbCdEfGhIjK"));
        assert_eq!(folder_id("not a folder"), None);
        assert_eq!(received(Some("bytes=0-1023")), 1024);
        assert_eq!(folder_id("漢字漢字漢字漢字漢字"), None);
        assert_eq!(received(Some(" ByTeS=0-4294967296 ")), 4_294_967_297);
        for invalid in ["bytes=0- 1", "bytes=0-+22", "bytes=0-18446744073709551615"] {
            assert_eq!(received(Some(invalid)), 0);
        }
        assert_eq!(received(None), 0);
        assert_eq!(answer_exists(200, r#"{"trashed":true}"#), Ok(false));
        assert_eq!(answer_exists(404, ""), Ok(false));
    }
}
