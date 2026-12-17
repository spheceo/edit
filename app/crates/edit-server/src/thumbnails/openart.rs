//! OpenArt, for thumbnails' pictures (thumbnails/openart.ts): its MCP server on the team's accounts (ACCOUNTS, ours
//! to add in code, never the person's), always through the relay, which holds each one's sign-in (POST
//! /v1/openart/mcp forwards OpenArt's MCP server with the team's token; account n is /v1/openart/<n>/mcp). The model
//! list and forms, a picture made from a prompt and the pictures it's given (uploaded to OpenArt first), waited on
//! until it's done, and its bytes.
//!
//! Which account makes a picture is Edit's call, never the person's (Sphe, Nov 30): each account's credits are read
//! (a minute old at most, read again after each picture) and pictures stay on the one in use until it can't afford
//! the picture's model or another has SWITCH_WHEN times its credits (`pick`), so close balances never flip-flop. A
//! picture refused for credit is asked once more on another that can afford it; a picture already paid for is
//! picked up on the account it was asked on (`<home>/openart-pending.json`, a day at most), never paid for twice.
//! The old per-Mac choice (`<home>/openart-account.json`) is gone, its file removed on start.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::team_turn::Stop;
use crate::{diag, App};

const PROTOCOL: &str = "2025-06-18";

/// One of the team's OpenArt accounts: its sign-in lives on the relay, at its own route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Account {
    pub id: &'static str,
    pub name: &'static str,
    pub route: &'static str,
}

pub const ACCOUNTS: [Account; 2] = [
    Account {
        id: "mamagi-openart-1",
        name: "OpenArt 1",
        route: "/v1/openart/mcp",
    },
    // Nov 29: a second team account, kept beside the first (the relay's OPENART_2_*).
    Account {
        id: "mamagi-openart-2",
        name: "OpenArt 2",
        route: "/v1/openart/2/mcp",
    },
];

/// Another account takes over once it has this many times the credits of the one in use.
pub const SWITCH_WHEN: f64 = 2.0;
/// How long each account's credits are trusted before they're read again.
const BALANCE: Duration = Duration::from_secs(60);
/// How long reading an account's credits may take before it counts as unread.
const BALANCE_READ: Duration = Duration::from_secs(20);
const PENDING: &str = "openart-pending.json";
const KEEP_PENDING_MS: i64 = 24 * 60 * 60_000;

/// One of OpenArt's image models, as the team's accounts see it.
#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub description: String,
    pub credits: Option<f64>,
    pub edits: bool,
    pub affordable: bool,
}

/// Each account's credits left (None: it didn't say), by its id.
type Credits = HashMap<&'static str, Option<f64>>;

/// What this Edit knows of OpenArt: the account in use, the credits read, sessions, models and pictures pending.
pub struct State {
    home: Mutex<Option<PathBuf>>,
    in_use: Mutex<Option<Account>>,
    balances: Mutex<Option<(Instant, Credits)>>,
    reading: tokio::sync::Mutex<()>,
    sessions: Mutex<HashMap<&'static str, (Option<String>, Instant)>>,
    next: AtomicU64,
    models: Mutex<HashMap<&'static str, (Instant, Vec<Model>)>>,
    pending: Mutex<Option<Map<String, Value>>>,
    journal: Mutex<()>,
    generating: Mutex<HashSet<String>>,
    /// How long a picture may take before the wait stops, and how often it's asked after (tests shorten them).
    pub timing: Mutex<(Duration, Duration)>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            home: Mutex::new(None),
            in_use: Mutex::new(None),
            balances: Mutex::new(None),
            reading: tokio::sync::Mutex::new(()),
            sessions: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
            models: Mutex::new(HashMap::new()),
            pending: Mutex::new(None),
            journal: Mutex::new(()),
            generating: Mutex::default(),
            timing: Mutex::new((Duration::from_secs(5 * 60), Duration::from_secs(3))),
        }
    }
}

/// Where this computer keeps OpenArt's pending pictures; the account choice once kept there is removed.
pub fn use_home(app: &App, dir: Option<PathBuf>) {
    let state = &app.thumbnails.openart;
    let _journal = state.journal.lock();
    if let Some(dir) = &dir {
        let _ = std::fs::remove_file(dir.join("openart-account.json"));
    }
    *state.home.lock() = dir;
    *state.pending.lock() = None;
    *state.in_use.lock() = None;
    *state.balances.lock() = None;
}

fn first() -> Account {
    ACCOUNTS[0]
}

/// The account pictures are made on now (the first until credits are read).
pub fn current(app: &App) -> Account {
    app.thumbnails.openart.in_use.lock().unwrap_or_else(first)
}

/// Which account a picture costing `cost` is made on, from each account's credits (None: unread): the richest at
/// first; then the one in use, unless it can't afford the picture (the richest that can takes over) or another has
/// SWITCH_WHEN times its credits. Nothing read: the one in use.
pub fn pick(
    credits: &HashMap<&'static str, Option<f64>>,
    now: Option<Account>,
    cost: f64,
) -> Account {
    let mut richest: Option<(Account, f64)> = None;
    for one in ACCOUNTS {
        if let Some(Some(left)) = credits.get(one.id) {
            if richest.is_none_or(|(_, most)| *left > most) {
                richest = Some((one, *left));
            }
        }
    }
    let Some((rich, most)) = richest else {
        return now.unwrap_or_else(first);
    };
    let Some(now) = now else {
        return rich;
    };
    let Some(Some(mine)) = credits.get(now.id).copied() else {
        return rich;
    };
    if mine < cost {
        return if most >= cost { rich } else { now };
    }
    if most > mine && most >= SWITCH_WHEN * mine {
        rich
    } else {
        now
    }
}

/// Each account's credits, read again once they're a minute old (one read at a time, shared).
async fn credits_now(app: &App) -> HashMap<&'static str, Option<f64>> {
    let state = &app.thumbnails.openart;
    let fresh = |state: &State| {
        state
            .balances
            .lock()
            .as_ref()
            .filter(|(at, _)| at.elapsed() < BALANCE)
            .map(|(_, credits)| credits.clone())
    };
    if let Some(credits) = fresh(state) {
        return credits;
    }
    let _reading = state.reading.lock().await;
    if let Some(credits) = fresh(state) {
        return credits;
    }
    let read = futures_util::future::join_all(ACCOUNTS.iter().map(|one| async move {
        let credits = match tokio::time::timeout(BALANCE_READ, account(app, *one, None)).await {
            Ok(Ok((_, credits))) => credits,
            Ok(Err(error)) => {
                diag::warn(
                    "thumbnails",
                    &format!("OpenArt {}'s credits: {error}", one.id),
                );
                None
            }
            Err(_) => {
                diag::warn(
                    "thumbnails",
                    &format!("OpenArt {}'s credits: no answer in 20 s", one.id),
                );
                None
            }
        };
        (one.id, credits)
    }))
    .await;
    let credits: HashMap<&'static str, Option<f64>> = read.into_iter().collect();
    *state.balances.lock() = Some((Instant::now(), credits.clone()));
    credits
}

/// The account a picture costing `cost` is made on now (`pick`), kept as the one in use.
async fn account_for(app: &App, cost: f64) -> Account {
    let credits = credits_now(app).await;
    let state = &app.thumbnails.openart;
    let was = *state.in_use.lock();
    let next = pick(&credits, was, cost);
    if let Some(was) = was.filter(|was| was.id != next.id) {
        let shown = |id: &str| {
            credits
                .get(id)
                .copied()
                .flatten()
                .map_or_else(|| "?".to_owned(), |left| left.to_string())
        };
        diag::info(
            "thumbnails",
            &format!(
                "OpenArt: pictures move to {} ({} credits) from {} ({})",
                next.id,
                shown(next.id),
                was.id,
                shown(was.id)
            ),
        );
    }
    *state.in_use.lock() = Some(next);
    next
}

/// The team's credits left on OpenArt, all accounts together (None: none answered).
pub async fn total_credits(app: &App) -> Option<f64> {
    let known: Vec<f64> = credits_now(app)
        .await
        .values()
        .filter_map(|one| *one)
        .collect();
    (!known.is_empty()).then(|| known.iter().sum())
}

/// A reply from OpenArt through the relay.
struct Reply {
    status: u16,
    session: Option<String>,
    stream: bool,
    text: String,
}

async fn post(
    app: &App,
    body: &Value,
    session: Option<&str>,
    account: Account,
    stop: Option<&Stop>,
) -> Result<Reply, String> {
    let mut headers = app.relay.signed_headers().await?;
    let mut put = |name: &'static str, value: &str| {
        if let Ok(value) = reqwest::header::HeaderValue::from_str(value) {
            headers.insert(name, value);
        }
    };
    put("content-type", "application/json");
    put("accept", "application/json, text/event-stream");
    put("mcp-protocol-version", PROTOCOL);
    if let Some(session) = session {
        put("mcp-session-id", session);
    }
    let asked = app
        .relay
        .http()
        .post(format!("{}{}", app.relay.url(), account.route))
        .headers(headers)
        .body(body.to_string())
        .timeout(Duration::from_secs(120))
        .send();
    let answer = match stop {
        Some(stop) => tokio::select! {
            answer = asked => answer,
            () = stop.wait() => return Err("Stopped.".to_owned()),
        },
        None => asked.await,
    }
    .map_err(|error| format!("OpenArt: {error}"))?;
    let header = |name: &str| {
        answer
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let session = header("mcp-session-id");
    let stream = header("content-type").is_some_and(|kind| kind.contains("text/event-stream"));
    let status = answer.status().as_u16();
    let text = answer
        .text()
        .await
        .map_err(|error| format!("OpenArt: {error}"))?;
    Ok(Reply {
        status,
        session,
        stream,
        text,
    })
}

/// One JSON-RPC answer out of a JSON or event-stream reply.
fn answer_of(reply: &Reply, id: u64) -> Result<Map<String, Value>, String> {
    if !(200..300).contains(&reply.status) {
        let said = serde_json::from_str::<Value>(&reply.text)
            .ok()
            .and_then(|body| body.get("error").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| reply.text.chars().take(300).collect());
        return Err(format!("OpenArt ({}): {said}", reply.status));
    }
    let mut messages = Vec::new();
    if reply.stream {
        for block in reply.text.replace("\r\n", "\n").split("\n\n") {
            let data: Vec<&str> = block
                .lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .map(str::trim_start)
                .collect();
            if data.is_empty() {
                continue;
            }
            if let Ok(message) = serde_json::from_str::<Value>(&data.join("\n")) {
                messages.push(message);
            }
        }
    } else if !reply.text.trim().is_empty() {
        messages.push(
            serde_json::from_str::<Value>(&reply.text)
                .map_err(|error| format!("OpenArt: {error}"))?,
        );
    }
    let flat = messages.into_iter().flat_map(|one| match one {
        Value::Array(list) => list,
        other => vec![other],
    });
    let found = flat
        .filter(Value::is_object)
        .find(|one| one.get("id").and_then(Value::as_u64) == Some(id))
        .ok_or("OpenArt didn't answer the request.")?;
    if let Some(error) = found.get("error").filter(|one| one.is_object()) {
        return Err(format!(
            "OpenArt: {}",
            error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("refused")
        ));
    }
    Ok(found
        .get("result")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default())
}

async fn open(app: &App, account: Account, stop: Option<&Stop>) -> Result<Option<String>, String> {
    let state = &app.thumbnails.openart;
    if let Some((session, at)) = state.sessions.lock().get(account.id) {
        if at.elapsed() < Duration::from_secs(10 * 60) {
            return Ok(session.clone());
        }
    }
    let id = state.next.fetch_add(1, Ordering::Relaxed);
    let hello = json!({
        "jsonrpc": "2.0", "id": id, "method": "initialize",
        "params": { "protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": { "name": "edit-thumbnails", "version": env!("CARGO_PKG_VERSION") } },
    });
    let reply = post(app, &hello, None, account, stop).await?;
    let session = reply.session.clone();
    answer_of(&reply, id)?;
    post(
        app,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        session.as_deref(),
        account,
        stop,
    )
    .await?;
    state
        .sessions
        .lock()
        .insert(account.id, (session.clone(), Instant::now()));
    Ok(session)
}

/// One of OpenArt's tools on an account: its answer's data (structured, or its text as JSON).
pub async fn tool(
    app: &App,
    name: &str,
    args: Value,
    account: Account,
    stop: Option<&Stop>,
) -> Result<Map<String, Value>, String> {
    let state = &app.thumbnails.openart;
    for attempt in 0..2 {
        let session = open(app, account, stop).await?;
        let id = state.next.fetch_add(1, Ordering::Relaxed);
        let call = json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": name, "arguments": args } });
        let reply = post(app, &call, session.as_deref(), account, stop).await?;
        // A session OpenArt forgot: opened again once.
        if (reply.status == 404 || reply.status == 400) && attempt == 0 && session.is_some() {
            state.sessions.lock().remove(account.id);
            continue;
        }
        state
            .sessions
            .lock()
            .insert(account.id, (session, Instant::now()));
        return data_of(&answer_of(&reply, id)?);
    }
    Err("OpenArt didn't answer the request.".to_owned())
}

fn data_of(result: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let text = result
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|part| part.get("type").and_then(Value::as_str) == Some("text"))
        .and_then(|part| part.get("text").and_then(Value::as_str));
    let mut parsed = result
        .get("structuredContent")
        .and_then(Value::as_object)
        .cloned();
    if parsed.is_none() {
        if let Some(text) = text {
            parsed = Some(match serde_json::from_str::<Value>(text) {
                Ok(Value::Object(object)) => object,
                Ok(_) => Map::new(),
                Err(_) => {
                    let mut said = Map::new();
                    said.insert("message".into(), json!(text));
                    said
                }
            });
        }
    }
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        let message = parsed
            .as_ref()
            .and_then(|one| one.get("message").or_else(|| one.get("error")))
            .and_then(Value::as_str);
        return Err(message.map_or_else(
            || "OpenArt refused the request.".to_owned(),
            |message| format!("OpenArt: {message}"),
        ));
    }
    Ok(parsed.unwrap_or_default())
}

// ------------------------------------------------------------------------------------------------------ models

/// OpenArt's image models, the team's: what each costs from a prompt, whether it takes pictures (edits), and whether
/// any account can afford it now (its credits read, else OpenArt's word).
pub async fn image_models(app: &App, stop: Option<&Stop>) -> Result<Vec<Model>, String> {
    let credits = credits_now(app).await;
    let lead = account_for(app, 0.0).await;
    let read =
        futures_util::future::join_all(ACCOUNTS.iter().map(|one| models_on(app, *one, stop))).await;
    let mut lists = Vec::new();
    let mut failure = None;
    for (one, answer) in ACCOUNTS.iter().zip(read) {
        match answer {
            Ok(list) => lists.push((*one, list)),
            Err(error) => {
                diag::warn(
                    "thumbnails",
                    &format!("OpenArt {}'s models: {error}", one.id),
                );
                failure.get_or_insert(error);
            }
        }
    }
    let base = lists
        .iter()
        .find(|(one, _)| one.id == lead.id)
        .or_else(|| lists.first())
        .map(|(_, list)| list.clone());
    let Some(base) = base else {
        return Err(failure.unwrap_or_else(|| "OpenArt didn't answer.".to_owned()));
    };
    Ok(base
        .into_iter()
        .map(|model| {
            let affordable = lists.iter().any(|(one, list)| {
                list.iter()
                    .find(|each| each.id == model.id)
                    .is_some_and(|listed| {
                        match (credits.get(one.id).copied().flatten(), listed.credits) {
                            (Some(left), Some(cost)) => left >= cost,
                            _ => listed.affordable,
                        }
                    })
            });
            Model {
                affordable,
                ..model
            }
        })
        .collect())
}

/// One account's image models (what it can afford differs), kept ten minutes.
async fn models_on(app: &App, account: Account, stop: Option<&Stop>) -> Result<Vec<Model>, String> {
    if let Some((at, list)) = app.thumbnails.openart.models.lock().get(account.id) {
        if at.elapsed() < Duration::from_secs(10 * 60) {
            return Ok(list.clone());
        }
    }
    let data = tool(app, "openart_model_list", json!({}), account, stop).await?;
    let list: Vec<Model> = data
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|model| {
            let id = model.get("id")?.as_str()?.to_owned();
            let image = model
                .pointer("/modes/image")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mode = |wanted: &str| {
                image
                    .iter()
                    .find(|one| one.get("mode").and_then(Value::as_str) == Some(wanted))
                    .cloned()
            };
            let (text, edit) = (mode("text2image"), mode("image2image"));
            let priced = text.or_else(|| edit.clone())?;
            Some(Model {
                name: model
                    .get("displayName")
                    .and_then(Value::as_str)
                    .map_or_else(|| id.clone(), str::to_owned),
                description: model
                    .get("description")
                    .and_then(Value::as_str)
                    .map(|one| one.chars().take(240).collect())
                    .unwrap_or_default(),
                credits: priced.get("totalCredits").and_then(Value::as_f64),
                edits: edit.is_some(),
                affordable: priced.get("affordable").and_then(Value::as_bool) != Some(false),
                id,
            })
        })
        .collect();
    app.thumbnails
        .openart
        .models
        .lock()
        .insert(account.id, (Instant::now(), list.clone()));
    Ok(list)
}

/// An account's plan and the credits it has left.
pub async fn account(
    app: &App,
    which: Account,
    stop: Option<&Stop>,
) -> Result<(Option<String>, Option<f64>), String> {
    let data = tool(app, "openart_account_get", json!({}), which, stop).await?;
    Ok((
        data.get("plan").and_then(Value::as_str).map(str::to_owned),
        data.get("credits").and_then(Value::as_f64),
    ))
}

// ------------------------------------------------------------------------------------------------------ a picture

const HIDDEN: [&str; 10] = [
    "prompt",
    "visualreferences",
    "imagecount",
    "customwidth",
    "customheight",
    "lockaspectratio",
    "outputcompression",
    "outputformat",
    "resulttype",
    "seriesamount",
];

fn is_aspect(key: &str) -> bool {
    crate::team_docs::matches(crate::re!(r"(?i)^aspect[_-]?ratio$"), key)
}

/// A picture given to OpenArt with the request.
#[derive(Clone, Debug)]
pub struct Reference {
    pub bytes: Vec<u8>,
    pub content_type: String,
    pub name: String,
}

/// A picture handed to OpenArt (sign, PUT, confirm): its reference for a request.
async fn upload(
    app: &App,
    reference: &Reference,
    account: Account,
    stop: Option<&Stop>,
) -> Result<Value, String> {
    let stem = crate::team_docs::replaced(crate::re!(r"\.[^.]+$"), &reference.name, "");
    let mut label: String = stem.chars().take(60).collect();
    if label.is_empty() {
        label = "reference".to_owned();
    }
    let extension = match reference.content_type.as_str() {
        "image/png" => "png",
        "image/webp" => "webp",
        _ => "jpg",
    };
    let signed = tool(
        app,
        "openart_upload_sign",
        json!({ "mediaType": "image", "filename": format!("{label}.{extension}"), "size": reference.bytes.len(), "contentType": reference.content_type, "label": label, "purpose": "create-image" }),
        account,
        stop,
    )
    .await?;
    let field = |name: &str| signed.get(name).and_then(Value::as_str).map(str::to_owned);
    let (Some(sign_url), Some(access_url), Some(upload_id)) =
        (field("signURL"), field("accessURL"), field("uploadId"))
    else {
        return Err("OpenArt gave no upload address.".to_owned());
    };
    let put = app
        .relay
        .http()
        .put(sign_url)
        .header("content-type", &reference.content_type)
        .body(reference.bytes.clone())
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .map_err(|error| format!("OpenArt refused the picture ({error})."))?;
    if !put.status().is_success() {
        return Err(format!(
            "OpenArt refused the picture ({}).",
            put.status().as_u16()
        ));
    }
    let confirmed = tool(
        app,
        "openart_upload_metadata_get",
        json!({ "mediaUrl": access_url, "mediaType": "image", "uploadId": upload_id, "label": label }),
        account,
        stop,
    )
    .await?;
    let found = confirmed
        .get("visualReference")
        .filter(|one| one.is_object());
    let (Some(id), Some(url)) = (
        found.and_then(|one| one.get("id")).and_then(Value::as_str),
        found.and_then(|one| one.get("url")).and_then(Value::as_str),
    ) else {
        return Err("OpenArt didn't take the picture.".to_owned());
    };
    let label = found
        .and_then(|one| one.get("label"))
        .and_then(Value::as_str)
        .unwrap_or(&label);
    Ok(json!({ "type": "image", "id": id, "url": url, "label": label }))
}

/// The request's params from the model's form: the prompt, the aspect it takes, its defaults.
pub fn params_of(
    form: &Map<String, Value>,
    prompt: &str,
    aspect: &str,
    references: &[Value],
    options: &Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    let schema = form.get("jsonSchema").filter(|one| one.is_object());
    let properties = schema
        .and_then(|one| one.get("properties"))
        .and_then(Value::as_object);
    let Some(properties) = properties.filter(|one| one.get("prompt").is_some_and(Value::is_object))
    else {
        return Err("OpenArt's form for this model has no prompt.".to_owned());
    };
    let mut params = Map::new();
    params.insert("prompt".into(), json!(prompt));
    let aspect_key = properties.keys().find(|key| is_aspect(key)).cloned();
    if let Some(key) = &aspect_key {
        let field = properties.get(key);
        let allowed: Vec<&str> = field
            .and_then(|one| one.get("enum"))
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let chosen = if allowed.is_empty() || allowed.contains(&aspect) {
            Some(json!(aspect))
        } else if allowed.contains(&"16:9") {
            Some(json!("16:9"))
        } else if let Some(fallback) = field
            .and_then(|one| one.get("default"))
            .filter(|one| one.is_string())
        {
            Some(fallback.clone())
        } else {
            allowed.first().map(|one| json!(one))
        };
        params.insert(key.clone(), chosen.unwrap_or(Value::Null));
    }
    for (key, value) in options {
        let Some(field) = properties.get(key).filter(|one| one.is_object()) else {
            continue;
        };
        if Some(key) == aspect_key.as_ref() || HIDDEN.contains(&key.to_lowercase().as_str()) {
            continue;
        }
        let refused = match field.get("enum").and_then(Value::as_array) {
            Some(allowed) => !allowed.contains(value),
            None if field.get("type").and_then(Value::as_str) == Some("boolean") => {
                !value.is_boolean()
            }
            None => true,
        };
        if refused {
            let shown = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            return Err(format!("This model doesn't take {shown} for {key}."));
        }
        params.insert(key.clone(), value.clone());
    }
    if !references.is_empty() {
        params.insert("visualReferences".into(), Value::Array(references.to_vec()));
    }
    for key in schema
        .and_then(|one| one.get("required"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(key) = key.as_str() else { continue };
        if params.contains_key(key) {
            continue;
        }
        let Some(fallback) = properties.get(key).and_then(|one| one.get("default")) else {
            return Err(format!("This model needs {key}, which Edit doesn't set."));
        };
        params.insert(key.to_owned(), fallback.clone());
    }
    Ok(params)
}

/// The options a model's form offers (beyond the prompt and aspect), for Claude: `(aspects, options, references)`.
pub async fn form_of(
    app: &App,
    model: &str,
    edits: bool,
    stop: Option<&Stop>,
) -> Result<(Vec<String>, Vec<String>, u64), String> {
    let mode = if edits { "image2image" } else { "text2image" };
    let form = tool(
        app,
        "openart_model_form_get",
        json!({ "model": model, "mode": mode }),
        current(app),
        stop,
    )
    .await?;
    let properties = form
        .get("jsonSchema")
        .and_then(|one| one.get("properties"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let aspect_key = properties.keys().find(|key| is_aspect(key)).cloned();
    let aspects: Vec<String> = aspect_key
        .as_ref()
        .and_then(|key| properties.get(key))
        .and_then(|field| field.get("enum"))
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let defaulted = |field: &Value| {
        field
            .get("default")
            .map(|fallback| format!(" (default {fallback})"))
            .unwrap_or_default()
    };
    let mut options = Vec::new();
    for (key, field) in &properties {
        if !field.is_object()
            || Some(key) == aspect_key.as_ref()
            || HIDDEN.contains(&key.to_lowercase().as_str())
        {
            continue;
        }
        if let Some(allowed) = field.get("enum").and_then(Value::as_array) {
            let shown: Vec<String> = allowed
                .iter()
                .map(|one| one.as_str().map_or_else(|| one.to_string(), str::to_owned))
                .collect();
            options.push(format!("{key}: {}{}", shown.join(" | "), defaulted(field)));
        } else if field.get("type").and_then(Value::as_str) == Some("boolean") {
            options.push(format!("{key}: true | false{}", defaulted(field)));
        }
    }
    let references = properties
        .get("visualReferences")
        .filter(|one| one.is_object());
    let most = match references {
        Some(field) => field.get("maxItems").and_then(Value::as_u64).unwrap_or(1),
        None => 0,
    };
    Ok((aspects, options, most))
}

fn is_input_key(key: &str) -> bool {
    crate::team_docs::matches(
        crate::re!(r"(?i)^(inputImages|visualReferences|references)$"),
        key,
    )
}

fn find_string(value: &Value, pattern: Option<&regex::Regex>, depth: usize) -> Option<String> {
    if depth > 6 {
        return None;
    }
    match value {
        Value::Array(list) => list
            .iter()
            .find_map(|item| find_string(item, pattern, depth + 1)),
        Value::Object(object) => {
            for (key, item) in object {
                if crate::team_docs::matches(pattern, key) {
                    if let Some(found) = item.as_str() {
                        return Some(found.to_owned());
                    }
                }
            }
            object
                .iter()
                .filter(|(key, _)| !is_input_key(key))
                .find_map(|(_, item)| find_string(item, pattern, depth + 1))
        }
        _ => None,
    }
}

fn find_resources(value: &Value, depth: usize) -> Option<Vec<Value>> {
    if depth > 6 {
        return None;
    }
    match value {
        Value::Array(list) => list.iter().find_map(|item| find_resources(item, depth + 1)),
        Value::Object(object) => {
            if let Some(resources) = object.get("resources").and_then(Value::as_array) {
                return Some(
                    resources
                        .iter()
                        .filter(|one| one.is_object())
                        .filter(|one| one.get("mediaType").is_none_or(|kind| kind == "image"))
                        .cloned()
                        .collect(),
                );
            }
            object
                .iter()
                .filter(|(key, _)| !is_input_key(key))
                .find_map(|(_, item)| find_resources(item, depth + 1))
        }
        _ => None,
    }
}

fn https(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?;
    let url = reqwest::Url::parse(text).ok()?;
    (url.scheme() == "https").then(|| text.to_owned())
}

/// Where a request stands.
#[derive(Clone, Debug, PartialEq)]
pub enum Standing {
    Done(String),
    Running(Option<String>),
    Failed(String),
}

/// Where a request stands: done with its picture's address, still going (its id), or failed.
pub fn state_of(data: &Value) -> Standing {
    let resources = find_resources(data, 0);
    let resource = resources.as_ref().and_then(|list| {
        list.iter()
            .find(|one| https(one.get("url")).is_some())
            .or_else(|| list.first())
            .cloned()
    });
    let status = find_string(data, crate::re!(r"(?i)^(status|state)$"), 0)
        .unwrap_or_default()
        .to_lowercase();
    let running = crate::team_docs::matches(
        crate::re!(r"^(pending|queued|running|processing|still_running|generating)$"),
        &status,
    );
    let url = if running {
        None
    } else if resources.is_some() {
        https(resource.as_ref().and_then(|one| one.get("url")))
    } else {
        find_string(data, crate::re!(r"(?i)^(image_url|imageUrl|output_url|outputUrl|result_url|resultUrl|resourceUrl|cdn_url|url)$"), 0)
            .and_then(|found| https(Some(&json!(found))))
    };
    let id = find_string(
        data,
        crate::re!(r"(?i)^(historyId|history_id|creation_id|generation_id|job_id|task_id|id)$"),
        0,
    );
    if crate::team_docs::matches(crate::re!(r"^(failed|error|cancelled)$"), &status) {
        return Standing::Failed(
            find_string(data, crate::re!(r"(?i)^(error|message)$"), 0)
                .unwrap_or_else(|| "OpenArt couldn't make the picture.".to_owned()),
        );
    }
    if let Some(url) = url {
        return Standing::Done(url);
    }
    if running || id.is_some() {
        return Standing::Running(id);
    }
    Standing::Failed("OpenArt answered without a picture or a job.".to_owned())
}

/// A picture made, and the paid request it came from (`delivered` lets it go once the picture is kept).
#[derive(Clone, Debug)]
pub struct Made {
    pub bytes: Vec<u8>,
    pub content_type: String,
    pub model: String,
    pub credits: Option<f64>,
    pub account: String,
    pub request: String,
}

/// What a picture is asked from.
#[derive(Clone, Debug)]
pub struct Request {
    pub prompt: String,
    pub model: String,
    pub aspect: String,
    pub references: Vec<Reference>,
    pub options: Map<String, Value>,
}

// Pending jobs are billed. Serialize the read-modify-write, never treating
// a damaged or unreadable journal as permission to submit a second request.
fn pending_unlocked(state: &State) -> Result<Map<String, Value>, String> {
    let mut list = if let Some(list) = state.pending.lock().clone() {
        list
    } else if let Some(home) = state.home.lock().clone() {
        match std::fs::read(home.join(PENDING)) {
            Ok(bytes) => serde_json::from_slice::<Map<String, Value>>(&bytes)
                .map_err(|e| format!("OpenArt's job list is unreadable: {e}"))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
            Err(e) => return Err(format!("OpenArt's job list couldn't be read: {e}")),
        }
    } else {
        Map::new()
    };
    let now = crate::team_docs::now();
    list.retain(|_, one| {
        one.get("at")
            .and_then(crate::team_docs::number)
            .is_none_or(|at| now.saturating_sub(at) < KEEP_PENDING_MS)
    });
    *state.pending.lock() = Some(list.clone());
    Ok(list)
}

fn pending_list(app: &App) -> Result<Map<String, Value>, String> {
    let state = &app.thumbnails.openart;
    let _locked = state.journal.lock();
    pending_unlocked(state)
}

fn keep_pending(app: &App, key: &str, one: Option<Value>) -> Result<(), String> {
    let state = &app.thumbnails.openart;
    let _locked = state.journal.lock();
    let mut list = pending_unlocked(state)?;
    match one {
        Some(one) => {
            list.insert(key.to_owned(), one);
        }
        None => {
            if list.remove(key).is_none() {
                return Ok(());
            }
        }
    }
    if let Some(home) = state.home.lock().clone() {
        if let Err(error) = crate::files::write_atomic(
            &home.join(PENDING),
            Value::Object(list.clone()).to_string().as_bytes(),
        ) {
            // If a paid job returned an ID but the disk is now full,
            // keep its handle for a retry in this process. The durable
            // submitting marker still guards against a duplicate on restart.
            if list.get(key).is_some_and(|entry| {
                entry.get("historyId").is_some_and(Value::is_string)
                    || entry.get("url").is_some_and(Value::is_string)
            }) {
                *state.pending.lock() = Some(list);
            }
            return Err(format!("OpenArt's job couldn't be saved: {error}"));
        }
    }
    *state.pending.lock() = Some(list);
    Ok(())
}

struct Generating<'a>(&'a State, String);
impl<'a> Generating<'a> {
    fn take(state: &'a State, request: &Request) -> Result<Self, String> {
        let id = request_key(request, "");
        if !state.generating.lock().insert(id.clone()) {
            return Err("This picture is already being made. Wait for that request.".into());
        }
        Ok(Self(state, id))
    }
}
impl Drop for Generating<'_> {
    fn drop(&mut self) {
        self.0.generating.lock().remove(&self.1);
    }
}

/// What a request asks for, as a key: the same prompt, model, aspect, options and pictures on the same account.
pub fn request_key(request: &Request, account: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(
        json!([
            account,
            request.model,
            request.prompt,
            request.aspect,
            request.options
        ])
        .to_string(),
    );
    for one in &request.references {
        hash.update(crate::ideas::cloud::hex::encode_sha(&one.bytes));
    }
    let digest: String = hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    digest.chars().take(32).collect()
}

/// The picture of `request` is kept (on R2): its job is let go, and the same ask again makes a new one.
pub fn delivered(app: &App, request: &str) {
    if let Err(error) = keep_pending(app, request, None) {
        diag::warn("thumbnails", &error);
    }
}

/// What a picture on `model` costs, as OpenArt listed it on any account (0: not listed yet).
fn cost_of(app: &App, model: &str) -> f64 {
    app.thumbnails
        .openart
        .models
        .lock()
        .values()
        .find_map(|(_, list)| {
            list.iter()
                .find(|one| one.id == model)
                .and_then(|one| one.credits)
        })
        .unwrap_or(0.0)
}

/// OpenArt refusing a picture for the account's credit (its words vary).
pub fn out_of_credits(error: &str) -> bool {
    crate::team_docs::matches(
        crate::re!(
            r"(?i)\b(?:(?:insufficient|not enough|no more|out of|exceeded|exhausted|low|no) (?:available )?(?:credits?|balance|quota)\b|(?:credits?|balance|quota) (?:is |are |has been )?(?:too low|insufficient|exhausted|exceeded|depleted|reached|limit)|can(?:not|'t) afford)"
        ),
        error,
    )
}

/// A picture made on OpenArt: from the prompt alone, or from the pictures given. Waits until it's done (up to five
/// minutes) and fetches it. A request asked before and not delivered carries on from its job, on its account,
/// instead of paying again; a new one goes on the account `pick` keeps, and once more on another that can afford it
/// when OpenArt refuses it for credit.
pub async fn make(app: &App, request: &Request, stop: &Stop) -> Result<Made, String> {
    if stop.stopped() {
        return Err("Stopped.".into());
    }
    let _active = Generating::take(&app.thumbnails.openart, request)?;
    let pending = pending_list(app)?;
    for one in ACCOUNTS {
        let key = request_key(request, one.id);
        if pending.contains_key(&key) {
            return make_on(app, one, &key, request, stop).await;
        }
    }
    let cost = cost_of(app, &request.model);
    let first = account_for(app, cost).await;
    let key = request_key(request, first.id);
    match make_on(app, first, &key, request, stop).await {
        Ok(made) => Ok(made),
        Err(error) => {
            // Only a picture never started is asked elsewhere: one OpenArt took is never paid for twice.
            if !out_of_credits(&error) || stop.stopped() || pending_list(app)?.contains_key(&key) {
                return Err(error);
            }
            if let Some((_, credits)) = app.thumbnails.openart.balances.lock().as_mut() {
                credits.insert(first.id, Some(0.0));
            }
            let other = account_for(app, cost).await;
            if other.id == first.id {
                return Err(error);
            }
            diag::info(
                "thumbnails",
                &format!(
                    "OpenArt refused the picture on {} for credit ({error}): asking {}",
                    first.id, other.id
                ),
            );
            make_on(app, other, &request_key(request, other.id), request, stop).await
        }
    }
}

/// The whole picture on one account (a pending one on its own, whichever is in use meanwhile).
async fn make_on(
    app: &App,
    account: Account,
    key: &str,
    request: &Request,
    stop: &Stop,
) -> Result<Made, String> {
    let before = pending_list(app)?.get(key).cloned();
    let edits = !request.references.is_empty();
    let mode = if edits { "image2image" } else { "text2image" };
    let started = Instant::now();
    let kept = |field: &str| {
        before
            .as_ref()
            .and_then(|one| one.get(field))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let before_at = before
        .as_ref()
        .and_then(|one| one.get("at"))
        .and_then(crate::team_docs::number);
    let mut state = if let Some(url) = before.as_ref().and_then(|one| https(one.get("url"))) {
        Standing::Done(url)
    } else if let Some(job) = kept("historyId") {
        diag::info("thumbnails", &format!("OpenArt: picking up the picture already asked for on {} (job {job}), not paying again", request.model));
        state_of(&Value::Object(
            tool(
                app,
                "openart_creation_get",
                json!({ "historyId": job }),
                account,
                Some(stop),
            )
            .await?,
        ))
    } else {
        if before.is_some() {
            return Err("OpenArt may already have charged for this picture but gave no job ID. Check the account's history before asking for another.".into());
        }
        let mut references = Vec::new();
        for one in &request.references {
            references.push(upload(app, one, account, Some(stop)).await?);
        }
        let form = tool(
            app,
            "openart_model_form_get",
            json!({ "model": request.model, "mode": mode }),
            account,
            Some(stop),
        )
        .await?;
        let params = params_of(
            &form,
            &request.prompt,
            &request.aspect,
            &references,
            &request.options,
        )?;
        if stop.stopped() {
            return Err("Stopped.".into());
        }
        // A disconnect, cancellation or process death after submission is
        // ambiguous. Persist intent first, then replace it with the remote ID.
        keep_pending(
            app,
            key,
            Some(json!({"account":account.id,"at":crate::team_docs::now(),"submitting":true})),
        )?;
        let submitted = tool(
            app,
            "openart_generate_image",
            json!({ "model": request.model, "mode": mode, "params": params }),
            account,
            Some(stop),
        )
        .await;
        match submitted {
            Ok(answer) => state_of(&Value::Object(answer)),
            Err(error) => {
                if out_of_credits(&error) {
                    keep_pending(app, key, None)?;
                }
                return Err(error);
            }
        }
    };
    let job = kept("historyId").or_else(|| match &state {
        Standing::Running(id) => id.clone(),
        _ => None,
    });
    let at = before_at.unwrap_or_else(crate::team_docs::now);
    let noted = |url: Option<&str>| json!({ "account": account.id, "historyId": job, "url": url, "at": at });
    match &state {
        Standing::Failed(_) => {}
        Standing::Done(url) => keep_pending(app, key, Some(noted(Some(url))))?,
        Standing::Running(_) => keep_pending(app, key, Some(noted(None)))?,
    }
    let (wait, poll) = *app.thumbnails.openart.timing.lock();
    while let Standing::Running(id) = &state {
        let Some(asked) = id.clone().or_else(|| job.clone()) else {
            return Err("OpenArt started the picture without saying where to find it.".to_owned());
        };
        if started.elapsed() > wait {
            return Err("OpenArt is still making the picture after five minutes. Ask for it again: Edit picks up the same one, it isn't paid for twice.".to_owned());
        }
        tokio::select! {
            () = tokio::time::sleep(poll) => {}
            () = stop.wait() => return Err("Stopped.".to_owned()),
        }
        state = state_of(&Value::Object(
            tool(
                app,
                "openart_creation_get",
                json!({ "historyId": asked }),
                account,
                Some(stop),
            )
            .await?,
        ));
    }
    let url = match state {
        Standing::Failed(error) => {
            // A malformed reply does not prove a paid job failed.
            if error != "OpenArt answered without a picture or a job." {
                keep_pending(app, key, None)?;
            }
            return Err(error);
        }
        Standing::Done(url) => url,
        Standing::Running(_) => return Err("OpenArt didn't finish the picture.".to_owned()),
    };
    keep_pending(app, key, Some(noted(Some(&url))))?;
    let (bytes, content_type) = download(app, &url).await?;
    diag::info(
        "thumbnails",
        &format!(
            "OpenArt made a picture on {} ({mode}) in {} s",
            request.model,
            started.elapsed().as_secs()
        ),
    );
    let credits = app
        .thumbnails
        .openart
        .models
        .lock()
        .get(account.id)
        .and_then(|(_, list)| {
            list.iter()
                .find(|one| one.id == request.model)
                .and_then(|one| one.credits)
        });
    // Its credits are read again before the next picture.
    *app.thumbnails.openart.balances.lock() = None;
    Ok(Made {
        bytes,
        content_type,
        model: request.model.clone(),
        credits,
        account: account.id.to_owned(),
        request: key.to_owned(),
    })
}

/// OpenArt's picture (always on https; tests' stand-in first): its bytes and type.
async fn download(app: &App, url: &str) -> Result<(Vec<u8>, String), String> {
    let hook = app.thumbnails.hooks.lock().download.clone();
    if let Some(hook) = hook {
        return hook(url.to_owned()).await;
    }
    let answer = app
        .relay
        .http()
        .get(url)
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .map_err(|error| format!("OpenArt's picture didn't download ({error}). Ask for it again: it isn't paid for twice."))?;
    if !answer.status().is_success() {
        return Err(format!(
            "OpenArt's picture didn't download ({}). Ask for it again: it isn't paid for twice.",
            answer.status().as_u16()
        ));
    }
    let content_type = answer
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("image/png")
        .to_owned();
    let bytes = answer
        .bytes()
        .await
        .map_err(|error| error.to_string())?
        .to_vec();
    Ok((bytes, content_type))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_paid_request_survives_restart_and_only_delivery_releases_it() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        app.relay.set_url("http://127.0.0.1:1");
        let restart = || use_home(&app, Some(home.path().to_owned()));
        restart();
        let request = Request {
            prompt: "fixture".into(),
            model: "fixture".into(),
            aspect: "16:9".into(),
            references: vec![],
            options: Map::new(),
        };
        let state = &app.thumbnails.openart;
        let active = Generating::take(state, &request).unwrap();
        assert!(Generating::take(state, &request).is_err());
        drop(active);
        let key = request_key(&request, first().id);
        keep_pending(
            &app,
            &key,
            Some(json!({"at":crate::team_docs::now(),"submitting":true})),
        )
        .unwrap();
        restart();
        let stop = Stop::default();
        let error = make(&app, &request, &stop).await.err().unwrap();
        assert!(error.contains("charged"), "{error}");
        keep_pending(
            &app,
            &key,
            Some(json!({"at":crate::team_docs::now(),"url":"https://fixture.invalid/ready.png"})),
        )
        .unwrap();
        restart();
        app.thumbnails.hooks.lock().download = Some(std::sync::Arc::new(|url| {
            Box::pin(async move {
                assert_eq!(url, "https://fixture.invalid/ready.png");
                Ok((b"ready".to_vec(), "image/png".into()))
            })
        }));
        let made = make(&app, &request, &stop).await.unwrap();
        assert_eq!(made.bytes, b"ready");
        restart();
        assert!(pending_list(&app).unwrap().contains_key(&key));
        delivered(&app, &made.request);
        restart();
        assert!(pending_list(&app).unwrap().is_empty());
        std::fs::write(home.path().join(PENDING), "{").unwrap();
        restart();
        assert!(pending_list(&app).is_err());
    }

    #[test]
    fn pending_updates_for_different_pictures_are_not_lost() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        use_home(&app, Some(home.path().to_owned()));
        std::thread::scope(|scope| {
            for id in 0..8 {
                let app = &app;
                scope.spawn(move || {
                    keep_pending(
                        app,
                        &id.to_string(),
                        Some(json!({"at":crate::team_docs::now(),"historyId":id.to_string()})),
                    )
                    .unwrap()
                });
            }
        });
        use_home(&app, Some(home.path().to_owned()));
        assert_eq!(pending_list(&app).unwrap().len(), 8);
    }
    #[test]
    fn a_credit_check_network_error_is_not_a_credit_refusal() {
        assert!(!out_of_credits("lost connection fetching credit balance"));
        assert!(!out_of_credits("insufficient permissions"));
        assert!(out_of_credits("Insufficient credits"));
        assert!(out_of_credits(
            "You do not have enough credits: your balance is too low."
        ));
        assert!(out_of_credits("Quota exceeded"));
    }
    #[test]
    fn the_account_in_use_holds_until_another_is_much_richer() {
        let (one, two) = (ACCOUNTS[0], ACCOUNTS[1]);
        let credits = |a: Option<f64>, b: Option<f64>| HashMap::from([(one.id, a), (two.id, b)]);
        assert_eq!(pick(&credits(Some(100.0), Some(150.0)), None, 10.0), two);
        assert_eq!(
            pick(&credits(Some(100.0), Some(150.0)), Some(one), 10.0),
            one
        );
        assert_eq!(
            pick(&credits(Some(100.0), Some(250.0)), Some(one), 10.0),
            two
        );
        assert_eq!(pick(&credits(Some(5.0), Some(8.0)), Some(one), 10.0), one);
        assert_eq!(pick(&credits(Some(5.0), Some(80.0)), Some(one), 10.0), two);
        assert_eq!(pick(&credits(None, None), Some(two), 10.0), two);
    }

    #[test]
    fn a_request_is_read_wherever_it_says_where_it_stands() {
        assert_eq!(
            state_of(&json!({ "status": "queued", "historyId": "h1" })),
            Standing::Running(Some("h1".into()))
        );
        assert_eq!(
            state_of(&json!({ "status": "done", "resources": [{ "url": "https://x/a.png" }] })),
            Standing::Done("https://x/a.png".into())
        );
        assert_eq!(
            state_of(&json!({ "status": "failed", "error": "nope" })),
            Standing::Failed("nope".into())
        );
        let form = json!({ "jsonSchema": { "properties": { "prompt": {}, "aspect_ratio": { "enum": ["1:1", "16:9"] }, "quality": { "enum": ["high"], "default": "high" } }, "required": ["quality"] } });
        let params =
            params_of(form.as_object().unwrap(), "a dog", "4:3", &[], &Map::new()).unwrap();
        assert_eq!(params["aspect_ratio"], "16:9");
        assert_eq!(params["quality"], "high");
        let options = json!({ "quality": "low" });
        assert!(params_of(
            form.as_object().unwrap(),
            "a dog",
            "16:9",
            &[],
            options.as_object().unwrap()
        )
        .is_err());
        let bare = json!({ "jsonSchema": { "properties": { "prompt": {}, "seed": {} }, "required": ["seed"] } });
        assert!(params_of(bare.as_object().unwrap(), "a dog", "16:9", &[], &Map::new()).is_err());
    }
}
