//! A thumbnail's graphics as code (thumbnails/graphics.ts; Sphe, Nov 14: "the graphics should be written in code…
//! instead of having an overlay be an image that we upload, it can be something that we teach"). The agent writes a
//! graphic in HTML and CSS (a stamp, an arrow, a frame, a REC overlay, a recreated overlay the person sent);
//! render.rs draws it on nothing, and it becomes one of the thumbnail's pictures, placed by an image layer like any
//! other. Its code is kept beside it to change later. A graphic the person likes is taught: kept in the library under
//! the channel's Thumbnails lane (the house's place, `thumbnails`, for a thumbnail of no channel), and any of that
//! lane's thumbnails uses it again.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value};

use super::types::{ThumbImage, Thumbnail};
use super::{cloud, render};
use crate::agent_library::{self, Item, Saving};
use crate::ideas::types::short_id;
use crate::team_docs::{now, Failure};
use crate::App;

/// What a graphic's tool needs of the turn.
pub struct Turn {
    pub id: String,
    pub by: String,
    pub folder: PathBuf,
    /// The thumbnail's channel, when it's a channel's.
    pub channel: Option<String>,
}

/// The library's file for a graphic's code, and for its size.
const CODE: &str = "graphic.html";
const SIZE: &str = "graphic.json";

/// Where a thumbnail's graphics are read from, nearest first: its channel's Thumbnails lane and its group's, else the
/// house's.
pub fn places_of(channel: Option<&str>) -> Vec<String> {
    match channel {
        None => vec!["thumbnails".to_owned()],
        Some(channel) => crate::addons::places_of(channel, "thumbnails"),
    }
}

/// The graphics a thumbnail may use: of each name, the nearest.
async fn taught_graphics(app: &App, channel: Option<&str>) -> Result<Vec<Item>, String> {
    let places = places_of(channel);
    let nearness = |item: &Item| {
        agent_library::own_place_of(&item.key)
            .and_then(|place| places.iter().position(|one| one == place))
    };
    let all = agent_library::list(app, "template", false).await?;
    let mut best: HashMap<String, (usize, String)> = HashMap::new();
    for item in &all {
        let Some(near) = nearness(item) else { continue };
        if best.get(&item.name).is_none_or(|(was, _)| near < *was) {
            best.insert(item.name.clone(), (near, item.key.clone()));
        }
    }
    Ok(all
        .into_iter()
        .filter(|item| {
            best.get(&item.name)
                .is_some_and(|(_, key)| *key == item.key)
        })
        .collect())
}

fn valid_name(name: &str) -> bool {
    crate::team_docs::matches(crate::re!(r"^[a-z0-9][a-z0-9-]{0,59}$"), name)
}

/// The graphics tools, as Claude's list says them.
pub fn tools() -> Vec<Value> {
    let (most_w, most_h) = render::GRAPHIC_MOST;
    vec![
        json!({
            "name": "make_graphic",
            "description": "Draw a graphic from code: HTML and CSS (script too) at its own size in px, on nothing (what you leave empty stays see-through), added to the thumbnail's images. Place it with an image layer (its id as source, fit \"stretch\" or \"contain\") like any picture: a stamp, an arrow or a circle on the evidence, a frame, a REC overlay, a split, a badge. The house's fonts are there by name (\"Montserrat\", \"Arabic-font-2013\", \"ITC Avant Garde Gothic\"). It's drawn once it has loaded and its fonts are in; code that draws later says when with parent.postMessage(\"ready\", \"*\"). It can't reach the network's pages or Edit. replaces: a graphic's image id, changed: every layer on it takes the new one. Read the file it names.",
            "inputSchema": {
                "type": "object", "additionalProperties": false,
                "properties": {
                    "name": { "type": "string", "description": "What it is, in a few words." },
                    "code": { "type": "string", "description": "The graphic: an HTML fragment or page." },
                    "width": { "type": "number", "description": format!("px, up to {most_w}") },
                    "height": { "type": "number", "description": format!("px, up to {most_h}") },
                    "replaces": { "type": "string", "description": "A graphic's image id: this is its new version." },
                },
                "required": ["name", "code", "width", "height"],
            },
        }),
        json!({
            "name": "graphic_code",
            "description": "A graphic's code, to change it (make_graphic with replaces).",
            "inputSchema": { "type": "object", "additionalProperties": false, "properties": { "image": { "type": "string" } }, "required": ["image"] },
        }),
        json!({
            "name": "graphics",
            "description": "The graphics this channel's thumbnails have been taught (the house's, for a thumbnail of no channel): each with its note on what it is and where it goes. query narrows them.",
            "inputSchema": { "type": "object", "additionalProperties": false, "properties": { "query": { "type": "string" } } },
        }),
        json!({
            "name": "use_graphic",
            "description": "One of the taught graphics (graphics lists them) drawn into this thumbnail's images, to place with an image layer. Its code comes with it to change here (graphic_code, make_graphic with replaces); changing it here doesn't change what's taught.",
            "inputSchema": { "type": "object", "additionalProperties": false, "properties": { "name": { "type": "string" } }, "required": ["name"] },
        }),
        json!({
            "name": "save_graphic",
            "description": "Teach a graphic, when the person asks to keep it (\"keep this\", \"save it as an overlay\", \"use this from now on\"): kept for this channel's thumbnails (the house's, for a thumbnail of no channel), with a note you will read later on what it is and where it goes (\"a red stamp: across the suspect's chest, tilted\"). The same name is its next version. A teacher's to do. When the person sends a picture to keep as an overlay, recreate it in code with make_graphic first (compare them close until they match), then teach that.",
            "inputSchema": {
                "type": "object", "additionalProperties": false,
                "properties": {
                    "image": { "type": "string", "description": "The graphic's image id." },
                    "name": { "type": "string", "description": "Lower-case words joined by hyphens (red-stamp, rec-overlay)." },
                    "note": { "type": "string", "description": "What it is and where it goes, a line." },
                    "category": { "type": "string" },
                    "reason": { "type": "string", "description": "What the person said, quoted." },
                    "for": { "type": "string", "enum": ["group", "channel"], "description": "A grouped channel's: \"group\" (the default) keeps it for every channel in the group, \"channel\" for this one alone." },
                },
                "required": ["image", "name", "note"],
            },
        }),
    ]
}

pub const NAMES: [&str; 5] = [
    "make_graphic",
    "graphic_code",
    "graphics",
    "use_graphic",
    "save_graphic",
];

/// A graphic's code, from the cloud.
async fn code_of(app: &App, image: &ThumbImage) -> Result<String, String> {
    let Some(key) = image
        .graphic
        .as_ref()
        .and_then(|one| one.get("code"))
        .and_then(Value::as_str)
    else {
        return Err(format!(
            "{} isn't a graphic: only a graphic made from code has code.",
            image.id
        ));
    };
    let bytes = cloud::bytes_of(app, key)
        .await
        .map_err(|error| error.message())?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Every layer on one picture, in every version, on another: how many.
pub fn repoint(thumb: &mut Thumbnail, from: &str, to: &str) -> usize {
    let mut moved = 0;
    let designs = std::iter::once(&mut thumb.design).chain(
        thumb
            .versions
            .iter_mut()
            .flatten()
            .map(|one| &mut one.design),
    );
    for design in designs {
        for layer in &mut design.layers {
            if layer.get("kind").and_then(Value::as_str) == Some("image")
                && layer.get("source").and_then(Value::as_str) == Some(from)
            {
                if let Some(object) = layer.as_object_mut() {
                    object.insert("source".into(), json!(to));
                    moved += 1;
                }
            }
        }
    }
    moved
}

/// Drawn, both kept (the picture and its code), and added to the thumbnail; layers on the one it replaces take it.
async fn keep(
    app: &Arc<App>,
    turn: &Turn,
    name: &str,
    code: &str,
    (width, height): (f64, f64),
    replaces: Option<&ThumbImage>,
    library: Option<(String, u64)>,
) -> Result<(ThumbImage, PathBuf, usize), String> {
    let bytes = render::graphic(app, code, width, height).await?;
    let (key, code_key) = futures_util::future::try_join(
        cloud::put(app, &turn.id, bytes.clone(), "image/png", "png"),
        cloud::put(app, &turn.id, code.as_bytes().to_vec(), "text/html", "html"),
    )
    .await?;
    let mut graphic = json!({ "code": code_key });
    if let (Some((key, n)), Some(object)) = (library, graphic.as_object_mut()) {
        object.insert("library".into(), json!({ "key": key, "n": n }));
    }
    let image = ThumbImage {
        id: short_id(),
        name: name.chars().take(80).collect(),
        key,
        from: "graphic".to_owned(),
        width: width.round(),
        height: height.round(),
        graphic: Some(graphic),
        at: now(),
        by: turn.by.clone(),
        ..ThumbImage::default()
    };
    let moved = Arc::new(parking_lot::Mutex::new(0));
    let (made, counted, from) = (
        image.clone(),
        Arc::clone(&moved),
        replaces.map(|one| one.id.clone()),
    );
    app.thumbnails
        .docs
        .change(
            &turn.id,
            &turn.by,
            Arc::new(move |thumb: &mut Thumbnail| {
                thumb.add_images([made.clone()]);
                if let Some(from) = &from {
                    *counted.lock() = repoint(thumb, from, &made.id);
                }
                Ok(true)
            }),
            None,
        )
        .await
        .map_err(|error| error.message())?;
    let path = turn.folder.join(format!("{}.png", image.id));
    std::fs::write(&path, &bytes).map_err(|error| error.to_string())?;
    let moved = *moved.lock();
    Ok((image, path, moved))
}

fn size(value: Option<&Value>, what: &str, most: f64) -> Result<f64, String> {
    match value.and_then(Value::as_f64) {
        Some(found) if found.is_finite() && (4.0..=most).contains(&found) => Ok(found.round()),
        _ => Err(format!("{what} is 4 to {most} px.")),
    }
}

/// A grouped channel's place for what's taught: its group's unless it's for this channel alone (channels.ts `keptIn`).
fn kept_in(app: &App, channel: &str, given: Option<&Value>) -> Result<(String, String), String> {
    let given = given.filter(|one| !one.is_null());
    if given.is_some_and(|one| one != "group" && one != "channel") {
        return Err("for is \"group\" or \"channel\"".to_owned());
    }
    let group = app.channels.known_groups().into_iter().find(|group| {
        group
            .get("channels")
            .and_then(Value::as_array)
            .is_some_and(|list| list.iter().any(|one| one.as_str() == Some(channel)))
    });
    let Some(group) = group else {
        return Ok((
            crate::addons::lane_key(channel, "thumbnails"),
            String::new(),
        ));
    };
    if given.is_some_and(|one| one == "channel") {
        return Ok((
            crate::addons::lane_key(channel, "thumbnails"),
            "for this channel only".to_owned(),
        ));
    }
    let key = group.get("key").and_then(Value::as_str).unwrap_or("");
    let name = group
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .unwrap_or(key);
    Ok((
        crate::addons::lane_key(key, "thumbnails"),
        format!("for the group ({name})"),
    ))
}

fn remade(dir: &Path) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())
}

/// One of the graphics tools, answered in words.
pub async fn call(
    app: &Arc<App>,
    turn: &Turn,
    thumb: &Thumbnail,
    name: &str,
    args: &Value,
) -> Result<String, String> {
    if ["graphics", "use_graphic", "save_graphic"].contains(&name) && !agent_library::enabled(app) {
        return Err("Taught graphics need this computer signed in to Edit.".to_owned());
    }
    let image = |id: Option<&Value>| -> Result<ThumbImage, String> {
        let wanted = id.and_then(Value::as_str).unwrap_or("");
        thumb.image(wanted).cloned().ok_or_else(|| {
            let shown = id.map_or_else(
                || "undefined".to_owned(),
                |one| one.as_str().map_or_else(|| one.to_string(), str::to_owned),
            );
            format!("There's no image {shown}: give one of the thumbnail's image ids.")
        })
    };
    let (most_w, most_h) = render::GRAPHIC_MOST;
    match name {
        "make_graphic" => {
            let code = args.get("code").and_then(Value::as_str).unwrap_or("");
            if code.trim().is_empty() {
                return Err("code is the graphic's HTML.".to_owned());
            }
            if code.encode_utf16().count() > 200_000 {
                return Err("A graphic's code is at most 200,000 characters: draw it, don't embed pictures in it.".to_owned());
            }
            let label = args
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|one| !one.is_empty())
                .unwrap_or("graphic");
            let replaces = match args.get("replaces") {
                None => None,
                Some(given) => Some(image(Some(given))?),
            };
            if let Some(replaces) = replaces.as_ref().filter(|one| one.graphic.is_none()) {
                return Err(format!(
                    "{} isn't a graphic: replaces names a graphic's image.",
                    replaces.id
                ));
            }
            let width = size(args.get("width"), "width", most_w)?;
            let height = size(args.get("height"), "height", most_h)?;
            let (made, path, moved) = keep(
                app,
                turn,
                label,
                code,
                (width, height),
                replaces.as_ref(),
                None,
            )
            .await?;
            let tail = match &replaces {
                Some(replaces) => format!(
                    ": {moved} layer{} on {} now show it",
                    if moved == 1 { "" } else { "s" },
                    replaces.id
                ),
                None => ": place it with an image layer".to_owned(),
            };
            Ok(format!(
                "Drew {} “{}” ({}×{}, see-through where it's empty){tail}. Read it: {}",
                made.id,
                made.name,
                made.width,
                made.height,
                path.display()
            ))
        }
        "graphic_code" => code_of(app, &image(args.get("image"))?).await,
        "graphics" => {
            let words: Vec<String> = args
                .get("query")
                .and_then(Value::as_str)
                .map(|query| {
                    query
                        .to_lowercase()
                        .split_whitespace()
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let all = taught_graphics(app, turn.channel.as_deref()).await?;
            if all.is_empty() {
                return Ok(if turn.channel.is_none() {
                    "No graphics are taught yet.".to_owned()
                } else {
                    "This channel's thumbnails have no graphics taught yet (another channel's, only with other_channels when the person points you at one).".to_owned()
                });
            }
            let found: Vec<&Item> = all
                .iter()
                .filter(|one| {
                    let hay = format!(
                        "{} {} {}",
                        one.name,
                        one.note.as_deref().unwrap_or(""),
                        one.category.as_deref().unwrap_or("")
                    )
                    .to_lowercase();
                    words.iter().all(|word| hay.contains(word))
                })
                .collect();
            if found.is_empty() {
                let names: Vec<&str> = all.iter().map(|one| one.name.as_str()).collect();
                return Ok(format!(
                    "None match: the graphics are {}.",
                    names.join(", ")
                ));
            }
            Ok(found
                .iter()
                .map(|one| {
                    format!(
                        "- {}{}: {}",
                        one.name,
                        one.category
                            .as_deref()
                            .filter(|one| !one.is_empty())
                            .map(|category| format!(" [{category}]"))
                            .unwrap_or_default(),
                        one.note.as_deref().unwrap_or("")
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"))
        }
        "use_graphic" => {
            let wanted = args
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !valid_name(wanted) {
                return Err("name is one the graphics tool lists.".to_owned());
            }
            let taught = taught_graphics(app, turn.channel.as_deref())
                .await?
                .into_iter()
                .find(|one| one.name == wanted);
            let places = places_of(turn.channel.as_deref());
            let key = taught.as_ref().map_or_else(
                || {
                    agent_library::own_key(
                        "template",
                        places.first().map_or("thumbnails", String::as_str),
                        wanted,
                    )
                },
                |one| one.key.clone(),
            );
            let dir = turn.folder.join(format!("graphic-{wanted}"));
            let _ = std::fs::remove_dir_all(&dir);
            // The version in use as just listed: held once read.
            let version =
                agent_library::fetch_into(app, &key, taught.as_ref().map(|one| one.current), &dir)
                    .await?;
            let Some(version) = version else {
                return Err(format!("There's no graphic {wanted}: graphics lists them."));
            };
            let code =
                std::fs::read_to_string(dir.join(CODE)).map_err(|error| error.to_string())?;
            let kept: Value = std::fs::read(dir.join(SIZE))
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or(Value::Null);
            let width = size(kept.get("width"), "its width", most_w)?;
            let height = size(kept.get("height"), "its height", most_h)?;
            let (made, path, _) = keep(
                app,
                turn,
                wanted,
                &code,
                (width, height),
                None,
                Some((key, version.n)),
            )
            .await?;
            Ok(format!(
                "{wanted} (version {}) is {} here ({}×{}): place it with an image layer. Read it: {}",
                version.n,
                made.id,
                made.width,
                made.height,
                path.display()
            ))
        }
        "save_graphic" => {
            if !crate::channels::teacher(app) {
                return Err("Teaching a graphic is a teacher's to do (agent.teach; admins have it): this computer's account isn't one. Say so to the person: an admin can make them a teacher at accounts.spheceo.com.".to_owned());
            }
            let found = image(args.get("image"))?;
            let wanted = args
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !valid_name(wanted) {
                return Err(
                    "name is lower-case letters, digits and hyphens (red-stamp).".to_owned(),
                );
            }
            let note = args
                .get("note")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if note.is_empty() || note.chars().count() > 160 {
                return Err(
                    "note is a line on what it is and where it goes (at most 160 characters)."
                        .to_owned(),
                );
            }
            let dir = turn.folder.join(format!("teach-{wanted}"));
            remade(&dir)?;
            std::fs::write(dir.join(CODE), code_of(app, &found).await?)
                .map_err(|error| error.to_string())?;
            std::fs::write(
                dir.join(SIZE),
                format!(
                    "{}\n",
                    json!({ "width": found.width, "height": found.height })
                ),
            )
            .map_err(|error| error.to_string())?;
            let (place, words) = match turn.channel.as_deref() {
                None => ("thumbnails".to_owned(), String::new()),
                Some(channel) => kept_in(app, channel, args.get("for"))?,
            };
            let key = agent_library::own_key("template", &place, wanted);
            let text = |field: &str| {
                args.get(field)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|one| !one.is_empty())
                    .map(str::to_owned)
            };
            let saving = Saving {
                latest: None,
                reason: text("reason"),
                from: None,
                source: None,
                note: Some(note.to_owned()),
                brief: None,
                category: text("category").map(|one| one.chars().take(40).collect()),
            };
            let (n, made) = agent_library::save(app, &key, wanted, &dir, saving, None).await?;
            let whose = if turn.channel.is_none() {
                "every thumbnail of no channel"
            } else {
                "this channel's thumbnails"
            };
            Ok(if made {
                format!(
                    "{wanted} is version {n} of {whose}' graphics{}: use_graphic brings it into any of them.",
                    if words.is_empty() { String::new() } else { format!(", {words}") }
                )
            } else {
                format!("{wanted} is already exactly this (version {n}).")
            })
        }
        _ => Err(format!("There's no tool called {name}.")),
    }
}

/// What's said when the thumbnail a tool is on was deleted.
pub fn deleted() -> Failure {
    Failure::Missing("This thumbnail was deleted.".to_owned())
}
