//! Writer's scripts into Edit (writer_handoff.ts): `GET /api/writer/handoff` lists Writer's scripts in the cloud
//! (newest first, those sent to Edit first, each with the Edit project made from it here), and
//! `POST /api/writer/handoff/{id}/import` makes an Edit project from one and starts its script import
//! (`script_import`): its footage found or fetched, cut, laid out and voiced.
//!
//! Writer's footage script is clips in play order on one clock: footage ranges of the source (`startMs`/`endMs`),
//! and cut-ins holding a narration paragraph. A Drive folder's recordings are joined on that clock, `parts` saying
//! where each starts and its link (or its shared original, `sha256:<hex>` with its key in Edit's originals); a footage
//! clip across two recordings plays as one range of each. A clip's notes are the producer's comments for the editor:
//! the edit's blocks keep them as `comments`, each on the words it's about. A commentary's draft comes over as its
//! narration and excerpts in order.
//!
//! Which script became which project here is kept in `<home>/writer-imports.json` (`{scriptId: projectId}`), and
//! Script mode's `GET .../edit` answers from it. The script's case names come with it (`research/<project>/
//! names.json`). Not here (yet): a reused case's Doc read in, a Drive folder's recordings sent up first, the channel
//! token's check for a channel given since sign-in, and the script's research reports carried over.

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
use crate::writer::preview::{self, Parsed};
use crate::writer::store;
use crate::{diag, App};

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/writer/handoff", get(list_route))
        .route("/api/writer/handoff/{id}/import", post(import_route))
}

/// Script mode's "which project did this script become" answers from the handoff's record.
pub fn register(app: &Arc<App>) {
    app.writer
        .set_edit_project(|app, id| project_for(app, id).map_or(Value::Null, Value::String));
}

fn imports_file(home: &Path) -> PathBuf {
    home.join("writer-imports.json")
}

fn imports(home: &Path) -> Map<String, Value> {
    std::fs::read_to_string(imports_file(home))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

/// Forgets that any Writer script became project `project` here (`edit script detach`, #195): Script mode no longer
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
        .filter(|project| app.store.get(project).is_some())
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

/// The house style a Writer script's kind edits in.
pub fn style_of(kind: &str) -> Style {
    match kind {
        "commentary" => Style::Commentary,
        "courtroom" => Style::Courtroom,
        "foia" => Style::Bodycam,
        _ => Style::Interrogation,
    }
}

fn is_commentary(given: &Value) -> bool {
    text(given, "sourceKind") == "commentary"
        || given.get("commentary").is_some_and(|one| !one.is_null())
}

/// The style of the edit made from `given` (its channel's, unless it's a commentary).
pub fn script_style(given: &Value) -> Style {
    if is_commentary(given) {
        Style::Commentary
    } else {
        style_of(text(given, "kind"))
    }
}

fn mmss(seconds: f64) -> String {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let whole = seconds.round().max(0.0) as u64;
    format!("{:02}:{:02}", whole / 60, whole % 60)
}

/// A commentary's draft as the edit's blocks: its order, citations, verification asks and the producer's notes.
pub fn commentary_parsed(given: &Value) -> Result<Parsed, String> {
    let draft = given
        .pointer("/commentary/draft")
        .filter(|draft| !draft.is_null())
        .ok_or("this commentary script has no finished draft yet")?;
    let mut blocks = Vec::new();
    let footage =
        |one: &Value, notes: &[String], blocks: &mut Vec<ScriptBlock>| -> Result<(), String> {
            let link = text(one, "link");
            let (start, end) = (number(one, "startMs"), number(one, "endMs"));
            let file = preview::footage_file(link)
                .filter(|_| start >= 0.0 && end > start)
                .ok_or_else(|| {
                    format!(
                        "invalid commentary excerpt: {}",
                        Some(text(one, "video"))
                            .filter(|video| !video.is_empty())
                            .unwrap_or(link)
                    )
                })?;
            let quote = text(one, "quote");
            let mut notes = notes.to_vec();
            notes.push(
                format!(
                    "Source: {} {} {link}",
                    text(one, "source"),
                    text(one, "video")
                )
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            );
            if !quote.is_empty() {
                notes.push(format!(
                    "Expected words (verify against the recording): {quote}"
                ));
            }
            if !text(one, "verify").is_empty() {
                notes.push(format!("Verify: {}", text(one, "verify")));
            }
            blocks.push(ScriptBlock::Footage {
                url: link.to_owned(),
                file,
                start: start / 1000.0,
                end: end / 1000.0,
                label: format!("{} - {}", mmss(start / 1000.0), mmss(end / 1000.0)),
                notes,
                comments: Vec::new(),
                media: None,
                media_start: None,
                words: preview::quote_cue(quote),
                cut: None,
                clip: None,
                origin: None,
            });
            Ok(())
        };
    for one in draft
        .get("open")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        footage(one, &["Chapter: Cold open".to_owned()], &mut blocks)?;
    }
    for section in draft
        .get("sections")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        for paragraph in section
            .get("paragraphs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let mut notes = vec![format!("Chapter: {}", text(section, "heading"))];
            if !text(paragraph, "id").is_empty() {
                notes.push(format!("Writer paragraph: {}", text(paragraph, "id")));
            }
            if !text(paragraph, "note").trim().is_empty() {
                notes.push(text(paragraph, "note").trim().to_owned());
            }
            for mark in paragraph
                .get("marks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                notes.push(format!("At “{}”: {}", text(mark, "on"), text(mark, "line")));
            }
            for piece in paragraph
                .get("pieces")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if text(piece, "kind") == "say" {
                    let said = text(piece, "text").trim();
                    if !said.is_empty() {
                        blocks.push(ScriptBlock::Narration {
                            text: said.to_owned(),
                            notes: notes.clone(),
                            comments: Vec::new(),
                            clip: None,
                            voiceover: None,
                            origin: None,
                        });
                    }
                } else {
                    footage(piece, &notes, &mut blocks)?;
                }
            }
        }
    }
    if blocks.is_empty() {
        return Err("this commentary draft is empty".to_owned());
    }
    Ok(Parsed {
        title: text(given, "title").to_owned(),
        blocks,
        ..Parsed::default()
    })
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
                "its footage ({}) is only on the computer that imported it: import it in Writer from Drive or YouTube to hand it over",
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
            .ok_or_else(|| format!("\"{title}\" has no Drive or YouTube link: import it in Writer from Drive or YouTube to hand it over"))?;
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

/// A Writer script as Edit's script blocks, or why it can't come over.
pub fn to_parsed(given: &Value) -> Result<Parsed, String> {
    if is_commentary(given) {
        return commentary_parsed(given);
    }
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
                let file = preview::footage_file(reuse).ok_or_else(|| {
                    format!("The reused case {reuse} is a script, which this server doesn't read in yet: hand it over from the Bun server, or reuse its video")
                })?;
                blocks.push(ScriptBlock::Footage {
                    url: reuse.to_owned(),
                    file,
                    start: 0.0,
                    end: 1.0,
                    label: preview::REUSE.to_owned(),
                    notes: vec![format!("Reuse: {reuse}")],
                    comments: Vec::new(),
                    media: None,
                    media_start: None,
                    words: None,
                    cut: None,
                    clip: None,
                    origin: None,
                });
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
        return Err("A reused case has no transition on the Writer timeline. Build the compilation in Writer before importing it.".to_owned());
    }
    if !blocks
        .iter()
        .any(|block| matches!(block, ScriptBlock::Footage { .. }))
    {
        return Err("it has no footage ranges yet: build the script in Writer first".to_owned());
    }
    Ok(Parsed {
        title: text(given, "title").to_owned(),
        blocks,
        ..Parsed::default()
    })
}

/// Writer's scripts in the cloud, those sent to Edit first, newest first; deleted ones left out.
pub async fn list(app: &Arc<App>) -> Result<Vec<Value>, String> {
    if !app.relay.cloud_enabled() {
        return Err("Writer's scripts need Edit's cloud (the relay token)".to_owned());
    }
    let data = crate::writer::data_of(app);
    let rows = crate::writer::cloud::cloud_scripts(app, &data)
        .await
        .map_err(|problem| problem.message)?;
    let made = imports(app.store.home());
    let gone = crate::writer::cloud::being_deleted(&data);
    let mut out: Vec<Value> = rows
        .iter()
        .filter(|row| row.get("deletedAt").is_none_or(Value::is_null))
        .filter(|row| !gone.contains(text(row, "scriptId")))
        .filter(|row| !text(row, "scriptId").is_empty())
        .map(|row| {
            let id = text(row, "scriptId");
            let summary = row.get("summary").cloned().unwrap_or_else(|| json!({}));
            let kind = text(&summary, "kind");
            let style = if text(&summary, "sourceKind") == "commentary" {
                json!("commentary")
            } else if kind.is_empty() {
                Value::Null
            } else {
                json!(crate::kinds::style_name(style_of(kind)))
            };
            let built_at = summary.get("builtAt").filter(|at| at.is_number()).cloned();
            let written = number(&summary, "cutInCount") > 0.0 || number(&summary, "draftWords") > 0.0 || built_at.is_some();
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
                "handoff": handoff,
                "project": made.get(id).and_then(Value::as_str).filter(|project| app.store.get(project).is_some()),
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
    let data = crate::writer::data_of(app);
    if let Ok(dir) = store::script_dir(&data, id) {
        if dir.join("script.json").is_file() {
            if let Ok(script) = store::read(&dir) {
                return Ok(script);
            }
        }
    }
    let row = match crate::writer::cloud::convex(
        app,
        "query",
        "writer:getScript",
        json!({"scriptId": id}),
    )
    .await
    .map_err(|problem| problem.message)?
    {
        crate::writer::cloud::Answer::Ok(row) => row,
        crate::writer::cloud::Answer::Refused { code, .. } => {
            return Err(format!("Writer's cloud refused the script ({code})"))
        }
    };
    let key = row
        .get("bodyKey")
        .and_then(Value::as_str)
        .ok_or("no such script in Writer's cloud")?;
    let url = crate::writer::cloud::presign(app, key, "GET")
        .await
        .map_err(|problem| problem.message)?;
    let answer = app.relay.http().get(url).send().await.map_err(|error| {
        format!(
            "Writer's script didn't download: {}",
            crate::service::words(&error)
        )
    })?;
    if !answer.status().is_success() {
        return Err(format!(
            "Writer's script didn't download (HTTP {})",
            answer.status().as_u16()
        ));
    }
    let bytes = answer
        .bytes()
        .await
        .map_err(|error| crate::service::words(&error))?;
    serde_json::from_slice(&bytes)
        .map_err(|_| "Writer's script in the cloud isn't readable".to_owned())
}

/// The script's case names go to the edit with it, so the edit neither searches nor asks for them again.
fn carry_names(app: &App, script: &str, project: &str) {
    let data = crate::writer::data_of(app);
    let Ok(dir) = store::script_dir(&data, script) else {
        return;
    };
    let Some(names) = std::fs::read_to_string(dir.join("names.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|kept| kept.get("names").cloned())
        .filter(|names| names.as_array().is_some_and(|names| !names.is_empty()))
    else {
        return;
    };
    let folder = crate::research::dir(app.store.home(), project);
    let ours = folder.join("names.json");
    if ours.exists() || std::fs::create_dir_all(&folder).is_err() {
        return;
    }
    if write_atomic(&ours, json!({"names": names}).to_string().as_bytes()).is_ok() {
        diag::info(
            "script",
            &format!("{project}: the script's case names came along"),
        );
    }
}

/// Makes an Edit project from Writer script `id` and starts its import: the project's id.
pub async fn import_script(app: &Arc<App>, id: &str, asked: &Value) -> Result<String, String> {
    if !store::id_ok(id) {
        return Err("no such script".to_owned());
    }
    let data = crate::writer::data_of(app);
    let failed_here = store::script_dir(&data, id)
        .ok()
        .filter(|dir| dir.join("script.json").is_file())
        .is_some_and(|dir| store::run_failed(&dir).is_some());
    let given = fetch_script(app, id).await?;
    let written = if is_commentary(&given) {
        given
            .pointer("/commentary/draft")
            .is_some_and(|draft| !draft.is_null())
    } else {
        store::written(&given)
    };
    if !written {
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
        Some(channel) if !is_commentary(&given) => crate::channels::style_of(channel),
        _ => script_style(&given),
    };
    let granted = app.store.signed.granted();
    if channel.is_none() && !crate::kinds::may_edit(style, granted.as_deref()) {
        return Err(crate::kinds::cant_make(&format!(
            "edit.{}",
            crate::kinds::style_name(style)
        )));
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
    let parsed = to_parsed(&given)?;
    let count = parsed.blocks.len();
    let title = text(&given, "title").to_owned();
    let compilation = asked.get("compilation").and_then(Value::as_bool);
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
            maker
                .store
                .update(&project, "script", |made| {
                    crate::project_script::attach(made, &format!("writer:{script}"), parsed);
                    Ok(())
                })
                .map(|_| ())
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
        &format!("{title}: imported from Writer ({count} blocks)"),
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
    fn a_writer_script_becomes_the_edits_blocks() {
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
        let parsed = to_parsed(&given).unwrap();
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
        assert!(to_parsed(&json!({"title": "x", "clips": []})).is_err());
        assert_eq!(style_of("foia"), Style::Bodycam);
    }
}
