//! Footage from a Google Drive link (drive_import.ts): a folder the team shares ("the video and its Doc"), or one
//! file. The folder's videos come down to this computer (each resuming from what it kept) and are imported as local
//! files; docs, notes and pictures in the folder are left alone.
//!
//! A job from the start (kind `footage`, one per project and link), so a restart carries it on by itself: its
//! downloads resume, and footage already added isn't placed twice. Trouble that passes (a dropped line, Drive busy)
//! leaves it waiting, tried again by itself; only the person's (not shared, deleted) ends it.
//!
//! Each file's media keeps where it came from (`origin`: `drive:<file id>`), so footage the cloud has cleared can be
//! fetched again.
//!
//! Dec 18. The port lost public Drive downloads when the signed-in API could not see a shared file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub(crate) mod ranged;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::import::Imported;
use crate::jobs::{self, Job, Resume, Resumers};
use crate::App;

const API: &str = "https://www.googleapis.com/drive/v3";
/// How long one file's download may take.
const DOWNLOAD_MOST: Duration = Duration::from_secs(6 * 60 * 60);

/// Imports going now, by job key: the same link pasted again waits for the one going.
static GOING: std::sync::LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    std::sync::LazyLock::new(Mutex::default);

/// The folder id in a Drive folder link (`/drive/folders/ID`, `/drive/u/0/folders/ID`).
pub fn folder_id(url: &str) -> Option<String> {
    if !url.contains("drive.google.com") {
        return None;
    }
    regex::Regex::new(r"/folders/([A-Za-z0-9_-]{10,})")
        .ok()?
        .captures(url)?
        .get(1)
        .map(|found| found.as_str().to_owned())
}

/// A file's id in a Drive file link (`/file/d/ID`, `?id=ID`).
pub fn file_id(url: &str) -> Option<String> {
    if !url.contains("drive.google.com") && !url.contains("drive.usercontent.google.com") {
        return None;
    }
    let id_chars = |text: &str| -> String {
        text.chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect()
    };
    let id = match url.find("/file/d/") {
        Some(at) => id_chars(url.get(at + "/file/d/".len()..).unwrap_or_default()),
        None => {
            let query = url.split_once('?')?.1;
            let value = query.split('&').find_map(|pair| pair.strip_prefix("id="))?;
            id_chars(value)
        }
    };
    (id.len() > 10).then_some(id)
}

/// The import's job part: one per project and link.
fn part(url: &str) -> String {
    let hex = crate::tunnel::hex(&Sha256::digest(url.trim().as_bytes()));
    hex.get(..16).unwrap_or_default().to_owned()
}

pub fn import_key(id: &str, url: &str) -> String {
    jobs::key_of("footage", id, &part(url))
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
        403 if message.contains("download quota") || message.contains("downloadQuota") => {
            format!("Google Drive's download limit is used up for this file (403): {message}")
        }
        401 | 403 => format!("Google Drive refused it ({code}): {message}. Is it shared with you?"),
        404 => "Google Drive can't find that file or folder: is it shared with you?".to_owned(),
        429 | 500..=599 => format!("Google Drive is busy ({code}): {message}"),
        _ => format!("Google Drive answered {code}: {message}"),
    }
}

/// One file of a folder: its id, name and bytes when Drive says.
#[derive(Clone, Debug, PartialEq)]
pub struct Listed {
    pub id: String,
    pub name: String,
    pub size: Option<u64>,
}

/// What's looked for in a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Want {
    /// Its own videos, not those of the folders in it (a link pasted into an edit).
    Videos,
    /// A case's PDFs, in it and every folder under it.
    Pdfs,
    /// A case's videos and sound, likewise.
    Recordings,
    /// Everything of a case, likewise: its photos, spreadsheets and documents too (case_files.rs).
    Everything,
}

impl Want {
    fn whole_case(self) -> bool {
        self != Want::Videos
    }

    /// Photos are left out by Drive itself: a case's evidence can be a thousand of them beside twenty videos.
    fn narrowed(self) -> &'static str {
        match self {
            Want::Pdfs | Want::Recordings => " and not mimeType contains 'image/'",
            Want::Videos | Want::Everything => "",
        }
    }
}

/// The most files of the wanted kind one case brings.
const MOST_FILES: usize = 1000;
/// The most of a case looked through for them, so a link to somebody's whole Drive ends.
const MOST_LOOKED_AT: usize = 20_000;
const MOST_FOLDERS: usize = 500;

/// A folder's videos, by name.
pub async fn videos_in(app: &App, folder: &str) -> Result<Vec<Listed>, String> {
    Ok(listed(collect_folder(app, folder, Want::Videos).await?))
}

pub(crate) async fn pdfs_in(app: &App, folder: &str) -> Result<Vec<Listed>, String> {
    Ok(listed(collect_folder(app, folder, Want::Pdfs).await?))
}

pub(crate) async fn recordings_in(app: &App, folder: &str) -> Result<Vec<Listed>, String> {
    Ok(listed(collect_folder(app, folder, Want::Recordings).await?))
}

/// Every file of a case, by the folder it's in.
pub(crate) async fn everything_in(app: &App, folder: &str) -> Result<Vec<Found>, String> {
    let mut found = collect_folder(app, folder, Want::Everything).await?;
    found.sort_by_cached_key(|one| (one.within.to_lowercase(), one.file.name.to_lowercase()));
    Ok(found)
}

/// A file found in a case: the folder it's in (`Photos/Arrest`, "" for the case's own), and what it is.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Found {
    pub file: Listed,
    pub within: String,
    pub kind: String,
}

fn listed(found: Vec<Found>) -> Vec<Listed> {
    found.into_iter().map(|one| one.file).collect()
}

async fn folder_entries(app: &App, folder: &str, want: Want) -> Result<Vec<Value>, String> {
    let mut files: Vec<Value> = Vec::new();
    let mut page = String::new();
    loop {
        let query = format!(
            "'{folder}' in parents and trashed = false{}",
            want.narrowed()
        );
        let mut url = format!(
            "{API}/files?q={}&pageSize=1000&supportsAllDrives=true&includeItemsFromAllDrives=true&fields=nextPageToken,files(id,name,mimeType,size,md5Checksum,shortcutDetails(targetId,targetMimeType))",
            crate::library::encode(&query)
        );
        if !page.is_empty() {
            url.push_str(&format!("&pageToken={}", crate::library::encode(&page)));
        }
        let answer = app
            .google
            .http()
            .get(through(app, &url))
            .headers(signed(app).await?)
            .timeout(Duration::from_secs(60))
            .send()
            .await
            .map_err(|error| {
                format!(
                    "Google Drive didn't answer: {}",
                    crate::service::words(&error)
                )
            })?;
        let code = answer.status().as_u16();
        let text = answer.text().await.unwrap_or_default();
        if code != 200 {
            return Err(drive_error(code, &text));
        }
        let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        files.extend(
            value
                .get("files")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        );
        match value.get("nextPageToken").and_then(Value::as_str) {
            Some(next) => page = next.to_owned(),
            None => break,
        }
    }
    Ok(files)
}

// Dec 18. The Rust port dropped nested case recordings, audio and Drive shortcuts.
// Dec 23. Only what's wanted counts towards a case being too big: one with 18 videos and 91 radio calls was refused
// for its 987 evidence photos.
async fn collect_folder(app: &App, folder: &str, want: Want) -> Result<Vec<Found>, String> {
    use std::collections::HashSet;
    let whole = want.whole_case();
    let mut pending = vec![(folder.to_owned(), String::new())];
    let mut folders = HashSet::new();
    let mut ids = HashSet::new();
    let mut copies = HashSet::new();
    let mut found: Vec<Found> = Vec::new();
    let mut count = 0;
    while let Some((folder, within)) = pending.pop() {
        if !folders.insert(folder.clone()) {
            continue;
        }
        if folders.len() > MOST_FOLDERS {
            return Err("That folder has more than 500 folders in it. Link the case's own.".into());
        }
        let files = folder_entries(app, &folder, want).await?;
        count += files.len();
        if whole && count > MOST_LOOKED_AT {
            return Err("That folder holds more than 20,000 files. Link the case's own.".into());
        }
        for file in files {
            let shortcut = at(&file, "shortcutDetails");
            let (id, kind) = if whole && at(shortcut, "targetId").is_string() {
                (at(shortcut, "targetId"), at(shortcut, "targetMimeType"))
            } else {
                (at(&file, "id"), at(&file, "mimeType"))
            };
            let Some(id) = id.as_str() else { continue };
            let kind = kind.as_str().unwrap_or_default();
            let name = at(&file, "name").as_str();
            if whole && kind == "application/vnd.google-apps.folder" {
                let name = name.unwrap_or("folder").trim();
                let path = if within.is_empty() {
                    name.to_owned()
                } else {
                    format!("{within}/{name}")
                };
                pending.push((id.to_owned(), path));
                continue;
            }
            let Some(name) = name else { continue };
            if !case_file(want, name, kind) {
                continue;
            }
            let size = at(&file, "size")
                .as_u64()
                .or_else(|| at(&file, "size").as_str()?.parse().ok())
                .filter(|size| *size > 0);
            if whole
                && (!ids.insert(id.to_owned())
                    || at(&file, "md5Checksum")
                        .as_str()
                        .is_some_and(|md5| !copies.insert((md5.to_owned(), size))))
            {
                continue;
            }
            found.push(Found {
                file: Listed {
                    id: id.to_owned(),
                    name: name.to_owned(),
                    size,
                },
                within: within.clone(),
                kind: kind.to_owned(),
            });
        }
        if matches!(want, Want::Pdfs | Want::Recordings) && found.len() > MOST_FILES {
            return Err(format!(
                "That folder holds more than 1,000 {}.",
                if want == Want::Pdfs {
                    "PDFs"
                } else {
                    "recordings"
                }
            ));
        }
    }
    if whole {
        found.sort_by_cached_key(|one| (one.file.name.to_lowercase(), one.file.id.clone()));
    } else {
        found.sort_by(|a, b| a.file.name.cmp(&b.file.name));
    }
    Ok(found)
}

fn case_file(want: Want, name: &str, kind: &str) -> bool {
    let extension = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    match want {
        Want::Videos => kind.starts_with("video/"),
        Want::Pdfs => kind == "application/pdf" || extension == "pdf",
        Want::Recordings => recording(&extension, kind),
        Want::Everything => true,
    }
}

/// Whether a case's file is one Edit imports as a recording.
pub(crate) fn recording(extension: &str, kind: &str) -> bool {
    kind.starts_with("video/")
        || kind.starts_with("audio/")
        || edit_engine::media::VIDEO_EXTENSIONS.contains(&extension)
        || edit_engine::media::AUDIO_EXTENSIONS.contains(&extension)
        || matches!(extension, "wmv" | "oga" | "wma" | "amr")
}

#[test]
fn case_files_include_audio_and_generic_drive_types() {
    assert!(case_file(
        Want::Recordings,
        "Call.WAV",
        "application/octet-stream"
    ));
    assert!(case_file(Want::Recordings, "Call", "audio/mpeg"));
    assert!(case_file(
        Want::Pdfs,
        "Report.PDF",
        "application/octet-stream"
    ));
    assert!(!case_file(Want::Videos, "Call.WAV", "audio/wav"));
}

#[tokio::test]
async fn case_folders_follow_shortcuts_without_listing_copies_or_cycles() {
    use axum::{extract::Query, routing::get, Json, Router};

    let home = tempfile::tempdir().unwrap();
    let app = App::open(&crate::Config::new(home.path())).unwrap();
    app.accounts.hold_token_for_tests("test-access");
    let route = Router::new().route(
        "/v1/google/www.googleapis.com/drive/v3/files",
        get(|Query(params): Query<HashMap<String, String>>| async move {
            let query = &params["q"];
            let page = if query.starts_with("'root'") {
                json!({"files": [
                    {"id":"first", "name":"Bodycam.mp4", "mimeType":"video/mp4", "size":"40", "md5Checksum":"same"},
                    {"id":"shortcut", "name":"Day 1", "shortcutDetails":{"targetId":"nested", "targetMimeType":"application/vnd.google-apps.folder"}},
                    {"id":"shortcut2", "name":"Call.WAV", "shortcutDetails":{"targetId":"call", "targetMimeType":"application/octet-stream"}}
                ]})
            } else if params.contains_key("pageToken") {
                json!({"files": [
                    {"id":"pdf", "name":"Report.PDF", "mimeType":"application/octet-stream"}
                ]})
            } else {
                assert!(query.starts_with("'nested'"), "{query}");
                json!({"nextPageToken":"next", "files": [
                    {"id":"copy", "name":"Duplicate.mp4", "mimeType":"video/mp4", "size":"40", "md5Checksum":"same"},
                    {"id":"call", "name":"Call.WAV", "mimeType":"audio/wav"},
                    {"id":"cycle", "name":"Root", "shortcutDetails":{"targetId":"root", "targetMimeType":"application/vnd.google-apps.folder"}}
                ]})
            };
            Json(page)
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    app.relay
        .set_url(&format!("http://{}", listener.local_addr().unwrap()));
    let server = tokio::spawn(async move { axum::serve(listener, route).await.unwrap() });
    let ids = |files: Vec<Listed>| files.into_iter().map(|file| file.id).collect::<Vec<_>>();
    assert_eq!(
        ids(recordings_in(&app, "root").await.unwrap()),
        ["first", "call"]
    );
    assert_eq!(ids(pdfs_in(&app, "root").await.unwrap()), ["pdf"]);
    assert_eq!(ids(videos_in(&app, "root").await.unwrap()), ["first"]);
    server.abort();
}

#[tokio::test]
async fn a_cases_photos_never_make_it_too_big() {
    use axum::{extract::Query, routing::get, Json, Router};

    let home = tempfile::tempdir().unwrap();
    let app = App::open(&crate::Config::new(home.path())).unwrap();
    app.accounts.hold_token_for_tests("test-access");
    let route = Router::new().route(
        "/v1/google/www.googleapis.com/drive/v3/files",
        get(|Query(params): Query<HashMap<String, String>>| async move {
            let query = &params["q"];
            let mut files = Vec::new();
            if query.starts_with("'case'") {
                files.push(json!({"id":"video", "name":"Bodycam.mp4", "mimeType":"video/mp4"}));
                files.push(json!({"id":"photos", "name":"Photos", "mimeType":"application/vnd.google-apps.folder"}));
                // Files Drive can't tell the kind of still come, and still don't count.
                files.extend((0..1500).map(|n| json!({"id":format!("raw{n}"), "name":format!("{n}.dat"), "mimeType":"application/octet-stream"})));
            } else if query.starts_with("'calls'") {
                files.extend((0..1001).map(|n| json!({"id":format!("call{n}"), "name":format!("{n}.wav"), "mimeType":"audio/wav"})));
            } else if !query.contains("not mimeType contains 'image/'") {
                files.extend((0..1200).map(|n| json!({"id":format!("photo{n}"), "name":format!("{n}.jpg"), "mimeType":"image/jpeg"})));
            }
            Json(json!({ "files": files }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    app.relay
        .set_url(&format!("http://{}", listener.local_addr().unwrap()));
    let server = tokio::spawn(async move { axum::serve(listener, route).await.unwrap() });
    let found = recordings_in(&app, "case").await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, "video");
    let all = everything_in(&app, "case").await.unwrap();
    assert_eq!(all.len(), 2701);
    assert_eq!(
        all.iter().filter(|one| one.within == "Photos").count(),
        1200
    );
    assert_eq!(
        recordings_in(&app, "calls").await.unwrap_err(),
        "That folder holds more than 1,000 recordings."
    );
    server.abort();
}

/// A file's name, as Drive has it (a file link names only its id).
pub(crate) async fn name_of(app: &App, id: &str) -> Result<String, String> {
    match signed_name(app, id).await {
        Ok(name) => Ok(name),
        Err(signed_error) => {
            let response = public_file(app, &public_url(id), Some("bytes=0-0"))
                .await
                .map_err(|_| signed_error)?;
            Ok(response
                .headers()
                .get(reqwest::header::CONTENT_DISPOSITION)
                .and_then(|value| value.to_str().ok())
                .and_then(crate::script::preview::disposition_name)
                .unwrap_or_else(|| id.to_owned()))
        }
    }
}

fn public_url(id: &str) -> String {
    format!(
        "{PUBLIC_DOWNLOAD}?id={}&export=download&confirm=t",
        crate::library::encode(id)
    )
}

const PUBLIC_DOWNLOAD: &str = "https://drive.usercontent.google.com/download";

fn confirm_link(page: &str) -> Option<String> {
    use crate::{research_web::decode, script::preview::attribute};
    let form = page.split("<form").skip(1).find(|part| {
        part.split_once('>')
            .is_some_and(|(tag, _)| attribute(tag, "id").as_deref() == Some("download-form"))
    })?;
    let (tag, body) = form.split_once('>')?;
    if decode(&attribute(tag, "action")?) != PUBLIC_DOWNLOAD {
        return None;
    }
    let mut url = reqwest::Url::parse(PUBLIC_DOWNLOAD).ok()?;
    for input in body.split("</form>").next()?.split("<input").skip(1) {
        let Some((tag, _)) = input.split_once('>') else {
            continue;
        };
        if attribute(tag, "type").as_deref() == Some("hidden") {
            if let Some(name) = attribute(tag, "name") {
                url.query_pairs_mut()
                    .append_pair(&name, &decode(&attribute(tag, "value").unwrap_or_default()));
            }
        }
    }
    Some(url.into())
}

async fn public_file(
    app: &App,
    url: &str,
    range: Option<&str>,
) -> Result<reqwest::Response, String> {
    use reqwest::header::{CONTENT_DISPOSITION, CONTENT_TYPE, RANGE};
    let mut url = url.to_owned();
    for attempt in 0..2 {
        let mut request = match app.google.public_mock(&url)? {
            Some(mock) => app.google.http().get(mock),
            None => app.relay.http().get(&url),
        }
        .timeout(DOWNLOAD_MOST);
        if let Some(range) = range {
            request = request.header(RANGE, range);
        }
        let mut response = tokio::time::timeout(Duration::from_secs(60), request.send())
            .await
            .map_err(|_| "Google Drive timed out".to_owned())?
            .map_err(|error| crate::service::words(&error))?;
        let status = response.status().as_u16();
        if !matches!(status, 200 | 206 | 416) {
            return Err(drive_error(status, ""));
        }
        let html = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|kind| kind.starts_with("text/html"));
        if status == 416 || !html || response.headers().contains_key(CONTENT_DISPOSITION) {
            return Ok(response);
        }
        if attempt == 1 {
            break;
        }
        let page = tokio::time::timeout(Duration::from_secs(30), async {
            let mut page = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
                if page.len() + chunk.len() > 5_000_000 {
                    return Err("Google Drive sent a page instead of the file.".to_owned());
                }
                page.extend_from_slice(&chunk);
            }
            Ok(page)
        })
        .await
        .map_err(|_| "Google Drive timed out".to_owned())??;
        let page = String::from_utf8_lossy(&page);
        if page.contains("Too many users") || page.contains("quota") {
            return Err("Google Drive's download limit is used up for this file (403)".into());
        }
        url = confirm_link(&page).ok_or("Google Drive sent a page instead of the file.")?;
    }
    Err("Google Drive sent a page instead of the file.".into())
}

#[test]
fn drive_confirmation_uses_only_googles_download_endpoint() {
    let page = r#"<form action="https://drive.usercontent.google.com/download" id="download-form"><input type="hidden" name="uuid" value="a&amp;b"></form>"#;
    assert_eq!(
        confirm_link(page).as_deref(),
        Some("https://drive.usercontent.google.com/download?uuid=a%26b")
    );
    assert!(confirm_link(&page.replace("drive.usercontent.google.com", "example.com")).is_none());
}

#[tokio::test]
async fn public_drive_uses_confirmation_for_name_and_download() {
    use axum::{
        extract::Query,
        http::{header, HeaderMap, StatusCode},
        response::IntoResponse,
        routing::get,
        Router,
    };

    let home = tempfile::tempdir().unwrap();
    let app = App::open(&crate::Config::new(home.path())).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    app.google.mock_public_at(&base);
    app.relay.set_url(&base);
    app.accounts.hold_token_for_tests("test-access");
    let route = Router::new()
        .route("/v1/google/www.googleapis.com/drive/v3/files/shared", get(|| async { StatusCode::NOT_FOUND }))
        .route("/drive.usercontent.google.com/download", get(
            |Query(query): Query<HashMap<String, String>>, headers: HeaderMap| async move {
                assert!(!headers.contains_key(header::AUTHORIZATION));
                if !query.contains_key("uuid") {
                    return ([(header::CONTENT_TYPE, "text/html")], r#"<form id="download-form" action="https://drive.usercontent.google.com/download"><input type="hidden" name="uuid" value="a&amp;b"></form>"#).into_response();
                }
                assert_eq!(query["uuid"], "a&b");
                let disposition = [(header::CONTENT_DISPOSITION, r#"attachment; filename="911.wav""#)];
                if headers.get(header::RANGE).is_some_and(|value| value == "bytes=0-0") {
                    (StatusCode::PARTIAL_CONTENT, disposition, "a").into_response()
                } else {
                    (StatusCode::OK, disposition, "audio").into_response()
                }
            },
        ));
    let server = tokio::spawn(async move { axum::serve(listener, route).await.unwrap() });
    let name = name_of(&app, "shared").await.unwrap();
    assert_eq!(name, "911.wav");
    let path = download(&app, home.path(), "shared", &name, "", None)
        .await
        .unwrap();
    assert_eq!(tokio::fs::read(path).await.unwrap(), b"audio");
    server.abort();
}

async fn signed_name(app: &App, id: &str) -> Result<String, String> {
    let url = format!(
        "{API}/files/{}?fields=name&supportsAllDrives=true",
        crate::library::encode(id)
    );
    let answer = app
        .google
        .http()
        .get(through(app, &url))
        .headers(signed(app).await?)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|error| {
            format!(
                "Google Drive didn't answer: {}",
                crate::service::words(&error)
            )
        })?;
    let code = answer.status().as_u16();
    let text = answer.text().await.unwrap_or_default();
    if code != 200 {
        return Err(drive_error(code, &text));
    }
    Ok(serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|value| value.get("name")?.as_str().map(str::to_owned))
        .unwrap_or_else(|| id.to_owned()))
}

/// A name safe as a file's (no folders, no leading dots).
fn safe(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | '\0' | ':') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.').to_owned();
    if cleaned.is_empty() {
        "footage.mp4".to_owned()
    } else {
        cleaned
    }
}

/// Count bytes already present, not a sparse range download's announced length.
pub(crate) fn missing(path: &Path, size: u64) -> u64 {
    let held = |path: &Path| -> u64 {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return 0;
        };
        if !meta.is_file() {
            return 0;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            meta.len().min(meta.blocks().saturating_mul(512))
        }
        #[cfg(not(unix))]
        {
            meta.len()
        }
    };
    size.saturating_sub(held(path).max(held(&crate::cloud::partial_path(path))))
}

/// Downloads Drive file `id` into `dir` as `name`, carrying on from a `.partial` it kept; its path.
pub(crate) async fn download(
    app: &App,
    dir: &Path,
    id: &str,
    name: &str,
    key: &str,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<PathBuf, String> {
    let dest = dir.join(safe(name));
    // A script and a cloud refetch can need the very same recording. Don't
    // open competing writers, including when the first caller is cancelled.
    static WRITERS: std::sync::LazyLock<
        Mutex<HashMap<PathBuf, std::sync::Weak<tokio::sync::Mutex<()>>>>,
    > = std::sync::LazyLock::new(Mutex::default);
    let lock = {
        let mut writers = WRITERS.lock();
        writers.retain(|_, w| w.strong_count() != 0);
        let lock = writers
            .get(&dest)
            .and_then(std::sync::Weak::upgrade)
            .unwrap_or_default();
        writers.insert(dest.clone(), Arc::downgrade(&lock));
        lock
    };
    let _writer = lock.lock().await;
    if stop.is_some_and(|s| s.load(std::sync::atomic::Ordering::Acquire)) {
        return Err("stopped".into());
    }
    let partial = crate::cloud::partial_path(&dest);
    let _pins = crate::file_pins::pin([dir]);
    if let Ok(meta) = tokio::fs::symlink_metadata(&dest).await {
        if !meta.is_file() {
            return Err("Drive destination is not a regular file".into());
        }
        if meta.len() > 0 && !ranged::unfinished(&dest).await {
            return Ok(dest);
        }
    }
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| e.to_string())?;
    if let Ok(meta) = tokio::fs::symlink_metadata(&partial).await {
        if !meta.is_file() {
            return Err("Drive partial is not a regular file".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.nlink() != 1 {
                return Err("Drive partial is shared with another file".into());
            }
        }
    }
    ranged::read(app, &partial, id, key, stop).await?;
    tokio::fs::rename(&partial, &dest)
        .await
        .map_err(|e| e.to_string())?;
    ranged::complete(&partial).await;
    ranged::complete(&dest).await;
    Ok(dest)
}

/// Imports the footage a Drive link names (a folder's videos, or one file) into project `id`, placed one after
/// another when `place`. Fails when the link is neither, or the folder has no video.
pub async fn import(
    app: &Arc<App>,
    id: &str,
    url: &str,
    place: bool,
    origin: &str,
) -> Result<Imported, String> {
    let key = import_key(id, url);
    let lock = Arc::clone(GOING.lock().entry(key.clone()).or_default());
    let _held = lock.lock().await;
    let mut args = Map::new();
    args.insert("url".to_owned(), json!(url));
    args.insert("place".to_owned(), json!(place));
    args.insert("origin".to_owned(), json!(origin));
    app.jobs
        .begin("footage", id, args, &part(url), Some("downloading"));
    let done = run(app, &key, id, url, place, origin, false).await;
    GOING.lock().remove(&key);
    done
}

async fn run(
    app: &Arc<App>,
    key: &str,
    id: &str,
    url: &str,
    place: bool,
    origin: &str,
    resumed: bool,
) -> Result<Imported, String> {
    let done = import_now(app, key, id, url, place, origin, resumed).await;
    if let Err(error) = &done {
        let failure = crate::failure::Failure::new(error.clone());
        let kind = crate::failure::kind_of(&failure);
        if crate::failure::waits_by_itself(kind) {
            app.jobs.wait(key, &failure, None);
        } else {
            app.jobs.end(key);
        }
    }
    done
}

async fn import_now(
    app: &Arc<App>,
    key: &str,
    id: &str,
    url: &str,
    place: bool,
    origin: &str,
    resumed: bool,
) -> Result<Imported, String> {
    let files = match (folder_id(url), file_id(url)) {
        (Some(folder), _) => videos_in(app, &folder).await?,
        (None, Some(file)) => {
            let name = name_of(app, &file).await?;
            vec![Listed {
                id: file,
                name,
                size: None,
            }]
        }
        (None, None) => return Err("that isn't a Google Drive folder or file link".to_owned()),
    };
    if files.is_empty() {
        return Err("there's no video in that Drive folder".to_owned());
    }
    let root = app.store.uploads_dir(id).join("drive");
    // The size scan and a possible foreground cleanup both do blocking disk I/O.
    let owner = Arc::clone(app);
    let (root, files) = tokio::task::spawn_blocking(move || {
        let coming = files
            .iter()
            .map(|one| {
                missing(
                    &root.join(&one.id).join(safe(&one.name)),
                    one.size.unwrap_or_default(),
                )
            })
            .fold(0u64, u64::saturating_add);
        let needed = coming.saturating_add(coming.div_ceil(4));
        crate::cache_cleanup::admit(&owner, &root, needed, "This import", "import it again")?;
        Ok::<_, String>((root, files))
    })
    .await
    .map_err(|e| e.to_string())??;
    let mut paths = Vec::new();
    let mut fetched = Vec::new();
    for one in &files {
        let path = download(app, &root.join(&one.id), &one.id, &one.name, key, None).await?;
        paths.push(path.to_string_lossy().into_owned());
        fetched.push((
            path.to_string_lossy().into_owned(),
            Some(format!("drive:{}", one.id)),
        ));
    }
    app.jobs.step(key, "importing", {
        let mut args = Map::new();
        args.insert("paths".to_owned(), json!(paths));
        args
    });
    // Carried on after a restart: what the cut import put on the timeline stays, and only the rest is placed.
    let live = app.store.get(id);
    let place_all = place
        && (!resumed
            || live
                .as_ref()
                .is_none_or(|live| live.project.clips.is_empty()));
    let (importing, from) = (Arc::clone(app), origin.to_owned());
    let imported = {
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || {
            crate::import::import_from(&importing, &id, &fetched, place_all, &from)
        })
        .await
        .map_err(|error| error.to_string())??
    };
    let mut imported = imported;
    if place && !place_all {
        let added = imported.added.clone();
        let placed = app.store.update(id, origin, move |project| {
            for media in &added {
                let there = project
                    .clips
                    .iter()
                    .any(|clip| clip.media_id() == Some(media.as_str()));
                if !there {
                    crate::import::place_at_end(project, media)?;
                }
            }
            Ok(())
        });
        imported.rev = placed?.0.rev;
    }
    crate::import::remember_added(app, id, &imported.added);
    app.jobs.end(key);
    Ok(imported)
}

/// A Drive import a restart cut short, carried on in the background from its downloads.
pub fn resumers(app: &Arc<App>) -> Resumers {
    let mut out: Resumers = HashMap::new();
    let weak = Arc::downgrade(app);
    out.insert(
        "footage".to_owned(),
        Arc::new(move |job: Job| {
            let weak = weak.clone();
            Box::pin(async move {
                let Some(app) = weak.upgrade() else {
                    return Err(Resume::Gone("Edit is stopping".to_owned()));
                };
                let Some(url) = job.args.get("url").and_then(Value::as_str).map(str::to_owned) else {
                    return Err(Resume::Gone("no link kept".to_owned()));
                };
                if app.store.get(&job.project).is_none() {
                    return Err(Resume::Gone("the project is gone".to_owned()));
                }
                let place = job.args.get("place") != Some(&Value::Bool(false));
                let origin = job.args.get("origin").and_then(Value::as_str).unwrap_or_default().to_owned();
                let (app, project, key) = (Arc::clone(&app), job.project.clone(), job.key.clone());
                tokio::spawn(async move {
                    if let Err(error) = run(&app, &key, &project, &url, place, &origin, true).await {
                        crate::diag::warn("drive", &format!("{project}: the Drive footage a restart cut off didn't come in: {error}"));
                    }
                });
                Ok(())
            })
        }),
    );
    out
}

/// A field of a Drive answer, or null when it's missing.
fn at<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(&Value::Null)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_partial_download_only_needs_its_unwritten_bytes() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("test.mp4");
        assert_eq!(missing(&path, 100), 100);
        std::fs::write(crate::cloud::partial_path(&path), [1u8; 60]).unwrap();
        assert_eq!(missing(&path, 100), 40);
        std::fs::write(&path, [1u8; 100]).unwrap();
        assert_eq!(missing(&path, 100), 0);
    }

    #[test]
    fn links_name_their_folder_or_file() {
        assert_eq!(
            folder_id("https://drive.google.com/drive/u/0/folders/1AbCdEfGhIjKlMn").as_deref(),
            Some("1AbCdEfGhIjKlMn")
        );
        assert_eq!(
            folder_id("https://example.com/folders/1AbCdEfGhIjKlMn"),
            None
        );
        assert_eq!(
            file_id("https://drive.google.com/file/d/1AbCdEfGhIjKlMn/view?usp=sharing").as_deref(),
            Some("1AbCdEfGhIjKlMn")
        );
        assert_eq!(
            file_id("https://drive.google.com/uc?export=download&id=1AbCdEfGhIjKlMn").as_deref(),
            Some("1AbCdEfGhIjKlMn")
        );
        assert_eq!(safe("../a/b.mp4"), "_a_b.mp4");
    }
}
