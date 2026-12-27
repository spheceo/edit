//! Pictures in Edit's chat (chat_pictures.ts, chat_attachments.ts `pictures`). An answer's Markdown pictures
//! (`![what](a file)`) are made addresses the page loads: a file a tool showed, an exported still, one the agent made,
//! kept in the project's own `chat-pictures` folder by its content (sha1, 16 hex) so it never changes, and put in the
//! team's cloud (`edit/chat-pictures/<project>/<name>`) so another computer's chat shows it too; one that can't be
//! placed is shown named (`unavailable:`). And the pictures a person attaches to a message, given to the model as
//! JPEGs this side of its size limit.

use crate::http::uri::component as encode_component;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use regex::Regex;
use sha1::{Digest, Sha1};

use super::chat::{Attached, Entry};
use crate::team_chat::Conversation;
use crate::{diag, App};

/// The project's folder of kept pictures.
pub const CHAT_PICTURES: &str = "chat-pictures";
/// The longest side the model is sent.
const LONGEST: u32 = 1568;

static PICTURE: std::sync::LazyLock<Option<Regex>> = std::sync::LazyLock::new(|| {
    Regex::new(r#"!\[([^\]\n]*)\]\(\s*<?([^)\s>]+)>?(?:\s+"[^"\n]*")?\s*\)"#).ok()
});
static CODE: std::sync::LazyLock<Option<Regex>> =
    std::sync::LazyLock::new(|| Regex::new(r"```[\s\S]*?```|`[^`\n]+`").ok());
static KEPT: std::sync::LazyLock<Option<Regex>> =
    std::sync::LazyLock::new(|| Regex::new(r"^[0-9a-f]{16}\.(png|jpg|webp|gif)$").ok());

/// Whether `name` is a kept picture's name.
pub fn is_kept_name(name: &str) -> bool {
    KEPT.as_ref().is_some_and(|kept| kept.is_match(name))
}

/// Tool screenshots are expendable. Only consider regular files named by
/// with_picture_files, never links or the permanent chat-pictures folders.
fn prune_tool_pictures(root: &Path, now: std::time::SystemTime, limit: u64) {
    if !std::fs::symlink_metadata(root).is_ok_and(|meta| meta.is_dir()) {
        return;
    }
    let Ok(dirs) = std::fs::read_dir(root) else {
        return;
    };
    let mut files = Vec::new();
    for dir in dirs.flatten() {
        if !dir.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let Ok(list) = std::fs::read_dir(dir.path()) else {
            continue;
        };
        for file in list.flatten() {
            if !file.file_name().to_str().is_some_and(is_kept_name) {
                continue;
            }
            let Ok(meta) = file.metadata() else { continue };
            if meta.is_file() {
                if let Ok(at) = meta.modified() {
                    files.push((at, meta.len(), file.path()));
                }
            }
        }
    }
    files.sort_unstable_by_key(|(at, _, _)| std::cmp::Reverse(*at));
    let mut total = 0_u64;
    for (at, size, path) in files {
        total = total.saturating_add(size);
        if total > limit
            || now.duration_since(at).unwrap_or_default() > Duration::from_secs(2 * 86_400)
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub(super) fn start_pruning(app: &Arc<App>) {
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        loop {
            let Some(root) = weak
                .upgrade()
                .map(|app| app.store.cache_dir().join(crate::mcp::TOOL_PICTURES))
            else {
                return;
            };
            let _ = tokio::task::spawn_blocking(move || {
                prune_tool_pictures(&root, std::time::SystemTime::now(), 2 * 1024 * 1024 * 1024);
            })
            .await;
            tokio::time::sleep(Duration::from_secs(10 * 60)).await;
        }
    });
}

/// The text split at its code: prose at even places, code at odd.
fn split_code(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut at = 0;
    if let Some(code) = CODE.as_ref() {
        for found in code.find_iter(text) {
            parts.push(text.get(at..found.start()).unwrap_or(""));
            parts.push(found.as_str());
            at = found.end();
        }
    }
    parts.push(text.get(at..).unwrap_or(""));
    parts
}

/// `%20` and the like read back (decodeURI); the text as it is when it isn't encoded right.
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        if byte == b'%' {
            let hex = bytes
                .get(at + 1..at + 3)
                .and_then(|hex| std::str::from_utf8(hex).ok());
            match hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                Some(value) => {
                    out.push(value);
                    at += 3;
                    continue;
                }
                None => return text.to_owned(),
            }
        }
        out.push(byte);
        at += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
}

/// The answer with each picture's address one the page can load: `place` answers it for what the agent wrote.
pub fn inline_pictures(text: &str, mut place: impl FnMut(&str) -> Option<String>) -> String {
    let Some(pattern) = PICTURE.as_ref() else {
        return text.to_owned();
    };
    let parts = split_code(text);
    let mut placed: Vec<(String, Option<String>)> = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        if index % 2 == 1 {
            continue;
        }
        for found in pattern.captures_iter(part) {
            let Some(source) = found.get(2).map(|one| one.as_str().to_owned()) else {
                continue;
            };
            if placed.iter().any(|(one, _)| *one == source) {
                continue;
            }
            let address = place(&decode(&source));
            placed.push((source, address));
        }
    }
    if placed.is_empty() {
        return text.to_owned();
    }
    parts
        .iter()
        .enumerate()
        .map(|(index, part)| {
            if index % 2 == 1 {
                return (*part).to_owned();
            }
            pattern
                .replace_all(part, |found: &regex::Captures| {
                    let words = found.get(1).map_or("", |one| one.as_str());
                    let source = found.get(2).map_or("", |one| one.as_str());
                    match placed
                        .iter()
                        .find(|(one, _)| one == source)
                        .and_then(|(_, address)| address.clone())
                    {
                        Some(address) => format!("![{words}]({address})"),
                        None => format!(
                            "![{words}](unavailable:{})",
                            encode_component(source.rsplit('/').next().unwrap_or("picture"))
                        ),
                    }
                })
                .into_owned()
        })
        .collect()
}

impl<S: crate::team_docs::Spec> crate::team_docs::TeamDocs<S>
where
    S::Doc: Conversation,
{
    /// Resolve all the pictures against one copy of the conversation. A new
    /// picture stays with the document when the turn's scratch folder goes away.
    pub(crate) async fn place_pictures(
        self: &Arc<Self>,
        app: &Arc<App>,
        id: &str,
        text: &str,
        roots: &[PathBuf],
    ) -> String {
        if !text.contains("![") {
            return text.to_owned();
        }
        let mut wanted = Vec::new();
        let missing = inline_pictures(text, |source| {
            wanted.push(source.to_owned());
            None
        });
        if wanted.is_empty() {
            return missing;
        }
        let owner = app.accounts.who();
        let Ok(Some((doc, _))) = self.get(id).await else {
            return missing;
        };
        let base = format!("/api/{}/{}", S::KIND, encode_component(id));
        let folder = format!("edit/{}/{id}", S::KIND);
        let mut placed = std::collections::HashMap::new();
        for source in wanted {
            if placed.contains_key(&source) {
                continue;
            }
            if owner != app.accounts.who() || !doc.permitted(app.store.signed.granted().as_deref())
            {
                return missing;
            }
            let address = if let Some(image) = doc.image_id(&source) {
                Some(format!("{base}/images/{}", encode_component(image)))
            } else {
                let file = source.clone();
                let roots = roots.to_vec();
                let read = tokio::task::spawn_blocking(move || {
                    let path = picture_file(&file, &roots)?;
                    let ext = path
                        .extension()?
                        .to_str()?
                        .to_ascii_lowercase()
                        .replace("jpeg", "jpg");
                    Some((std::fs::read(path).ok()?, ext))
                })
                .await;
                let Ok(Some((bytes, ext))) = read else {
                    continue;
                };
                if owner != app.accounts.who() {
                    return missing;
                }
                let kind = crate::cloud::content_type(&format!("x.{ext}"));
                match crate::team_pictures::put(app, &folder, bytes, kind, &ext).await {
                    Ok(key) => Some(format!(
                        "{base}/files/{}",
                        key.rsplit('/').next().unwrap_or(&key)
                    )),
                    Err(error) => {
                        diag::warn(
                            S::KIND,
                            &format!("{id}: a picture in Claude's answer: {error}"),
                        );
                        None
                    }
                }
            };
            placed.insert(source, address);
        }
        inline_pictures(text, |source| placed.get(source).cloned().flatten())
    }
}

fn picture_file_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    [".png", ".jpg", ".jpeg", ".webp", ".gif"]
        .iter()
        .any(|end| lower.ends_with(end))
}

/// A file the agent named that this computer has and a browser can show, inside one of `roots`.
pub fn picture_file(path: &str, roots: &[PathBuf]) -> Option<PathBuf> {
    if !path.starts_with('/') || !picture_file_name(path) {
        return None;
    }
    let real = std::fs::canonicalize(path).ok()?;
    let inside = roots.iter().any(|root| {
        let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        real.starts_with(&root)
    });
    (inside && real.is_file()).then_some(real)
}

/// The name a picture's bytes are kept under: its content's.
pub fn name_of(bytes: &[u8], extension: &str) -> String {
    let digest = Sha1::digest(bytes);
    let hex: String = digest
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{hex}.{extension}")
}

/// Keeps `bytes` in `folder` under its content's name (written once): the file.
pub fn keep_picture(folder: &Path, bytes: &[u8], extension: &str) -> std::io::Result<PathBuf> {
    let out = folder.join(name_of(bytes, extension));
    if out.exists() {
        return Ok(out);
    }
    std::fs::create_dir_all(folder)?;
    crate::files::write_atomic(&out, bytes)?;
    Ok(out)
}

/// A kept picture's file in `folder`, by name; `None` for any other name.
pub fn kept_picture(folder: &Path, name: &str) -> Option<PathBuf> {
    if !is_kept_name(name) {
        return None;
    }
    let file = folder.join(name);
    file.is_file().then_some(file)
}

/// The address of a picture `file` the agent named, kept in `folder` first (blocking); `None` when it isn't one.
pub fn chat_picture_address(
    project: &str,
    folder: &Path,
    file: &str,
    roots: &[PathBuf],
) -> Option<(String, PathBuf)> {
    let mut all = vec![folder.to_path_buf()];
    all.extend(roots.iter().cloned());
    let found = picture_file(file, &all)?;
    let extension = found
        .extension()
        .and_then(|one| one.to_str())
        .unwrap_or("png")
        .to_lowercase()
        .replace("jpeg", "jpg");
    let name = found.file_name().and_then(|one| one.to_str()).unwrap_or("");
    let in_folder = std::fs::canonicalize(folder).is_ok_and(|real| found.starts_with(real));
    let kept = if in_folder && is_kept_name(name) {
        found
    } else {
        let bytes = std::fs::read(&found).ok()?;
        keep_picture(folder, &bytes, &extension).ok()?
    };
    let kept_name = kept.file_name()?.to_str()?.to_owned();
    Some((
        format!(
            "/api/projects/{}/chat-pictures/{kept_name}",
            encode_component(project)
        ),
        kept,
    ))
}

/// A kept picture's cloud key.
pub fn picture_key(project: &str, name: &str) -> String {
    format!("edit/chat-pictures/{project}/{name}")
}

/// Pictures referenced by a saved chat, including a sub-agent's chat. Only
/// local content names from the owning project may be used as file names.
fn pictures_in(project: &str, text: &str) -> std::collections::BTreeSet<String> {
    static ADDRESS: std::sync::LazyLock<Option<Regex>> = std::sync::LazyLock::new(|| {
        Regex::new(
            r"/api/projects/([a-zA-Z0-9_-]+)/chat-pictures/([0-9a-f]{16}\.(?:png|jpg|webp|gif))\b",
        )
        .ok()
    });
    ADDRESS
        .iter()
        .flat_map(|re| re.captures_iter(text))
        .filter(|parts| &parts[1] == project)
        .map(|parts| parts[2].to_owned())
        .collect()
}

/// A chat saved before pictures were shared, or when the cloud was offline,
/// gets another chance to take its local pictures along with it.
pub(crate) async fn share_with_chat(app: &Arc<App>, key: &str, path: &Path) {
    let owner = super::project_of(key);
    let folder = app.store.uploads_dir(owner).join(CHAT_PICTURES);
    let Ok(text) = tokio::fs::read_to_string(path).await else {
        return;
    };
    let names = pictures_in(owner, &text);
    for name in names {
        if app
            .agent
            .state
            .lock()
            .shared_pictures
            .contains(&picture_key(owner, &name))
        {
            continue;
        }
        let file = folder.join(name);
        // Do not follow links out of this project's picture folder.
        if tokio::fs::symlink_metadata(&file)
            .await
            .is_ok_and(|meta| meta.is_file())
        {
            share_picture(app, owner, &file).await;
        }
    }
}

/// Puts a kept picture of `project` in the cloud, unless it's there. Never fails: a failure is said.
pub async fn share_picture(app: &Arc<App>, project: &str, file: &Path) {
    let Some(name) = file.file_name().and_then(|one| one.to_str()) else {
        return;
    };
    if !app.cloud.enabled() || !is_kept_name(name) {
        return;
    }
    let key = picture_key(project, name);
    if app.agent.state.lock().shared_pictures.contains(&key) {
        return;
    }
    let there = app.cloud.has(&key).await;
    let sent = match there {
        Ok(true) => Ok(()),
        Ok(false) => app
            .cloud
            .upload_file(file, &key, None, None)
            .await
            .map_err(|error| error.to_string()),
        Err(error) => Err(error.to_string()),
    };
    if let Err(error) = sent {
        diag::warn(
            "agent",
            &format!("a chat picture to the cloud ({key}): {error}"),
        );
    } else {
        app.agent.state.lock().shared_pictures.insert(key);
    }
}

/// A kept picture another computer's chat showed, brought into `folder` from the cloud; its bytes must match its name.
pub async fn fetch_picture(
    app: &Arc<App>,
    project: &str,
    folder: &Path,
    name: &str,
) -> Option<PathBuf> {
    if !is_kept_name(name) || !app.cloud.enabled() {
        return None;
    }
    let key = picture_key(project, name);
    if !app.cloud.has(&key).await.ok()? {
        return None;
    }
    let dest = folder.join(name);
    let _ = tokio::fs::create_dir_all(folder).await;
    if let Err(error) = app.cloud.download(&key, &dest, None).await {
        diag::warn(
            "agent",
            &format!("a chat picture from the cloud ({key}): {error}"),
        );
        return None;
    }
    let bytes = tokio::fs::read(&dest).await.ok()?;
    let extension = name.rsplit('.').next().unwrap_or("png");
    if name_of(&bytes, extension) != name {
        let _ = tokio::fs::remove_file(&dest).await;
        diag::warn(
            "agent",
            &format!("a chat picture from the cloud ({key}) isn't the one its name says"),
        );
        return None;
    }
    app.agent.state.lock().shared_pictures.insert(key);
    Some(dest)
}

/// Where a picture an answer names may be: the project's own media, what its tools showed the agent, and its finished
/// exports. It goes to the cloud with the chat, so nothing else on this computer counts.
fn shown_from(app: &App, project: &str) -> Vec<PathBuf> {
    let mut roots = vec![
        app.store.uploads_dir(project),
        app.store
            .cache_dir()
            .join(crate::mcp::TOOL_PICTURES)
            .join(project),
    ];
    roots.extend(
        app.exports
            .list(app.store.home(), project)
            .into_iter()
            .map(|(record, _)| PathBuf::from(record.path)),
    );
    roots
}

/// The pictures in a finished answer made addresses the page loads.
pub async fn show(app: &Arc<App>, key: &str, id: &str) {
    let text = {
        let state = app.agent.state.lock();
        let Some(found) = state
            .chats
            .get(key)
            .and_then(|chat| chat.entries.iter().find(|one| one.id == id))
        else {
            return;
        };
        found.text.clone()
    };
    // A sub-agent's chat shows its project's pictures, at its project's address.
    let owner = super::project_of(key).to_owned();
    let folder = app.store.uploads_dir(&owner).join(CHAT_PICTURES);
    let (project, picture_folder) = (owner.clone(), folder.clone());
    let from = Arc::clone(app);
    let placed = tokio::task::spawn_blocking(move || {
        let roots = shown_from(&from, &project);
        let mut kept = Vec::new();
        let text = inline_pictures(&text, |source| {
            let (address, file) = chat_picture_address(&project, &picture_folder, source, &roots)?;
            kept.push(file);
            Some(address)
        });
        (text, kept)
    })
    .await;
    let Ok((text, kept)) = placed else { return };
    for file in kept {
        let (app, owner) = (Arc::clone(app), owner.clone());
        tokio::spawn(async move { share_picture(&app, &owner, &file).await });
    }
    let changed = {
        let mut state = app.agent.state.lock();
        let Some(entry) = state
            .chats
            .get_mut(key)
            .and_then(|chat| chat.entries.iter_mut().find(|one| one.id == id))
        else {
            return;
        };
        if entry.text == text {
            None
        } else {
            entry.text.clone_from(&text);
            Some(entry.clone())
        }
    };
    if let Some(entry) = changed {
        let entry: Entry = entry;
        super::upsert(app, key, entry);
        super::save(app, key);
    }
}

/// A picture the model is given with the message.
pub struct Picture {
    pub media: String,
    pub data: String,
    pub mime: String,
}

/// The attached pictures as JPEGs the model reads (`sips` on a Mac, FFmpeg elsewhere), written beside the agent's
/// workspace; one that can't be read is left to the words.
pub async fn attached(
    app: &Arc<App>,
    project: &edit_core::Project,
    list: &[Attached],
) -> Vec<Picture> {
    let dir = app.agent.workspace().join("attached");
    let mut out = Vec::new();
    for one in list {
        let (Some(media), true) = (one.media.clone(), one.kind == "image") else {
            continue;
        };
        let Some(found) = project.media.iter().find(|item| item.id == media) else {
            continue;
        };
        let (source, dir2, media2) = (PathBuf::from(&found.path), dir.clone(), media.clone());
        let made = tokio::task::spawn_blocking(move || to_jpeg(&source, &dir2, &media2))
            .await
            .unwrap_or_else(|error| Err(error.to_string()));
        match made {
            Ok(bytes) => out.push(Picture {
                media,
                data: base64::engine::general_purpose::STANDARD.encode(bytes),
                mime: "image/jpeg".to_owned(),
            }),
            Err(error) => diag::warn(
                "agent",
                &format!(
                    "an attached picture ({}) couldn't be given to the model: {error}",
                    one.name
                ),
            ),
        }
    }
    out
}

fn to_jpeg(source: &Path, dir: &Path, media: &str) -> Result<Vec<u8>, String> {
    if !source.is_file() {
        return Err("its file isn't here".to_owned());
    }
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let out = dir.join(format!("{media}-{}.jpg", crate::files::now_ms()));
    let mut command = if cfg!(target_os = "macos") {
        let mut command = std::process::Command::new("/usr/bin/sips");
        command
            .args([
                "-Z",
                &LONGEST.to_string(),
                "-s",
                "format",
                "jpeg",
                "-s",
                "formatOptions",
                "85",
            ])
            .arg(source)
            .arg("--out")
            .arg(&out);
        command
    } else {
        let mut command = edit_engine::util::ffmpeg_command();
        command
            .args(["-v", "error", "-nostdin", "-y", "-i"])
            .arg(source)
            .args([
                "-frames:v",
                "1",
                "-vf",
                &format!("scale=w='min({LONGEST},iw)':h='min({LONGEST},ih)':force_original_aspect_ratio=decrease"),
                "-q:v",
                "3",
                "-update",
                "1",
            ])
            .arg(&out);
        command
    };
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut group = crate::process::Group::spawn(command).map_err(|error| error.to_string())?;
    let status = group
        .wait_until(Instant::now() + Duration::from_secs(20))
        .map_err(|error| error.to_string())?;
    if status.is_none() {
        group.kill();
        return Err("converting it took too long".to_owned());
    }
    if !status.is_some_and(|status| status.success()) || !out.is_file() {
        return Err("it couldn't be converted".to_owned());
    }
    std::fs::read(&out).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tool_picture_limit_is_shared_by_all_projects_and_oldest_go_first() {
        let home = tempfile::tempdir().unwrap();
        let old = keep_picture(&home.path().join("p1"), b"old", "png").unwrap();
        let new = keep_picture(&home.path().join("p2"), b"new", "png").unwrap();
        let now = std::time::SystemTime::now();
        std::fs::File::open(&old)
            .unwrap()
            .set_modified(now - Duration::from_secs(60))
            .unwrap();
        prune_tool_pictures(home.path(), now, 3);
        assert!(!old.exists());
        assert!(new.exists());
        prune_tool_pictures(home.path(), now + Duration::from_secs(3 * 86_400), 3);
        assert!(!new.exists());
    }

    #[test]
    fn pushed_chat_only_recovers_the_owners_kept_pictures_once() {
        let name = "0123456789abcdef.png";
        let text = format!("![one](/api/projects/p/chat-pictures/{name}) /api/projects/p/chat-pictures/{name} /api/projects/q/chat-pictures/1111111111111111.jpg /api/projects/p/chat-pictures/../../elsewhere /api/projects/p/chat-pictures/1111111111111111.jpgx");
        assert_eq!(
            pictures_in(super::super::project_of("p~review"), &text),
            std::collections::BTreeSet::from([name.to_owned()])
        );
    }

    #[test]
    fn pictures_in_prose_are_placed_and_code_is_left_alone() {
        let text = "Here: ![frame](/tmp/a%20b.png) and `![no](/x.png)`\n```\n![no](/y.png)\n```\n![gone](/nowhere/z.png)";
        let mut asked = Vec::new();
        let out = inline_pictures(text, |source| {
            asked.push(source.to_owned());
            (source == "/tmp/a b.png")
                .then(|| "/api/projects/p/chat-pictures/0123456789abcdef.png".to_owned())
        });
        assert_eq!(asked, vec!["/tmp/a b.png", "/nowhere/z.png"]);
        assert!(out.contains("![frame](/api/projects/p/chat-pictures/0123456789abcdef.png)"));
        assert!(out.contains("`![no](/x.png)`"));
        assert!(out.contains("![no](/y.png)"));
        assert!(out.contains("![gone](unavailable:z.png)"));
    }

    #[test]
    fn a_picture_shown_is_the_projects_own() {
        let home = tempfile::tempdir().unwrap();
        let app = crate::App::open(&crate::Config::new(home.path())).unwrap();
        let cache = app.store.cache_dir();
        let tools = cache.join(crate::mcp::TOOL_PICTURES);
        let export = home.path().join("exports/still.png");
        let own = [
            tools.join("p1/a.png"),
            app.store.uploads_dir("p1").join("a.png"),
            export.clone(),
        ];
        let temp = tempfile::NamedTempFile::with_suffix(".png").unwrap();
        let others = [
            tools.join("p2/a.png"),
            cache.join("thumbnails/a.png"),
            app.store.uploads_dir("p2").join("a.png"),
            home.path().join("exports/theirs.png"),
        ];
        for file in own.iter().chain(&others) {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, b"made up").unwrap();
        }
        let record = serde_json::json!({ "path": export, "name": "still.png", "finished_ms": 1, "seconds": 0.0, "bytes": 7, "frames": 1, "format": "png" });
        std::fs::write(
            home.path().join("exports.json"),
            serde_json::json!({ "p1": [record] }).to_string(),
        )
        .unwrap();
        let roots = shown_from(&app, "p1");
        for file in &own {
            assert!(
                picture_file(file.to_str().unwrap(), &roots).is_some(),
                "{}",
                file.display()
            );
        }
        for file in others.iter().map(PathBuf::as_path).chain([temp.path()]) {
            assert!(
                picture_file(file.to_str().unwrap(), &roots).is_none(),
                "{}",
                file.display()
            );
        }
    }

    #[test]
    fn a_picture_is_kept_by_its_content() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("frame.png");
        std::fs::write(&source, b"png bytes").unwrap();
        let folder = dir.path().join("chat-pictures");
        let (address, kept) = chat_picture_address(
            "p1",
            &folder,
            source.to_str().unwrap(),
            &[dir.path().to_path_buf()],
        )
        .unwrap();
        let name = name_of(b"png bytes", "png");
        assert_eq!(address, format!("/api/projects/p1/chat-pictures/{name}"));
        assert_eq!(kept_picture(&folder, &name), Some(kept));
        assert_eq!(kept_picture(&folder, "../frame.png"), None);
        // Outside every root: not shown.
        assert!(chat_picture_address("p1", &folder, "/etc/hostname.png", &[]).is_none());
    }
}
