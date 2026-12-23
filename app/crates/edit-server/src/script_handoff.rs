//! script mode's scripts into Edit (script_handoff.ts): `GET /api/script/handoff` lists script mode's scripts in the cloud
//! (newest first, those sent to Edit first, each with the Edit project made from it here), and
//! `POST /api/script/handoff/{id}/import` makes an Edit project from one and starts its script import
//! (`script_import`): its footage found or fetched, cut, laid out and voiced.
//!
//! script mode's footage script is clips in play order on one clock: footage ranges of the source (`startMs`/`endMs`),
//! and cut-ins holding a narration paragraph. A Drive folder's recordings are joined on that clock, `parts` saying
//! where each starts and its link (or its shared original, `sha256:<hex>` with its key in Edit's originals); a footage
//! clip across two recordings plays as one range of each. A clip's notes are the producer's comments for the editor:
//! the edit's blocks keep them as `comments`, each on the words it's about.
//!
//! Which script became which project here is kept in `<home>/script-imports.json` (`{scriptId: projectId}`), and
//! Script mode's `GET .../edit` answers from it. The script's case names come with it (`research/<project>/
//! names.json`). A compilation's reused case given as its earlier script's Doc brings that whole script in after its
//! transition, its ranges and words as written (`read_cases`: the text its import kept, else the Doc read again); one
//! given as its finished video plays whole. Research comes with the script and a channel grant is checked before creating a project.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use edit_core::{ScriptBlock, ScriptComment, Settings, Style};
use serde_json::{json, Map, Value};

use crate::files::write_atomic;
use crate::http::error::bad;
use crate::script::preview::{self, Parsed};
use crate::script::store;
use crate::{diag, App};

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/script/handoff", get(list_route))
        .route("/api/script/handoff/{id}/import", post(import_route))
}

/// Script mode's "which project did this script become" answers from the handoff's record.
pub fn register(app: &Arc<App>) {
    app.script
        .set_shared_keys(crate::script::streamed::with_shared_keys);
    app.script
        .set_edit_project(|app, id| project_for(app, id).map_or(Value::Null, Value::String));
}

fn imports_file(home: &Path) -> PathBuf {
    home.join("script-imports.json")
}

fn imports(home: &Path) -> Map<String, Value> {
    std::fs::read_to_string(imports_file(home))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

/// Forgets that any script became project `project` here (`edit script detach`, #195): Script mode no longer
/// names it as the script's edit. The script ids it was the edit of.
pub fn forget_project(home: &Path, project: &str) -> Result<Vec<String>, String> {
    let mut made = imports(home);
    let gone: Vec<String> = made
        .iter()
        .filter(|(_, one)| one.as_str() == Some(project))
        .map(|(script, _)| script.clone())
        .collect();
    if gone.is_empty() {
        return Ok(gone);
    }
    for script in &gone {
        made.remove(script);
    }
    write_atomic(
        &imports_file(home),
        Value::Object(made).to_string().as_bytes(),
    )
    .map_err(|error| error.to_string())?;
    Ok(gone)
}

/// The Edit project made from script `id` here, while it's still a project.
pub fn project_for(app: &App, id: &str) -> Option<String> {
    imports(app.store.home())
        .get(id)
        .and_then(Value::as_str)
        .filter(|project| {
            app.store.get(project).is_some() && app.store.unavailable(project).is_none()
        })
        .map(str::to_owned)
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn number(value: &Value, key: &str) -> f64 {
    value.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

/// A script clip's comments as its edit keeps them, each with the words it's on.
pub fn comments_of(clip: &Value) -> Vec<ScriptComment> {
    clip.get("notes")
        .and_then(Value::as_array)
        .map(|notes| {
            notes
                .iter()
                .enumerate()
                .filter_map(|(index, note)| {
                    let said = text(note, "text").trim();
                    if said.is_empty() {
                        return None;
                    }
                    let on = note
                        .pointer("/anchor/quote")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|on| !on.is_empty())
                        .map(str::to_owned);
                    let id = Some(text(note, "id"))
                        .filter(|id| !id.is_empty())
                        .map_or_else(|| format!("note-{}", index + 1), str::to_owned);
                    Some(ScriptComment {
                        id,
                        text: said.to_owned(),
                        on,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The house style a script's kind edits in.
pub fn style_of(kind: &str) -> Style {
    match kind {
        "courtroom" => Style::Courtroom,
        "foia" => Style::Bodycam,
        _ => Style::Interrogation,
    }
}

pub(crate) fn mmss(seconds: f64) -> String {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let whole = seconds.round().max(0.0) as u64;
    format!("{:02}:{:02}", whole / 60, whole % 60)
}

/// A recording on the script's clock (ms) with its file as Edit names it.
struct Recording {
    start: f64,
    end: f64,
    url: String,
    file: String,
    original: Option<String>,
}

fn recordings(given: &Value) -> Result<Vec<Recording>, String> {
    let parts: Vec<&Value> = given
        .get("parts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|part| number(part, "durationMs") > 0.0)
        .collect();
    if parts.is_empty() {
        let url = text(given, "sourceUrl");
        let file = preview::footage_file(url).ok_or_else(|| {
            format!(
                "its footage ({}) is only on the computer that imported it: import it in script mode from Drive or YouTube to hand it over",
                Some(text(given, "sourceKind")).filter(|kind| !kind.is_empty()).unwrap_or("a file")
            )
        })?;
        return Ok(vec![Recording {
            start: 0.0,
            end: f64::MAX,
            url: url.to_owned(),
            file,
            original: None,
        }]);
    }
    let mut out = Vec::new();
    for part in parts {
        let title = text(part, "title");
        let shared = part.get("mediaSource").and_then(Value::as_str);
        let original = part.get("originalKey").and_then(Value::as_str);
        if let Some(shared) = shared {
            let hex = shared.strip_prefix("sha256:").unwrap_or_default();
            let valid = hex.len() == 64
                && hex.chars().all(|char| char.is_ascii_hexdigit())
                && original.is_some_and(|key| {
                    key.starts_with(&format!("edit/originals/sha256/{hex}/")) && !key.contains("..")
                });
            if !valid {
                return Err(format!("\"{title}\" has an invalid shared folder master"));
            }
        }
        let url = text(part, "url");
        let file = shared
            .map(str::to_owned)
            .or_else(|| preview::footage_file(url))
            .ok_or_else(|| format!("\"{title}\" has no Drive or YouTube link: import it in script mode from Drive or YouTube to hand it over"))?;
        let start = number(part, "startMs");
        out.push(Recording {
            start,
            end: start + number(part, "durationMs"),
            url: url.to_owned(),
            file,
            original: shared.and(original).map(str::to_owned),
        });
    }
    Ok(out)
}

/// The script blocks of reused cases read from their Docs, by the cases' links.
type Cases = HashMap<String, Parsed>;

fn reuse_of<'a>(given: &'a Value, url: &str) -> Option<&'a Value> {
    given
        .get("reuses")?
        .as_array()?
        .iter()
        .find(|one| text(one, "url") == url)
}

/// The Doc a reused case's script is in, when it comes over as a script and not as its finished video.
fn case_doc(reuse: Option<&Value>, url: &str) -> Option<String> {
    let script = reuse.map(|one| text(one, "script")).unwrap_or_default();
    match preview::doc_id(url) {
        Some(own) => Some(preview::doc_id(script).unwrap_or(own)),
        None if preview::footage_file(url).is_none() => preview::doc_id(script),
        None => None,
    }
}

/// Each reused case kept without its script's text (an older script's), its Doc read again, its own reused scripts in
/// it too: never its narration's summary in its place.
async fn read_cases(app: &App, given: &Value) -> Result<Cases, String> {
    let mut cases = Cases::new();
    for reuse in given
        .get("reuses")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let url = text(reuse, "url");
        if !text(reuse, "scriptText").is_empty() {
            continue;
        }
        let Some(doc) = case_doc(Some(reuse), url) else {
            continue;
        };
        if preview::doc_id(url).is_none() {
            return Err("The earlier case's selected script text is missing. Sync it again in script mode; its whole compilation Doc cannot replace the selected case.".to_owned());
        }
        let (html, title) = preview::fetch_doc(app, &doc).await?;
        let seen = HashSet::from([doc]);
        let mut parsed = preview::join_cases(app, preview::parse(&html), seen, 0).await?;
        parsed.title = title;
        cases.insert(url.to_owned(), parsed);
    }
    Ok(cases)
}

/// A reused case after its transition: its whole script, else its finished video whole.
fn append_reuse(
    blocks: &mut Vec<ScriptBlock>,
    given: &Value,
    url: &str,
    cases: &Cases,
) -> Result<(), String> {
    let reuse = reuse_of(given, url);
    if case_doc(reuse, url).is_some() {
        let kept = reuse.map_or(("", ""), |one| {
            (text(one, "scriptText"), text(one, "scriptTitle"))
        });
        let parsed = match cases.get(url) {
            Some(read) => Some(read.clone()),
            None if kept.0.is_empty() => None,
            None => Some(preview::parse_script_text(kept.0, kept.1)),
        };
        let mut parsed = parsed
            .filter(|parsed| {
                parsed
                    .blocks
                    .iter()
                    .any(|block| matches!(block, ScriptBlock::Footage { .. }))
            })
            .ok_or("The reused case has no complete linked script text. Finish syncing it in script mode; the narration summary cannot rebuild it.")?;
        let script = match reuse.map(|one| text(one, "script")).unwrap_or_default() {
            "" => url,
            script => script,
        };
        preview::mark_reused_script(&mut parsed, script);
        blocks.append(&mut parsed.blocks);
        return Ok(());
    }
    let file = preview::footage_file(url)
        .ok_or_else(|| format!("The reused video has no supported footage link: {url}"))?;
    blocks.push(ScriptBlock::Footage {
        url: url.to_owned(),
        file,
        start: 0.0,
        end: 1.0,
        label: preview::REUSE.to_owned(),
        notes: vec![format!("Reuse: {url}")],
        comments: Vec::new(),
        media: None,
        media_start: None,
        words: None,
        cut: None,
        clip: None,
        origin: None,
    });
    Ok(())
}

/// A script as Edit's script blocks, or why it can't come over. `cases`: what `read_cases` read.
pub(crate) fn to_parsed(given: &Value, cases: &Cases) -> Result<Parsed, String> {
    let files = recordings(given)?;
    let mut blocks = Vec::new();
    let mut reused: Vec<String> = Vec::new();
    for clip in given
        .get("clips")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let comments = comments_of(clip);
        let origin = Some(text(clip, "id").to_owned()).filter(|id| !id.is_empty());
        if text(clip, "kind") == "cut-in" {
            let narration = text(clip, "narration").trim();
            let reuse = text(clip, "reuse");
            if !narration.is_empty() && !(!reuse.is_empty() && narration == "REUSE") {
                blocks.push(ScriptBlock::Narration {
                    text: narration.to_owned(),
                    notes: Vec::new(),
                    comments,
                    clip: None,
                    voiceover: None,
                    origin: origin.clone(),
                });
            }
            if !reuse.is_empty() && !reused.iter().any(|url| url == reuse) {
                append_reuse(&mut blocks, given, reuse, cases)?;
                reused.push(reuse.to_owned());
            }
            continue;
        }
        // One range of each recording the clip plays over; its comments go with the first.
        let mut first = true;
        for one in &files {
            let from = number(clip, "startMs").max(one.start);
            let to = number(clip, "endMs").min(one.end);
            if to - from < 100.0 {
                continue;
            }
            let (start, end) = ((from - one.start) / 1000.0, (to - one.start) / 1000.0);
            blocks.push(ScriptBlock::Footage {
                url: one.url.clone(),
                file: one.file.clone(),
                start,
                end,
                label: format!("{} - {}", mmss(start), mmss(end)),
                notes: one
                    .original
                    .iter()
                    .map(|key| format!("Shared original: {key}"))
                    .collect(),
                comments: if first { comments.clone() } else { Vec::new() },
                media: None,
                media_start: None,
                words: None,
                cut: None,
                clip: None,
                origin: origin.clone(),
            });
            first = false;
        }
    }
    let unplaced = given
        .get("reuses")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|reuse| !reused.iter().any(|url| url == text(reuse, "url")));
    if unplaced {
        return Err("A reused case has no transition on the script's timeline. Build the compilation in script mode before importing it.".to_owned());
    }
    if !blocks
        .iter()
        .any(|block| matches!(block, ScriptBlock::Footage { .. }))
    {
        return Err(
            "it has no footage ranges yet: build the script in script mode first".to_owned(),
        );
    }
    Ok(Parsed {
        title: text(given, "title").to_owned(),
        blocks,
        ..Parsed::default()
    })
}

/// script mode's scripts in the cloud, those sent to Edit first, newest first; deleted ones left out.
pub async fn list(app: &Arc<App>) -> Result<Vec<Value>, String> {
    if !app.relay.cloud_enabled() {
        return Err("script mode's scripts need Edit's cloud (the relay token)".to_owned());
    }
    let data = crate::script::data_of(app);
    let rows = crate::script::cloud::cloud_scripts(app, &data)
        .await
        .map_err(|problem| problem.message)?;
    let made = imports(app.store.home());
    let gone = crate::script::cloud::being_deleted(&data);
    let mut out: Vec<Value> = rows
        .iter()
        .filter(|row| row.get("deletedAt").is_none_or(Value::is_null))
        .filter(|row| !gone.contains(text(row, "scriptId")))
        .filter(|row| !text(row, "scriptId").is_empty())
        .map(|row| {
            let id = text(row, "scriptId");
            let summary = row.get("summary").cloned().unwrap_or_else(|| json!({}));
            let kind = text(&summary, "kind");
            let style = if kind.is_empty() {
                Value::Null
            } else {
                json!(crate::kinds::style_name(style_of(kind)))
            };
            let built_at = summary.get("builtAt").filter(|at| at.is_number()).cloned();
            let written = number(&summary, "cutInCount") > 0.0 || built_at.is_some();
            let handoff = row.get("handoff").filter(|mark| mark.get("at").is_some_and(Value::is_number)).map(|mark| {
                json!({
                    "at": mark.get("at"),
                    "by": mark.get("by").filter(|by| by.is_string()),
                    "changed": number(row, "rev") > number(mark, "rev"),
                })
            });
            let mut entry = json!({
                "id": id,
                "title": Some(text(row, "title")).filter(|title| !title.is_empty()).unwrap_or("Untitled"),
                "rev": number(row, "rev"),
                "updatedAt": number(row, "updatedAt"),
                "updatedBy": row.get("updatedBy").filter(|by| by.is_string()),
                "createdBy": row.get("createdBy").filter(|by| by.get("sub").is_some_and(Value::is_string)),
                "clips": number(&summary, "clipCount"),
                "durationMs": number(&summary, "durationMs"),
                "built": written,
                "style": style,
                "compilation": summary.get("compilation") == Some(&Value::Bool(true)),
                "runFailed": summary.get("runFailed").filter(|failed| failed.get("at").is_some_and(Value::is_number)),
                "readiness": crate::script::ready::shown(&summary, crate::files::now_ms()),
                "handoff": handoff,
                "project": made.get(id).and_then(Value::as_str).filter(|project| app.store.get(project).is_some() && app.store.unavailable(project).is_none()),
            });
            if let Some(fields) = entry.as_object_mut() {
                if let Some(built_at) = built_at {
                    fields.insert("builtAt".to_owned(), built_at);
                }
                for key in ["note", "channel"] {
                    if !text(&summary, key).is_empty() {
                        fields.insert(key.to_owned(), json!(text(&summary, key)));
                    }
                }
            }
            entry
        })
        .collect();
    let at = |entry: &Value| -> f64 {
        entry
            .pointer("/handoff/at")
            .and_then(Value::as_f64)
            .unwrap_or_else(|| number(entry, "updatedAt"))
    };
    out.sort_by(|a, b| {
        b.get("handoff")
            .is_some_and(|mark| !mark.is_null())
            .cmp(&a.get("handoff").is_some_and(|mark| !mark.is_null()))
            .then(at(b).total_cmp(&at(a)))
    });
    Ok(out)
}

/// A script's body: Script mode's own copy here, else the cloud's (its body on R2, presigned through the relay).
pub async fn fetch_script(app: &App, id: &str) -> Result<Value, String> {
    let data = crate::script::data_of(app);
    if let Ok(dir) = store::script_dir(&data, id) {
        if dir.join("script.json").is_file() {
            if let Ok(script) = store::read(&dir) {
                let who = app.store.signed.snapshot();
                if !who.channel_allows(
                    script.get("channel").and_then(Value::as_str),
                    "script",
                    script.pointer("/createdBy/sub").and_then(Value::as_str),
                ) {
                    return Err(crate::kinds::UNAVAILABLE.to_owned());
                }
                return Ok(script);
            }
        }
    }
    let row = match crate::script::cloud::convex(
        app,
        "query",
        "scripts:getScript",
        json!({"scriptId": id}),
    )
    .await
    .map_err(|problem| problem.message)?
    {
        crate::script::cloud::Answer::Ok(row) => row,
        crate::script::cloud::Answer::Refused { code, .. } => {
            return Err(format!("script mode's cloud refused the script ({code})"))
        }
    };
    let key = row
        .get("bodyKey")
        .and_then(Value::as_str)
        .ok_or("no such script in script mode's cloud")?;
    let url = crate::script::cloud::presign(app, key, "GET")
        .await
        .map_err(|problem| problem.message)?;
    let answer = app.relay.http().get(url).send().await.map_err(|error| {
        format!(
            "The script didn't download: {}",
            crate::service::words(&error)
        )
    })?;
    if !answer.status().is_success() {
        return Err(format!(
            "The script didn't download (HTTP {})",
            answer.status().as_u16()
        ));
    }
    let bytes = answer
        .bytes()
        .await
        .map_err(|error| crate::service::words(&error))?;
    serde_json::from_slice(&bytes).map_err(|_| "The script in the cloud isn't readable".to_owned())
}

/// The script's case names go to the edit with it, so the edit neither searches nor asks for them again.
fn carry_names(app: &App, script: &str, project: &str) {
    let data = crate::script::data_of(app);
    let Ok(dir) = store::script_dir(&data, script) else {
        return;
    };
    let path = app
        .store
        .home()
        .join("research")
        .join(project)
        .join("articles.json");
    if !path.exists() {
        use sha2::{Digest, Sha256};
        let research = crate::script::research::shown(&dir);
        let articles:Vec<Value>=research.get("articles").and_then(Value::as_array).into_iter().flatten().filter_map(|a|{
            let url=a.get("url")?.as_str()?;
            let id=format!("{:x}",Sha256::digest(url.as_bytes())).chars().take(16).collect::<String>();
            let summary=text(a,"summary");
            let body=std::iter::once(summary).chain(a.get("facts").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str)).collect::<Vec<_>>().join("\n");
            Some(json!({"id":id,"url":url,"title":text(a,"title"),"outlet":text(a,"outlet"),"summary":summary,"published":a.get("published").and_then(Value::as_str),"text":body}))
        }).collect();
        if !articles.is_empty() {
            if let Err(e) = std::fs::create_dir_all(app.store.home().join("research").join(project))
                .and_then(|()| write_atomic(&path, json!(articles).to_string().as_bytes()))
            {
                diag::warn("script", &format!("{project}: carrying research: {e}"));
            }
        }
    }
    let names = crate::names::kept(&dir.join("names.json"));
    if names.is_empty() || !crate::names::known(app, project).is_empty() {
        return;
    }
    let Some(live) = app.store.get(project) else {
        return;
    };
    let said = match crate::names::keep(app, &live.project, &names) {
        Ok(()) => format!("{project}: the script's case names came along"),
        Err(error) => format!("{project}: keeping the script's case names: {error}"),
    };
    diag::info("script", &said);
}

// A folder case imported by the older writer is one joined master, not
// a downloadable Drive file. Name it by content and start a resumable
// upload. The importing computer can cut immediately using edit-shared.
async fn folder_masters(app: &Arc<App>, dir: &Path, script: &mut Value) -> Result<(), String> {
    if text(script, "sourceKind") != "compilation" {
        return Ok(());
    }
    let Some(parts) = script.get_mut("parts").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    for part in parts {
        let url = text(part, "url").to_owned();
        if part.get("mediaSource").is_some()
            || !matches!(crate::script::imports::drive_of(&url), Ok((true, _)))
        {
            continue;
        }
        let manifest: Value = std::fs::read(dir.join("compilation/videos.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let index=manifest.get("videos").and_then(Value::as_array).and_then(|rows|rows.iter().position(|v|text(v,"url")==url)).ok_or("Start the edit on the computer that imported the Drive folder. Its joined recording is missing here.")?;
        let file = dir.join("compilation").join(format!("{index:02}.mp4"));
        let meta = tokio::fs::symlink_metadata(&file).await.map_err(|_| {
            "The Drive folder's master is missing. Start the edit on the computer that imported it."
        })?;
        if !meta.is_file() || !app.cloud.enabled() {
            return Err("A folder master needs its original file and a cloud connection.".into());
        }
        let (hashing, path) = (Arc::clone(app), file.clone());
        let hex =
            tokio::task::spawn_blocking(move || crate::cloud_media::sha256_file(&hashing, &path))
                .await
                .map_err(|e| e.to_string())??;
        let source = format!("sha256:{hex}");
        let name = format!("{}.mp4", text(part, "title"));
        let record = crate::cloud_media::get_record(app, &source).await?;
        let key = record
            .as_ref()
            .map(|r| r.original_key.clone())
            .filter(|key| !key.is_empty())
            .unwrap_or_else(|| crate::script::streamed::original_key(&source, &name));
        if !key.starts_with(&format!("edit/originals/sha256/{hex}/")) || key.contains("..") {
            return Err("Invalid Drive folder master key.".into());
        }
        if record.is_none() {
            crate::cloud_media::put_record(
                app,
                json!({"source":source,"name":name,"originalKey":key,"size":meta.len()}),
            )
            .await?;
        }
        let pending =
            crate::cloud_media::ready_original(record.as_ref()).as_deref() != Some(key.as_str());
        crate::script::streamed::remember(dir, Some(&file), &source, &key, pending);
        if pending {
            crate::cloud_media::upload_later(
                app,
                crate::cloud_media::Upload {
                    file: file.to_string_lossy().into_owned(),
                    source: source.clone(),
                    size: meta.len(),
                    duration: number(part, "durationMs") / 1000.,
                    original_key: key.clone(),
                    upload_original: true,
                    proxy: None,
                    local: None,
                    remove_after: None,
                    name: Some(name),
                },
            );
        }
        let body = store::object(part);
        body.insert("mediaSource".into(), json!(source));
        body.insert("originalKey".into(), json!(key));
        let (weak, dir) = (Arc::downgrade(app), dir.to_owned());
        let path = file.to_string_lossy().into_owned();
        tokio::spawn(async move {
            // Finish when the upload lands or its job stops. A later handoff
            // checks the registry again if the app quits while sending.
            while let Some(app) = weak.upgrade() {
                if !app.cloud_media.uploading_now(&path) {
                    if crate::cloud_media::get_record(&app, &source)
                        .await
                        .is_ok_and(|r| {
                            crate::cloud_media::ready_original(r.as_ref()).as_deref()
                                == Some(key.as_str())
                        })
                    {
                        crate::script::streamed::landed(&app, &dir, &source, &key);
                    }
                    break;
                }
                drop(app);
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
        });
    }
    Ok(())
}

/// Makes an Edit project from script `id` and starts its import: the project's id.
pub async fn import_script(app: &Arc<App>, id: &str, asked: &Value) -> Result<String, String> {
    if !store::id_ok(id) {
        return Err("no such script".to_owned());
    }
    let data = crate::script::data_of(app);
    if app.script.working(id) {
        return Err("The script is still being worked on. Start the edit once it finishes.".into());
    }
    let failed_here = store::script_dir(&data, id)
        .ok()
        .filter(|dir| dir.join("script.json").is_file())
        .is_some_and(|dir| store::run_failed(&dir).is_some());
    let given = fetch_script(app, id).await?;
    if !store::written(&given) {
        return Err(if failed_here {
            "This script's build failed, so it isn't written yet. Build it again first."
        } else {
            "This script isn't written yet. Build it first."
        }
        .to_owned());
    }
    let channel_key = asked
        .get("channel")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .or_else(|| {
            given
                .get("channel")
                .and_then(Value::as_str)
                .filter(|key| !key.is_empty())
        })
        .map(str::to_owned);
    let channel = match &channel_key {
        Some(key) => Some(
            crate::channels::read(app, key)
                .await
                .map_err(|error| error.message)?,
        ),
        None => None,
    };
    let style = match &channel {
        Some(channel) => crate::channels::style_of(channel),
        None => style_of(text(&given, "kind")),
    };
    if let Some(channel) = &channel {
        if !crate::channels::token_carries(app, &[crate::channels::key_of(channel).to_owned()])
            .await
        {
            return Err(crate::channels::NOT_GIVEN.to_owned());
        }
    }
    let granted = app.store.signed.granted();
    if channel.is_none() && !crate::kinds::may_edit(style, granted.as_deref()) {
        return Err(crate::kinds::CANT_MAKE.to_owned());
    }
    let frame = match &channel {
        Some(channel) => crate::channels::frame_of(
            channel,
            asked.get("form").and_then(Value::as_str),
            Settings::default(),
        )
        .map_err(|error| error.message)?,
        None => Settings::default(),
    };
    let mut given = given;
    if let Ok(dir) = store::script_dir(&data, id) {
        if dir.join("script.json").is_file() && !app.script.working(id) {
            if crate::script::exact::waits(app, id) {
                return Err("The chosen footage is waiting for transcription credit. Edit will retry every 30 minutes.".into());
            }
            match crate::script::exact::refine(app, &dir).await {
                Err(error) if crate::script::exact::waits(app, id) => return Err(error),
                Ok(()) => given = store::read(&dir).map_err(|e| e.message)?,
                Err(error) => diag::warn(
                    "script",
                    &format!("{id}: starting with rough words: {error}"),
                ),
            }
        }
    }
    if let Ok(dir) = store::script_dir(&data, id) {
        folder_masters(app, &dir, &mut given).await?;
        crate::script::share_words::share(app, &dir, &given).await;
    }
    let parsed = to_parsed(&given, &read_cases(app, &given).await?)?;
    let count = parsed.blocks.len();
    let title = text(&given, "title").to_owned();
    let compilation = asked.get("compilation").and_then(Value::as_bool);
    let hold = asked.get("hold") == Some(&Value::Bool(true));
    // Kept with the project before its import starts, so an edit is never made without the message that starts it.
    let prompt = asked
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|prompt| !prompt.is_empty())
        .map(str::to_owned);
    let (maker, name, script) = (Arc::clone(app), title.clone(), id.to_owned());
    let project = crate::routes::blocking(move || -> Result<String, String> {
        let live = maker.store.create_as(&name, style, frame, false)?;
        let project = live.project.id.clone();
        let made = channel_key.as_deref().map_or(Ok(()), |key| {
            crate::kinds::starting_on(key, || {
                maker.store.update(&project, "channel", |made| {
                    made.channel = Some(key.to_owned());
                    if let Some(compilation) = compilation {
                        made.compilation = Some(compilation);
                    }
                    Ok(())
                })
            })
            .map(|_| ())
        });
        let made = made.and_then(|()| {
            // A queued edit may import only once its requested hold is durable.
            // Install it before attaching the script or publishing that change.
            if hold {
                crate::project_script::hold(maker.store.home(), &project).map_err(|error| {
                    format!("Couldn't hold the narration for approval: {error}")
                })?;
            }
            maker
                .store
                .update(&project, "script", |made| {
                    crate::project_script::attach(
                        made,
                        &format!("{}{script}", crate::project_script::SCRIPT_SOURCE),
                        parsed,
                    );
                    Ok(())
                })
                .map(|_| ())
        });
        let made = made.and_then(|()| {
            prompt.as_deref().map_or(Ok(()), |prompt| {
                crate::local::give_first_prompt(maker.store.home(), &project, prompt)
                    .map_err(|error| format!("Couldn't keep the edit's first message: {error}"))
            })
        });
        if let Err(why) = made {
            // Refused (its channel's kinds rule): no untitled project left behind.
            maker.store.delete(&project);
            return Err(why);
        }
        carry_names(&maker, &script, &project);
        Ok(project)
    })
    .await
    .map_err(|error| error.message)??;
    crate::script::sync::link(app, id, &project, &given);
    crate::project_script::start(app, &project, false);
    let mut made = imports(app.store.home());
    made.insert(id.to_owned(), json!(project));
    write_atomic(
        &imports_file(app.store.home()),
        Value::Object(made).to_string().as_bytes(),
    )
    .map_err(|error| error.to_string())?;
    diag::info(
        "script",
        &format!("{title}: imported from script mode ({count} blocks)"),
    );
    Ok(project)
}

fn sorted(value: &Value) -> Response {
    (
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        crate::mcp::stable_stringify(value),
    )
        .into_response()
}

async fn list_route(State(app): State<Arc<App>>) -> Response {
    match list(&app).await {
        Ok(scripts) => sorted(&json!({"scripts": scripts})),
        Err(error) => bad(error).into_response(),
    }
}

async fn import_route(
    State(app): State<Arc<App>>,
    UrlPath(id): UrlPath<String>,
    bytes: Bytes,
) -> Response {
    let asked = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    match import_script(&app, &id, &asked).await {
        Ok(project) => sorted(&json!({"project": project})),
        Err(error) => bad(error).into_response(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn a_script_becomes_the_edits_blocks() {
        let hex = "a".repeat(64);
        let given = json!({
            "id": "s1", "title": "Case", "kind": "interrogation",
            "parts": [
                {"title": "one", "startMs": 0, "durationMs": 60_000, "mediaSource": format!("sha256:{hex}"), "originalKey": format!("edit/originals/sha256/{hex}/one.mp4")},
                {"title": "two", "startMs": 60_000, "durationMs": 60_000, "url": "https://drive.google.com/file/d/1AbCdEfGhIjKlMnOpQrStUvWxYz012345/view"},
            ],
            "clips": [
                {"id": "c1", "kind": "cut-in", "narration": "It began.", "notes": [{"id": "n1", "text": "photo here", "anchor": {"quote": "began"}}]},
                {"id": "c2", "startMs": 50_000, "endMs": 70_000},
            ],
        });
        let parsed = to_parsed(&given, &Cases::new()).unwrap();
        assert_eq!(parsed.blocks.len(), 3);
        let ScriptBlock::Narration {
            comments, origin, ..
        } = &parsed.blocks[0]
        else {
            panic!()
        };
        assert_eq!(comments[0].on.as_deref(), Some("began"));
        assert_eq!(origin.as_deref(), Some("c1"));
        let ScriptBlock::Footage {
            file,
            start,
            end,
            notes,
            label,
            ..
        } = &parsed.blocks[1]
        else {
            panic!()
        };
        assert_eq!(file, &format!("sha256:{hex}"));
        assert_eq!(
            (*start, *end, label.as_str()),
            (50.0, 60.0, "00:50 - 01:00")
        );
        assert_eq!(
            notes[0],
            format!("Shared original: edit/originals/sha256/{hex}/one.mp4")
        );
        let ScriptBlock::Footage {
            file, start, end, ..
        } = &parsed.blocks[2]
        else {
            panic!()
        };
        assert_eq!(file, "1AbCdEfGhIjKlMnOpQrStUvWxYz012345");
        assert_eq!((*start, *end), (0.0, 10.0));
        assert!(to_parsed(&json!({"title": "x", "clips": []}), &Cases::new()).is_err());
        assert_eq!(style_of("foia"), Style::Bodycam);
    }

    const SOURCE: &str = "https://youtu.be/dslLBsHkVzE";
    const DOC: &str = "https://docs.google.com/document/d/1EarlierScriptAbcdef/edit";

    fn compilation(reuse: &Value) -> Value {
        json!({ "id": "comp", "title": "Compilation", "sourceUrl": SOURCE, "sourceKind": "compilation",
            "clips": [
                { "id": "c1", "startMs": 0, "endMs": 5000 },
                { "id": "c2", "startMs": 0, "endMs": 3000, "kind": "cut-in", "narration": "In another case…", "reuse": reuse["url"] },
            ],
            "reuses": [reuse] })
    }

    #[test]
    fn a_reused_doc_brings_its_whole_script_in_after_its_transition_as_written() {
        let original = "https://drive.google.com/file/d/1OriginalFootageAbcdef/view";
        let script = format!("Earlier case\n\n(00:12 - 00:18) <{original}>\n\nThe finished words must stay exactly as written.\n\n(01:23 - 01:29) <{original}>");
        let given = compilation(
            &json!({ "url": DOC, "after": 1, "script": DOC, "scriptTitle": "Earlier case", "scriptText": script }),
        );
        let parsed = to_parsed(&given, &Cases::new()).unwrap();
        let said: Vec<String> = parsed
            .blocks
            .iter()
            .map(|block| match block {
                ScriptBlock::Footage {
                    file, start, end, ..
                } => format!("{file} {start} {end}"),
                ScriptBlock::Narration { text, .. } => text.clone(),
            })
            .collect();
        assert_eq!(
            said,
            [
                "youtube:dslLBsHkVzE 0 5",
                "In another case…",
                "1OriginalFootageAbcdef 12 18",
                "The finished words must stay exactly as written.",
                "1OriginalFootageAbcdef 83 89",
            ]
        );
        for block in &parsed.blocks[2..] {
            let (ScriptBlock::Footage { notes, .. } | ScriptBlock::Narration { notes, .. }) = block;
            assert!(notes
                .iter()
                .any(|note| note.starts_with(preview::REUSED_SCRIPT_NOTE)));
        }
    }

    #[test]
    fn a_reused_video_plays_whole_and_a_doc_never_falls_back_to_its_summary() {
        let whole = to_parsed(
            &compilation(&json!({ "url": SOURCE, "after": 1 })),
            &Cases::new(),
        )
        .unwrap();
        let Some(ScriptBlock::Footage { file, label, .. }) = whole.blocks.last() else {
            panic!()
        };
        assert_eq!(
            (file.as_str(), label.as_str()),
            ("youtube:dslLBsHkVzE", preview::REUSE)
        );
        let unread = compilation(&json!({ "url": DOC, "after": 1, "narration": "A summary." }));
        assert!(to_parsed(&unread, &Cases::new())
            .unwrap_err()
            .contains("complete linked script text"));
        // Read again from the Doc, as an older script's is.
        let read = preview::parse(&format!("<html><body><p><a href=\"{SOURCE}\">00:01 - 00:03</a></p><p>Keep the original words.</p></body></html>"));
        let parsed = to_parsed(&unread, &Cases::from([(DOC.to_owned(), read)])).unwrap();
        let Some(ScriptBlock::Narration { text, .. }) = parsed.blocks.last() else {
            panic!()
        };
        assert_eq!(text, "Keep the original words.");
    }

    #[test]
    fn a_case_on_an_earlier_card_is_its_selected_part_of_that_script() {
        let card = "https://trello.com/c/AbCd1234/earlier-compilation";
        let given = compilation(
            &json!({ "url": card, "after": 1, "script": DOC, "scriptText": format!("(00:12 - 00:18) <{SOURCE}>\nKeep this selected case's words.") }),
        );
        let parsed = to_parsed(&given, &Cases::new()).unwrap();
        let Some(ScriptBlock::Narration { text, .. }) = parsed.blocks.last() else {
            panic!()
        };
        assert_eq!(text, "Keep this selected case's words.");
    }
}
