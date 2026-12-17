//! Which voice spoke each narration take (take_voice.ts, #45). A cut-in's voice-over Edit speaks keeps the voice that
//! read it on its media (`Media::spoken_by`: the voice's id and name, the model, when it was made), so the team, the
//! agent and the `edit` command can tell a video is in its channel's voice now.
//!
//!   GET /api/host/projects/{id}/narration   {channel_voice, cut_ins: [{cut_in, text, clip, media, start, voice,
//!                                           spoken_by, mismatch}]}
//!
//! A take with no record (made before records, or brought in) is an "unknown voice", never flagged: speaking it again
//! costs credits on a guess. The first time a project is read its takes are looked for among this machine's voice-over
//! projects (voice.rs, `<home>/voice`), whose every take kept its voice: the same file there gives its record, saved
//! as Edit's own background work (a read never takes a cloud project's lock; refused, it's kept for the next read). A
//! recording of the team's (not one of Edit's takes) is a "recording". The takes' voices aren't written back into a
//! script's cut-ins here: the media keeps the record.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use edit_core::{ClipContent, Media, MediaKind, Project, ScriptBlock, SpokenBy};
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{json, Value};

use crate::http::error::{not_found, ApiResult};
use crate::voice::{Take, Voices};
use crate::{diag, App};

/// Edit's own takes, as a voice-over's send names them ("<project> (voice-over) - Cut-in 3 (t17…).mp3").
static EDITS_TAKE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"\((?:voice-over|case [^)]*)\) - (?:Cut-in|Added case line) \d+").ok()
});

/// Projects whose takes were looked for since the server started, and records found whose save was refused.
static FILLED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
static FOUND: LazyLock<Mutex<HashMap<String, HashMap<String, SpokenBy>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn routes() -> Router<Arc<App>> {
    Router::new().route("/api/host/projects/{id}/narration", get(narration))
}

fn edits_take(name: &str) -> bool {
    EDITS_TAKE
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(name))
}

/// Whether `media` is one of Edit's spoken takes (with a record or not).
pub fn is_take(media: &Media) -> bool {
    media.spoken_by.is_some() || edits_take(&media.name)
}

/// The record of a voice-over project's take.
pub fn record_of(take: &Take, name: Option<&str>) -> SpokenBy {
    SpokenBy {
        voice_id: take.settings.voice_id.clone().unwrap_or_default(),
        voice_name: name
            .map(str::to_owned)
            .or_else(|| take.settings.voice_name.clone())
            .filter(|name| !name.is_empty()),
        model: take.settings.model_id.clone(),
        made_ms: take.created_ms,
    }
}

/// The voice a channel's project should be narrated in: its channel's narrator, when it narrates with a voice.
pub fn channel_voice(app: &App, project: &Project) -> Option<(String, String)> {
    let channel = app.channels.channel_of(project.channel.as_deref())?;
    let narration = channel.get("narration")?;
    if narration.get("kind").and_then(Value::as_str) != Some("voice") {
        return None;
    }
    Some((
        narration.get("id").and_then(Value::as_str)?.to_owned(),
        narration
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
    ))
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// "Nov 23, 2026", as `toLocaleDateString("en-US", {month: "short", day: "numeric", year: "numeric"})` says it (UTC).
fn day_of(ms: u64) -> String {
    let days = i64::try_from(ms / 86_400_000).unwrap_or(0);
    // Civil from days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let name = usize::try_from(month - 1)
        .ok()
        .and_then(|at| MONTHS.get(at))
        .copied()
        .unwrap_or("");
    format!("{name} {day}, {year}")
}

/// "Sphe's voice · eleven_v4 · Nov 23, 2026", "unknown voice", "recording", "no voice-over".
pub fn said(media: Option<&Media>) -> String {
    let Some(media) = media else {
        return "no voice-over".to_owned();
    };
    let Some(by) = &media.spoken_by else {
        return if is_take(media) {
            "unknown voice".to_owned()
        } else {
            "recording".to_owned()
        };
    };
    let mut parts = vec![by.voice_name.clone().unwrap_or_else(|| by.voice_id.clone())];
    if !by.model.is_empty() {
        parts.push(by.model.clone());
    }
    if by.made_ms > 0 {
        parts.push(day_of(by.made_ms));
    }
    parts.retain(|part| !part.is_empty());
    parts.join(" · ")
}

/// Each cut-in of the script, numbered as revoice_cut_in numbers them, and the voice of the take it plays.
pub fn cut_in_voices(project: &Project, wanted: Option<&(String, String)>) -> Vec<Value> {
    let Some(script) = &project.script else {
        return Vec::new();
    };
    script
        .blocks
        .iter()
        .filter_map(|block| match block {
            ScriptBlock::Narration {
                text, voiceover, ..
            } => Some((text, voiceover)),
            ScriptBlock::Footage { .. } => None,
        })
        .enumerate()
        .map(|(index, (text, voiceover))| {
            let clip = voiceover.as_deref().and_then(|id| project.clip(id));
            let media = clip.and_then(|clip| match &clip.content {
                ClipContent::Audio { media, .. } => project.media(media),
                _ => None,
            });
            let by = media.and_then(|media| media.spoken_by.clone());
            let mismatch = match (wanted, &by) {
                (Some((id, _)), Some(by)) => by.voice_id != *id,
                _ => false,
            };
            json!({
                "cut_in": index + 1,
                "text": text,
                "clip": clip.map(|clip| clip.id.clone()),
                "media": media.map(|media| media.id.clone()),
                "start": clip.map(|clip| clip.start),
                "voice": said(media),
                "spoken_by": by,
                "mismatch": mismatch,
            })
        })
        .collect()
}

/// Takes with no record yet looked for once among this machine's voice-over projects of the project: a take there
/// whose file is the same (its size, then its bytes) gives its record. Never fails what asked.
pub async fn fill(app: &Arc<App>, id: &str) {
    if FILLED.lock().contains(id) {
        return;
    }
    let (worker, project) = (Arc::clone(app), id.to_owned());
    let done = tokio::task::spawn_blocking(move || look_for(&worker, &project))
        .await
        .unwrap_or(false);
    if done {
        FILLED.lock().insert(id.to_owned());
    }
}

/// `fill`'s look (blocking); whether it's done (false: the project isn't loaded here, or its save was refused).
fn look_for(app: &App, id: &str) -> bool {
    let Some(live) = app.store.get(id) else {
        return false;
    };
    let project = &live.project;
    let unknown: Vec<&Media> = project
        .media
        .iter()
        .filter(|media| {
            media.kind == MediaKind::Audio && media.spoken_by.is_none() && edits_take(&media.name)
        })
        .collect();
    if unknown.is_empty() {
        FOUND.lock().remove(id);
        return true;
    }
    let before = FOUND.lock().get(id).cloned();
    if let Some(before) = before {
        let kept: HashMap<String, SpokenBy> = before
            .into_iter()
            .filter(|(media, _)| unknown.iter().any(|one| one.id == *media))
            .collect();
        return save(app, id, kept);
    }
    let voices = Voices::of(app);
    let mut takes: Vec<(std::path::PathBuf, Take)> = Vec::new();
    for voice in voices.list() {
        if voice.source.as_deref() != Some(id) {
            continue;
        }
        for line in &voice.lines {
            for take in &line.takes {
                if let Ok(path) = voices.take_path(&voice.id, &take.id) {
                    takes.push((path, take.clone()));
                }
            }
        }
    }
    if takes.is_empty() {
        return true;
    }
    let wanted = channel_voice(app, project);
    let size_of = |path: &std::path::Path| std::fs::metadata(path).map_or(0, |meta| meta.len());
    let mut records = HashMap::new();
    for media in unknown {
        let size = size_of(std::path::Path::new(&media.path));
        if size == 0 {
            continue;
        }
        for (path, take) in &takes {
            if size_of(path) != size {
                continue;
            }
            let (Ok(a), Ok(b)) = (std::fs::read(&media.path), std::fs::read(path)) else {
                continue;
            };
            if a != b {
                continue;
            }
            let name = wanted
                .as_ref()
                .filter(|(voice, _)| take.settings.voice_id.as_deref() == Some(voice.as_str()))
                .map(|(_, name)| name.as_str());
            records.insert(media.id.clone(), record_of(take, name));
            break;
        }
    }
    save(app, id, records)
}

/// Found records saved as Edit's own background work: refused, they're kept for the next read (false: not done).
fn save(app: &App, id: &str, records: HashMap<String, SpokenBy>) -> bool {
    if records.is_empty() {
        FOUND.lock().remove(id);
        return true;
    }
    let count = records.len();
    let kept = records.clone();
    let saved = app.store.update(id, "voice", move |project| {
        for (media, record) in kept {
            if let Some(one) = project.media.iter_mut().find(|one| one.id == media) {
                one.spoken_by = Some(record);
            }
        }
        Ok(())
    });
    let words = if count == 1 { "take's" } else { "takes'" };
    match saved {
        Ok(_) => {
            FOUND.lock().remove(id);
            diag::info(
                "voice",
                &format!("{id}: {count} {words} voice found among its voice-overs"),
            );
            true
        }
        Err(error) => {
            let first = FOUND.lock().insert(id.to_owned(), records).is_none();
            if first {
                diag::info(
                    "voice",
                    &format!("{id}: {count} {words} voice found, saved once it's worked on here: {error}"),
                );
            }
            false
        }
    }
}

async fn narration(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    if app.store.get(&id).is_none() {
        return Err(not_found("no such project"));
    }
    // Its channel's voice as the channel says it now (bounded), and its takes' voices looked for once.
    crate::channels::refresh(&app).await;
    fill(&app, &id).await;
    let live = app
        .store
        .get(&id)
        .ok_or_else(|| not_found("no such project"))?;
    let wanted = channel_voice(&app, &live.project);
    Ok(Json(json!({
        "channel_voice": wanted.as_ref().map(|(id, name)| json!({ "id": id, "name": name })),
        "cut_ins": cut_in_voices(&live.project, wanted.as_ref()),
    }))
    .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_known_take_in_another_voice_is_a_mismatch() {
        let mut project = Project::new("id".into(), "example".into(), Default::default());
        let mut blocks = vec![];
        for (i, id) in ["old", "new", "unknown", "recording"].iter().enumerate() {
            let name = if *id == "recording" {
                "Narration take 4.wav"
            } else {
                "Case (voice-over) - Cut-in 1.mp3"
            };
            let by = match *id {
                "old" | "new" => {
                    Some(json!({"voice_id":id,"voice_name":id,"model":"eleven_v4","made_ms":0}))
                }
                _ => None,
            };
            project.media.push(serde_json::from_value(json!({"id":id,"name":name,"path":"/take.mp3","kind":"audio","duration":2,"has_audio":true,"spoken_by":by})).unwrap());
            let clip = format!("c-{id}");
            project.clips.push(serde_json::from_value(json!({"id":clip,"type":"audio","track":"a1","media":id,"start":90*i,"duration":60})).unwrap());
            blocks.push(json!({"kind":"narration","text":id,"voiceover":clip}));
        }
        project.script = Some(serde_json::from_value(json!({"blocks":blocks})).unwrap());
        let rows = cut_in_voices(&project, Some(&("new".into(), "New Voice".into())));
        assert_eq!(
            rows.iter()
                .map(|r| r["mismatch"].as_bool().unwrap())
                .collect::<Vec<_>>(),
            [true, false, false, false]
        );
        assert_eq!(
            rows.iter()
                .map(|r| r["voice"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "old · eleven_v4",
                "new · eleven_v4",
                "unknown voice",
                "recording"
            ]
        );
    }

    #[test]
    fn takes_and_days_are_named_as_the_page_names_them() {
        assert!(edits_take("1986 (voice-over) - Cut-in 3 (t17).mp3"));
        assert!(edits_take("Felons (case 2) - Added case line 1 (t2).mp3"));
        assert!(!edits_take("interview.wav"));
        assert_eq!(day_of(1_795_392_000_000), "Nov 23, 2026");
        assert_eq!(day_of(0), "Jan 1, 1970");
    }
}
