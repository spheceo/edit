//! A script from a YouTube video (script/imports.ts `fromYoutube`, the core of it): made at once and answered, shown
//! importing, then its footage brought in as it goes: the video to Edit's originals (streamed.rs), its 480p preview
//! made here from the copy, its words heard (speech.rs: Apple's on device, else Scribe), and the script ready with one
//! clip across the whole video. Each step says what it's doing in the progress list (`GET /api/writer/progress`,
//! `{id, title, stage, percent, detail, startedAt, movedAt}`); a failure is the script's error, and a delete stops
//! it. Drive folders, compilations and files from disk, and the first build an import is made with, are Slice 7b's to
//! add on top (`Writer::on_import_ready` hears each import that's ready).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::{json, Value};

use super::{can, media, speech, store, streamed};
use crate::files::now_ms;
use crate::http::error::{bad, ApiError, ApiResult};
use crate::{diag, App};

type Ready = Arc<dyn Fn(&App, &str) + Send + Sync>;

/// The imports running here.
#[derive(Default)]
pub struct Imports {
    progress: Mutex<BTreeMap<String, Value>>,
    stops: Mutex<HashMap<String, Arc<AtomicBool>>>,
    ready: Mutex<Vec<Ready>>,
}

impl Imports {
    /// Every import running now, as the page follows it.
    pub fn list(&self) -> Vec<Value> {
        self.progress.lock().values().cloned().collect()
    }

    /// Stops script `id`'s import, if one runs: false when none did.
    pub fn stop(&self, id: &str) -> bool {
        let stop = self.stops.lock().remove(id);
        self.progress.lock().remove(id);
        stop.is_some_and(|stop| {
            stop.store(true, Ordering::Release);
            diag::info(
                "writer",
                &format!(
                    "{}: its import stopped, as its script is deleted",
                    id.chars().take(8).collect::<String>()
                ),
            );
            true
        })
    }

    /// Hears each import that's ready (Slice 7b: its first build).
    pub fn on_ready(&self, listener: impl Fn(&App, &str) + Send + Sync + 'static) {
        self.ready.lock().push(Arc::new(listener));
    }

    fn stage(&self, id: &str, stage: &str, percent: u32) {
        if let Some(one) = self.progress.lock().get_mut(id) {
            let fields = store::object(one);
            fields.insert("stage".to_owned(), json!(stage));
            fields.insert("percent".to_owned(), json!(percent.min(100)));
            fields.insert("movedAt".to_owned(), json!(now_ms()));
        }
    }
}

impl super::Writer {
    /// Every import running here, as the page follows it.
    pub fn progress(&self) -> Vec<Value> {
        self.imports.list()
    }

    /// Stops script `id`'s import, if one runs.
    pub fn imports_stop(&self, id: &str) -> bool {
        let stopped = self.imports.stop(id);
        self.end_import(id);
        stopped
    }
}

/// `youtube.checkUrl`: one https YouTube video link.
pub fn check_url(raw: &str) -> Result<(), String> {
    let url = raw.trim();
    if url.is_empty()
        || url
            .chars()
            .any(|char| char.is_control() || char.is_whitespace())
    {
        return Err("Paste one YouTube link.".to_owned());
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return Err("Use an https YouTube link.".to_owned());
    };
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.split(':').next().unwrap_or("");
    let path = path.split('?').next().unwrap_or("");
    let ok = if ["www.youtube.com", "youtube.com", "m.youtube.com"].contains(&host) {
        path.starts_with("watch") || path.starts_with("shorts/")
    } else {
        host == "youtu.be" && !path.is_empty() && !path.contains('/')
    };
    if ok {
        Ok(())
    } else {
        Err("That is not a YouTube video link.".to_owned())
    }
}

fn given_title(body: &Value) -> Option<String> {
    let given: String = body
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .chars()
        .take(180)
        .collect();
    (!given.is_empty()).then_some(given)
}

/// `youtube.secure`: plain-http YouTube links made https, as YouTube itself serves them.
pub fn secure(text: &str) -> String {
    static HTTP: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)\bhttp://((?:www\.|m\.)?youtube\.com|youtu\.be)([/?#\s]|$)").ok()
    });
    match HTTP.as_ref() {
        Some(http) => http.replace_all(text, "https://$1$2").into_owned(),
        None => text.to_owned(),
    }
}

/// `addons.scriptsOf`: what a new script on a channel can be: a footage script, a commentary (`essay-script`), or
/// either when its setting is "both".
fn scripts_of(channel: &str) -> Vec<&'static str> {
    let lane = crate::addons::of_channel(channel, "script");
    match lane.iter().find(|one| one.name == "essay-script" && one.on) {
        None => vec!["footage"],
        Some(essay) if essay.settings.get("scripts") == Some(&json!("both")) => {
            vec!["footage", "commentary"]
        }
        Some(_) => vec!["commentary"],
    }
}

/// `addons.courtScripts`: a footage script made on the channel now is a courtroom case.
fn court_scripts(channel: &str) -> bool {
    crate::addons::of_channel(channel, "script")
        .iter()
        .any(|one| one.name == "court-script" && one.on)
}

/// Who a new script is by and for (routes.ts `madeOf`): a test one unless a person started it, and the channel it's
/// for when one's picked.
async fn made_of(app: &App, body: &Value) -> ApiResult<(bool, Option<String>, Option<String>)> {
    let test = body.get("person") != Some(&json!(true));
    let channel = match body.get("channel") {
        None | Some(Value::Null) => None,
        Some(Value::String(key)) if key.is_empty() => None,
        Some(Value::String(key)) => Some(crate::channels::active_channel(app, key).await?),
        Some(_) => return Err(bad("channel is a channel's key")),
    };
    let Some(found) = channel else {
        if !test {
            return Err(bad("Choose a channel for this script."));
        }
        return Ok((test, None, trello_of(body)));
    };
    let key = crate::channels::key_of(&found).to_owned();
    let title = found
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or(&key)
        .to_owned();
    if !crate::channels::token_carries(app, std::slice::from_ref(&key)).await {
        return Err(ApiError::new(
            axum::http::StatusCode::FORBIDDEN,
            format!("{title} isn't given to your account yet: ask an admin to give it to you on accounts.spheceo.com."),
        ));
    }
    if !scripts_of(&key).contains(&"footage") {
        return Err(bad(format!(
            "{title} writes commentaries, not scripts from a case's footage: paste the sources instead."
        )));
    }
    Ok((test, Some(key), trello_of(body)))
}

fn trello_of(body: &Value) -> Option<String> {
    body.get("trello")
        .and_then(Value::as_str)
        .filter(|card| !card.is_empty())
        .map(str::to_owned)
}

fn new_script(app: &App, title: &str, source_kind: &str, source_url: &str) -> Value {
    let now = now_ms();
    let mut script = json!({
        "id": crate::transcribe::uuid(),
        "title": title,
        "sourceKind": source_kind,
        "sourceUrl": source_url,
        "originalPath": "",
        "status": "processing",
        "stage": "reading",
        "progress": 5,
        "error": null,
        "durationMs": 0,
        "words": [],
        "clips": [],
        "overview": [],
        "parts": [],
        "notes": [],
        "kind": "interrogation",
        "revision": 1,
        "createdAt": now,
        "updatedAt": now,
        "proxyPath": null,
    });
    if let Some(who) = app
        .accounts
        .creator()
        .and_then(|who| serde_json::to_value(who).ok())
    {
        store::object(&mut script).insert("createdBy".to_owned(), who);
    }
    script
}

/// A script from the YouTube video `body.url`: made and answered at once, imported in the background.
pub async fn from_youtube(app: &Arc<App>, body: &Value) -> ApiResult<Value> {
    let (test, channel, trello) = made_of(app, body).await?;
    let url = secure(body.get("url").and_then(Value::as_str).unwrap_or("").trim());
    check_url(&url).map_err(bad)?;
    let mut script = new_script(
        app,
        &given_title(body).unwrap_or_else(|| "YouTube video".to_owned()),
        "youtube",
        &url,
    );
    let given = app.store.signed.granted();
    {
        let fields = store::object(&mut script);
        if let Some(note) = body.get("build").and_then(Value::as_str) {
            fields.insert(
                "firstBuild".to_owned(),
                json!({"note": note.trim().chars().take(4_000).collect::<String>()}),
            );
        }
        // A channel's script has no kind, unless its add-on makes its scripts courtroom cases.
        if let Some(channel) = &channel {
            fields.insert("channel".to_owned(), json!(channel));
            if court_scripts(channel) {
                fields.insert("kind".to_owned(), json!("courtroom"));
            } else {
                fields.remove("kind");
            }
        }
        if let Some(trello) = &trello {
            fields.insert("trello".to_owned(), json!(trello));
        }
    }
    if channel.is_none() {
        let kind = match body.get("kind").and_then(Value::as_str) {
            Some(kind) => kind.to_owned(),
            None => can::first_single_kind(given.as_deref())
                .map_err(bad)?
                .to_owned(),
        };
        can::require_kind(&script, &kind, given.as_deref()).map_err(bad)?;
        store::object(&mut script).insert("kind".to_owned(), json!(kind));
    }
    let id = store::text(&script, "id").to_owned();
    let data = super::data_of(app);
    let dir = store::script_dir(&data, &id)?;
    std::fs::create_dir_all(&dir).map_err(|error| bad(error.to_string()))?;
    app.writer.write(&dir, &script)?;
    if test {
        store::write_test(&dir, true, false)?;
    }
    let stop = Arc::new(AtomicBool::new(false));
    app.writer.begin_import(&id);
    app.writer
        .imports
        .stops
        .lock()
        .insert(id.clone(), Arc::clone(&stop));
    app.writer.imports.progress.lock().insert(
        id.clone(),
        json!({"id": id, "title": store::text(&script, "title"), "stage": "Reading the video", "percent": 5, "detail": "", "startedAt": now_ms(), "movedAt": now_ms()}),
    );
    diag::info(
        "writer",
        &format!(
            "{}: importing {url}",
            super::cloud::named(&id, store::text(&script, "title"))
        ),
    );
    let (app_run, script_run) = (Arc::clone(app), script.clone());
    tokio::spawn(async move {
        let id = store::text(&script_run, "id").to_owned();
        let ran = run(&app_run, &dir, script_run, &stop).await;
        app_run.writer.imports.stops.lock().remove(&id);
        app_run.writer.imports.progress.lock().remove(&id);
        app_run.writer.end_import(&id);
        if stop.load(Ordering::Acquire) {
            return;
        }
        match ran {
            Ok(()) => {
                let listeners: Vec<Ready> = app_run.writer.imports.ready.lock().clone();
                for listener in listeners {
                    listener(&app_run, &id);
                }
            }
            Err(error) => {
                diag::error(
                    "writer",
                    &format!(
                        "{}: its import failed: {error}",
                        super::cloud::named(&id, "")
                    ),
                );
                let _ = app_run.writer.update(
                    &dir,
                    |script| {
                        let fields = store::object(script);
                        fields.insert("status".to_owned(), json!("error"));
                        fields.insert("error".to_owned(), json!(error));
                        fields.remove("stage");
                    },
                    true,
                );
            }
        }
    });
    Ok(script)
}

fn stopped(stop: &AtomicBool) -> Result<(), String> {
    if stop.load(Ordering::Acquire) {
        Err(super::jobs::STOPPED.to_owned())
    } else {
        Ok(())
    }
}

/// The import's steps: the video, its preview, its words.
async fn run(
    app: &Arc<App>,
    dir: &Path,
    script: Value,
    stop: &Arc<AtomicBool>,
) -> Result<(), String> {
    let id = store::text(&script, "id").to_owned();
    let url = store::text(&script, "sourceUrl").to_owned();
    let imports = &app.writer.imports;
    imports.stage(&id, "Downloading the video", 10);
    let shown: Arc<dyn Fn(u32) + Send + Sync> = {
        let app = Arc::clone(app);
        let id = id.clone();
        Arc::new(move |percent| {
            app.writer.imports.stage(
                &id,
                &format!("Downloading the video · {percent}%"),
                10 + percent / 2,
            )
        })
    };
    let original = streamed::from_youtube(app, dir, &url, Some(shown)).await?;
    stopped(stop)?;
    // The recording read from this Mac's copy, else from the cloud's.
    let recording: PathBuf = match &original.here {
        Some(here) => here.clone(),
        None => PathBuf::from(&original.url),
    };
    let found = media::streams(&recording).await?;
    if !found.video && !found.audio {
        return Err("That video has no picture or sound.".to_owned());
    }
    stopped(stop)?;
    imports.stage(&id, "Making the preview", 65);
    let proxy = store::proxy_path(dir);
    let partial = proxy.with_file_name(format!(
        ".proxy-making-{}.mp4",
        crate::transcribe::uuid()
            .chars()
            .take(8)
            .collect::<String>()
    ));
    let made = media::encode_proxy(
        &recording,
        &partial,
        found.duration_ms,
        Some(Arc::clone(stop)),
    )
    .await;
    if made.is_ok() {
        std::fs::rename(&partial, &proxy).map_err(|error| error.to_string())?;
    }
    let _ = std::fs::remove_file(&partial);
    made?;
    stopped(stop)?;
    let duration = media::streams(&proxy)
        .await
        .map_or(found.duration_ms, |made| made.duration_ms);
    imports.stage(&id, "Transcribing", 80);
    let target = dir.join("transcript").join("whole").join("transcript.json");
    let heard = if found.audio {
        speech::transcribe(app, &proxy, &target, duration, None)
            .await?
            .words
    } else {
        Vec::new()
    };
    stopped(stop)?;
    let words: Vec<Value> = heard
        .iter()
        .enumerate()
        .map(|(at, word)| {
            json!({
                "id": format!("w{at:05}"),
                "text": word.text,
                "startMs": (word.start * 1000.0).round(),
                "endMs": (word.end * 1000.0).round(),
                "speaker": word.speaker,
            })
        })
        .collect();
    let rough = heard.is_empty()
        || crate::transcribe::Transcript::read(&target)
            .is_some_and(|kept| kept.model == speech::MODEL);
    let original_path = original.here.as_ref().map_or_else(
        || proxy.to_string_lossy().into_owned(),
        |here| here.to_string_lossy().into_owned(),
    );
    app.writer
        .update(
            dir,
            |script| {
                let fields = store::object(script);
                fields.insert("status".to_owned(), json!("ready"));
                fields.remove("stage");
                fields.insert("progress".to_owned(), json!(100));
                fields.insert("error".to_owned(), Value::Null);
                fields.insert("durationMs".to_owned(), json!(duration));
                fields.insert("originalPath".to_owned(), json!(original_path));
                fields.insert("words".to_owned(), json!(words));
                fields.insert(
                    "clips".to_owned(),
                    json!([{"id": crate::transcribe::uuid(), "startMs": 0, "endMs": duration}]),
                );
                if rough {
                    fields.insert("rough".to_owned(), json!(true));
                }
            },
            false,
        )
        .map_err(|error| error.message)?;
    imports.stage(&id, "Ready", 100);
    diag::info(
        "writer",
        &format!(
            "{}: imported ({} words)",
            super::cloud::named(&id, ""),
            heard.len()
        ),
    );
    // The preview goes to the cloud beside the rounds.
    super::cloud::send_now(app, &super::data_of(app), &id, "proxy.mp4");
    Ok(())
}
