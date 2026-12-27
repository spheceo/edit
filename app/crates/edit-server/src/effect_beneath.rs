//! The picture beneath an effect (effect_inputs.ts `beneath`, `effect_beneath`): whatever the tracks below the effect's
//! clip show for its span, rendered from the timeline into its folder as `beneath.mp4` (no sound, a keyframe every 10
//! frames for seeking), which its page plays and draws as it likes: blurred, bent, refracted, cut up.
//!
//! What it was made of is its folder's `.beneath.json` (`{key}`), part of the effect's code: a new one is a new render,
//! so it's written only when what's beneath changed, never because this computer would have worded it otherwise. Its
//! key is of the clips below in the span (their order of tracks and whether each shows), the footage they play by what
//! it is (its cloud source, never this computer's path), and a graphic below by its code. A mark this computer didn't
//! write, on an effect whose render is of its code, is taken as what's beneath it now (`beneath-adopted.json` in the
//! cache), and only a change from that makes it again. A graphic below not drawn yet shows as its clear still: what's
//! made over it is marked `over_stand_in`, and made again once that one is drawn. An effect that reads only part of the
//! frame says so in `beneath-region.json` (`{x,y,width,height}` or `{regions:[…]}`, project pixels from the centre): a
//! pure regional blur outside it is then left out of the key.
//!
//! A span up to five minutes is made at 40 Mbit/s (bodycam grain stays as it was under an effect), a longer one at the
//! export's own high quality. One render of what's beneath at a time per project, in the order asked.
//!
//! Before a project's effects render (`keep`, from `effects::render::start_renders`), each that draws what's beneath
//! it has it made again if that changed, lowest lane first.
//!
//! Not here yet (Bun did these): cloud footage cut into excerpts straight from R2 (it's read as an export reads it);
//! marks keyed by Bun's older key versions taken as they are (Bun's are adopted only while its render holds); made
//! again before a single frame of an effect is drawn for a look (`drawFramesNow`).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, LazyLock};
use std::time::Duration;

use edit_core::{Clip, ClipContent, Project, TrackKind};
use edit_engine::export::{ExportOptions, Format, Quality};
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use crate::effects::{self, hex, BENEATH, BENEATH_MARK, ENTRY};
use crate::mcp::stable_stringify;
use crate::App;

/// How what's beneath is keyed now (effect_inputs.ts `KEY_VERSION`).
const KEY_VERSION: u64 = 4;
/// The file an effect may use to declare which part of `beneath.mp4` it reads.
pub const BENEATH_REGION: &str = "beneath-region.json";
/// Marks taken as they are, in the cache.
const ADOPTED: &str = "beneath-adopted.json";
/// A span at most this long is made fine (`FINE_RATE`); a longer one at the export's own quality, for the disk.
const FINE_SECONDS: f64 = 300.0;
const FINE_RATE: f64 = 40_000_000.0;
/// A render of what's beneath taking longer is stopped.
const MOST: Duration = Duration::from_secs(10 * 60);

/// One render of what's beneath at a time per project, in the order asked.
static SLOTS: LazyLock<Mutex<HashMap<String, Arc<Semaphore>>>> = LazyLock::new(Mutex::default);

fn slot(project: &str) -> Arc<Semaphore> {
    Arc::clone(
        SLOTS
            .lock()
            .entry(project.to_owned())
            .or_insert_with(|| Arc::new(Semaphore::new(1))),
    )
}

/// A rectangle in project pixels, centred as transforms and blur regions are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Region {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// The regions an effect declares it reads of what's beneath (width or height 0: the whole frame); None when nothing
/// is declared, which keys all of it.
pub fn regions(dir: &Path) -> Option<Vec<Region>> {
    let parsed: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join(BENEATH_REGION)).ok()?).ok()?;
    let list: Vec<&Value> = match parsed.get("regions").and_then(Value::as_array) {
        Some(all) => all.iter().collect(),
        None => vec![&parsed],
    };
    let found: Vec<Region> = list
        .into_iter()
        .filter_map(|one| {
            let number = |key: &str| {
                one.get(key)
                    .and_then(Value::as_f64)
                    .filter(|value| value.is_finite())
            };
            Some(Region {
                x: number("x")?,
                y: number("y")?,
                width: number("width")?,
                height: number("height")?,
            })
        })
        .collect();
    (!found.is_empty()).then_some(found)
}

fn overlaps(a: Region, b: Region) -> bool {
    (a.x - b.x).abs() * 2.0 < a.width + b.width && (a.y - b.y).abs() * 2.0 < a.height + b.height
}

/// Whether an adjustment clip (as JSON) is only a static regional blur, an identity grade beside it.
fn pure_blur(clip: &Value) -> bool {
    if clip.get("type").and_then(Value::as_str) != Some("adjustment") {
        return false;
    }
    let Some(blur) = clip.get("blur").filter(|blur| blur.is_object()) else {
        return false;
    };
    if blur.get("radius").and_then(Value::as_f64).unwrap_or(0.0) <= 0.0 {
        return false;
    }
    if ["shake", "glitch"]
        .iter()
        .any(|key| clip.get(*key).is_some_and(|value| !value.is_null()))
    {
        return false;
    }
    if clip
        .get("keyframes")
        .and_then(Value::as_object)
        .is_some_and(|all| {
            all.keys()
                .any(|path| path == "blur" || path.starts_with("blur."))
        })
    {
        return false;
    }
    let grade = clip.get("grade");
    [
        "exposure",
        "contrast",
        "saturation",
        "temperature",
        "vignette",
        "focus_exposure",
        "vignette_saturation",
        "leak",
        "grain",
        "scanlines",
        "fade",
        "chromatic",
        "sharpen",
        "lens",
    ]
    .iter()
    .all(|key| {
        grade
            .and_then(|grade| grade.get(*key))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            == 0.0
    })
}

/// Clips below that can affect `regions`: only a pure static blur is scoped, by its box widened by its feather and
/// radius (the blur samples across the edge). Everything else stays in the key.
fn clips_read<'a>(
    clips: Vec<&'a Clip>,
    project: &Project,
    regions: Option<&[Region]>,
) -> Vec<&'a Clip> {
    let Some(regions) = regions else {
        return clips;
    };
    let whole = Region {
        x: 0.0,
        y: 0.0,
        width: f64::from(project.settings.width),
        height: f64::from(project.settings.height),
    };
    let read: Vec<Region> = regions
        .iter()
        .map(|one| {
            if one.width == 0.0 || one.height == 0.0 {
                whole
            } else {
                *one
            }
        })
        .collect();
    clips
        .into_iter()
        .filter(|clip| {
            if !matches!(clip.content, ClipContent::Adjustment { .. }) {
                return true;
            }
            let json = serde_json::to_value(clip).unwrap_or(Value::Null);
            if !pure_blur(&json) {
                return true;
            }
            let blur = json.get("blur").unwrap_or(&Value::Null);
            let number = |key: &str| blur.get(key).and_then(Value::as_f64).unwrap_or(0.0);
            let (width, height) = (number("width"), number("height"));
            if width == 0.0 || height == 0.0 {
                return true;
            }
            let spread = number("feather") + number("radius") + 2.0;
            let changed = Region {
                x: number("x"),
                y: number("y"),
                width: width + spread * 2.0,
                height: height + spread * 2.0,
            };
            read.iter().any(|region| overlaps(*region, changed))
        })
        .collect()
}

/// Sixteen hex digits of `value` (effect_inputs.ts `hashed`).
fn hashed(value: &Value) -> String {
    hex(Sha256::digest(stable_stringify(value).as_bytes())
        .get(..8)
        .unwrap_or_default())
}

/// The effect's clip, and the project as only the tracks below it: what it's laid over.
struct Under {
    start: i64,
    end: i64,
    project: Project,
    key: String,
}

/// The ids of the project's video tracks, bottom first.
fn lanes(project: &Project) -> Vec<&str> {
    project
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video)
        .map(|track| track.id.as_str())
        .collect()
}

/// Effect `name`'s first clip on a video track.
fn clip_of<'a>(project: &'a Project, name: &str) -> Option<&'a Clip> {
    let media = project
        .media
        .iter()
        .find(|one| one.effect.as_deref() == Some(name))?;
    project.clips.iter().find(|one| {
        matches!(one.content, ClipContent::Video { .. })
            && one.media_id() == Some(media.id.as_str())
    })
}

/// The video tracks below `clip`'s.
fn below_of<'a>(order: &[&'a str], clip: &Clip) -> HashSet<&'a str> {
    let at = order.iter().position(|id| *id == clip.track).unwrap_or(0);
    order.iter().take(at).copied().collect()
}

/// What's beneath effect `name` now (None when it isn't placed). `code_of`: a graphic's code as it is here (`whole`
/// false: without what's beneath it).
fn under(
    project: &Project,
    name: &str,
    code_of: &dyn Fn(&str, bool) -> Option<String>,
    regions: Option<&[Region]>,
) -> Option<Under> {
    let clip = clip_of(project, name)?;
    let order = lanes(project);
    let below = below_of(&order, clip);
    let (start, end) = (clip.start, clip.end());
    let clips = clips_read(
        project
            .clips
            .iter()
            .filter(|one| {
                below.contains(one.track.as_str()) && one.start < end && one.end() > start
            })
            .collect(),
        project,
        regions,
    );
    let used: HashSet<&str> = clips.iter().filter_map(|one| one.media_id()).collect();
    let media: Vec<&edit_core::Media> = project
        .media
        .iter()
        .filter(|one| used.contains(one.id.as_str()))
        .collect();
    // Which is drawn over which: the order of the tracks below with something in its span, and whether each shows.
    let layers: Vec<Value> = order
        .iter()
        .filter(|id| below.contains(**id) && clips.iter().any(|one| one.track == **id))
        .map(|id| {
            json!([
                id,
                project
                    .tracks
                    .iter()
                    .any(|track| track.id == *id && track.hidden)
            ])
        })
        .collect();
    let mut by_id = clips.clone();
    by_id.sort_by(|a, b| a.id.cmp(&b.id));
    // A graphic below by its code; a cleaned strip by its media alone; footage by what it is, not where it's kept.
    let own = order
        .iter()
        .position(|id| *id == clip.track)
        .map_or(-1, |at| at as i64);
    let lane = |effect: &str| -> i64 {
        clip_of(project, effect)
            .and_then(|placed| order.iter().position(|id| *id == placed.track))
            .map_or(-1, |at| at as i64)
    };
    let mut what: Vec<Value> = media
        .iter()
        .map(|one| match &one.effect {
            Some(effect) => json!({
                "effect": effect,
                "code": if effect == name { None } else { code_of(effect, lane(effect) < own).or_else(|| one.effect_key.clone()) },
            }),
            None if one.cleans.is_some() => json!({ "id": one.id, "strip": true, "effect_key": one.effect_key }),
            None => {
                let mut footage = json!({
                    "id": one.id,
                    "source": one.cloud.as_ref().map_or(one.path.as_str(), |cloud| cloud.source.as_str()),
                    "effect_key": one.effect_key,
                });
                // A logo or stamp hidden on it is hidden beneath the effect too. Footage with none keys as it did.
                if let (false, Some(fields)) = (one.masks.is_empty(), footage.as_object_mut()) {
                    fields.insert("masks".to_owned(), json!(one.masks));
                }
                footage
            }
        })
        .collect();
    what.sort_by_cached_key(stable_stringify);
    let named: HashMap<&str, String> = media
        .iter()
        .filter_map(|one| {
            one.effect
                .as_ref()
                .map(|effect| (one.id.as_str(), format!("effect:{effect}")))
        })
        .collect();
    let placed: Vec<Value> = by_id
        .iter()
        .map(|one| {
            let mut json = serde_json::to_value(one).unwrap_or(Value::Null);
            if let (Some(effect), Some(fields)) = (
                one.media_id().and_then(|media| named.get(media)),
                json.as_object_mut(),
            ) {
                fields.insert("media".to_owned(), Value::String(effect.clone()));
            }
            json
        })
        .collect();
    let key = hashed(&json!({
        "version": KEY_VERSION,
        "settings": project.settings,
        "start": start,
        "end": end,
        "layers": layers,
        "clips": placed,
        "media": what,
    }));
    Some(Under {
        start,
        end,
        project: beneath_project(project, &clips, &below, &used),
        key,
    })
}

/// The project as its render of what's beneath needs it: the clips in the span on the tracks below, the media they play
/// (and the strips cleaning them, or the footage a strip cleans), nothing of the script or its Drive file.
fn beneath_project(
    project: &Project,
    clips: &[&Clip],
    below: &HashSet<&str>,
    used: &HashSet<&str>,
) -> Project {
    let mut kept: HashSet<&str> = used.clone();
    for one in &project.media {
        let Some(cleans) = &one.cleans else {
            continue;
        };
        if used.contains(one.id.as_str()) {
            kept.insert(cleans.media.as_str());
        } else if used.contains(cleans.media.as_str()) {
            kept.insert(one.id.as_str());
        }
    }
    Project {
        clips: clips.iter().map(|one| (*one).clone()).collect(),
        tracks: project
            .tracks
            .iter()
            .filter(|one| below.contains(one.id.as_str()))
            .cloned()
            .collect(),
        media: project
            .media
            .iter()
            .filter(|one| kept.contains(one.id.as_str()))
            .cloned()
            .collect(),
        script: None,
        drive: None,
        ..project.clone()
    }
}

/// The graphics on lanes below effect `name`'s clip, in its span (effects.ts `graphicsBelow`).
pub(crate) fn graphics_below(project: &Project, name: &str) -> Vec<String> {
    let Some(clip) = clip_of(project, name) else {
        return Vec::new();
    };
    let order = lanes(project);
    let below = below_of(&order, clip);
    let graphics: HashMap<&str, &str> = project
        .media
        .iter()
        .filter_map(|one| {
            one.effect
                .as_deref()
                .map(|effect| (one.id.as_str(), effect))
        })
        .collect();
    let mut found: Vec<String> = Vec::new();
    for one in &project.clips {
        if !matches!(one.content, ClipContent::Video { .. })
            || !below.contains(one.track.as_str())
            || one.start >= clip.end()
            || one.end() <= clip.start
        {
            continue;
        }
        if let Some(effect) = one.media_id().and_then(|media| graphics.get(media)) {
            if *effect != name && !found.iter().any(|seen| seen == effect) {
                found.push((*effect).to_owned());
            }
        }
    }
    found
}

/// Graphics below effect `name` not drawn yet: shown as their clear stills (effects.ts `belowNotDrawn`).
fn below_not_drawn(app: &App, project: &str, name: &str) -> Vec<String> {
    let Some(live) = app.store.get(project) else {
        return Vec::new();
    };
    let below = graphics_below(&live.project, name);
    if below.is_empty() {
        return Vec::new();
    }
    app.effects
        .needed_for(&app.store, project, |name| {
            below.iter().any(|other| other == name)
        })
        .into_iter()
        .filter(|effect| !effect.fresh && effect.current.is_some())
        .map(|effect| effect.name)
        .collect()
}

/// Whether effect `name`'s render on the timeline is of its code as it is here (effects.ts `rendersItsCode`).
fn renders_its_code(app: &App, project: &str, name: &str) -> bool {
    app.effects
        .needed_for(&app.store, project, |candidate| candidate == name)
        .into_iter()
        .any(|effect| effect.current.is_some() && effect.fresh)
}

fn sha256_hex(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

fn read_adopted(cache: &Path) -> Map<String, Value> {
    std::fs::read_to_string(cache.join(ADOPTED))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_adopted(cache: &Path, adopted: &Map<String, Value>) {
    let _ = std::fs::create_dir_all(cache);
    let _ = crate::files::write_atomic(
        &cache.join(ADOPTED),
        Value::Object(adopted.clone()).to_string().as_bytes(),
    );
}

/// A mark made here is what was beneath: only a change from it makes it again.
fn own_mark(app: &App, project: &str, name: &str, text: &str, key: &str) {
    let cache = app.store.cache_dir();
    let mut adopted = read_adopted(&cache);
    adopted.insert(
        format!("{project}/{name}"),
        json!({ "mark": sha256_hex(text), "key": key, "v": KEY_VERSION }),
    );
    write_adopted(&cache, &adopted);
}

/// The key a mark says, if it can be read.
fn said_key(text: Option<&str>) -> Option<String> {
    serde_json::from_str::<Value>(text?)
        .ok()?
        .get("key")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// Whether a mark says its video was made over a graphic still on its clear picture.
fn over_stand_in(text: Option<&str>) -> bool {
    text.and_then(|text| serde_json::from_str::<Value>(text).ok())
        .is_some_and(|mark| mark.get("over_stand_in") == Some(&Value::Bool(true)))
}

/// Whether a mark says what's beneath now (`key`), taking one made elsewhere (see the top).
fn mark_holds(app: &App, project: &str, name: &str, text: Option<&str>, key: &str) -> bool {
    let Some(text) = text else {
        return false;
    };
    let Ok(parsed) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    if parsed.get("key").and_then(Value::as_str) == Some(key) {
        return true;
    }
    let cache = app.store.cache_dir();
    let mut adopted = read_adopted(&cache);
    let id = format!("{project}/{name}");
    let mark = sha256_hex(text);
    let taken = adopted
        .get(&id)
        .filter(|taken| taken.get("mark").and_then(Value::as_str) == Some(mark.as_str()));
    if let Some(taken) = taken {
        if taken.get("v").and_then(Value::as_u64) == Some(KEY_VERSION) {
            return taken.get("key").and_then(Value::as_str) == Some(key);
        }
    }
    if taken.is_some() || !renders_its_code(app, project, name) {
        return false;
    }
    adopted.insert(id, json!({ "mark": mark, "key": key, "v": KEY_VERSION }));
    write_adopted(&cache, &adopted);
    true
}

/// What an export of what's beneath is asked: H.264 at the project's size and high quality, no sound, a keyframe
/// every 10 frames, all of the clip's span.
fn options_for(start: i64, end: i64) -> ExportOptions {
    ExportOptions {
        format: Format::H264,
        size: None,
        range: Some([start, end]),
        quality: Quality::High,
        audio: false,
        loudness: None,
        key_interval: Some(10),
        ..ExportOptions::default()
    }
}

/// Renders `project` (what's beneath, its media already the files to read) to `output`, stopped after `MOST`.
fn render(
    app: &App,
    id: &str,
    project: &Project,
    start: i64,
    end: i64,
    output: &Path,
) -> Result<(), String> {
    let own = crate::missing_media::playable(app.store.home(), project);
    let mut options = options_for(start, end);
    let plan = edit_engine::render::export_plan(&own, &options)?;
    let fps = own.fps();
    let seconds = (plan.end - plan.start) as f64 / fps;
    if seconds <= FINE_SECONDS {
        // Sized on the span the plan renders, which ends where the tracks below do.
        options.target_mb = Some(FINE_RATE * seconds / (8_000_000.0 * 0.94));
    }
    let contents = crate::exports::contents_of(&own);
    let cache = app.store.cache_dir();
    let work = app.effects.renders.begin_preparation(id)?;
    let cancel = Arc::clone(&work.cancel);
    let (done, waited) = mpsc::channel::<()>();
    let timer = std::thread::spawn({
        let cancel = Arc::clone(&cancel);
        move || {
            if waited.recv_timeout(MOST) == Err(mpsc::RecvTimeoutError::Timeout) {
                cancel.store(true, Ordering::Release);
            }
        }
    });
    let result = edit_engine::util::catch("what's beneath an effect", || {
        edit_engine::media::as_background(|| {
            edit_engine::render::export_file_of(
                &own,
                &options,
                &plan,
                output,
                &cache,
                &HashMap::new(),
                &contents,
                &cancel,
                |_| {},
            )
        })
    })
    .and_then(|result| result);
    drop(done);
    let _ = timer.join();
    if app.effects.renders.stopped() {
        return Err("Edit is stopping".into());
    }
    if cancel.load(Ordering::Acquire) {
        return Err(format!(
            "its render took more than {} minutes",
            MOST.as_secs() / 60
        ));
    }
    result
}

/// What `beneath` did: whether it was made now, and the span's length in seconds.
#[derive(Clone, Copy, Debug)]
pub struct Beneath {
    pub made: bool,
    pub seconds: f64,
}

/// Renders what's beneath effect `name`'s clip into its folder unless it's already of what's there now. `for_render`:
/// only as an effect's render needs it, so not when its mark still holds and its render is of its code.
pub async fn beneath(
    app: &Arc<App>,
    project: &str,
    name: &str,
    for_render: bool,
) -> Result<Beneath, String> {
    let slot = slot(project);
    let _turn = slot
        .acquire_owned()
        .await
        .map_err(|error| error.to_string())?;
    let (app, project, name) = (Arc::clone(app), project.to_owned(), name.to_owned());
    tokio::task::spawn_blocking(move || beneath_now(&app, &project, &name, for_render))
        .await
        .map_err(|error| format!("it crashed ({error}); this is a bug in Edit"))?
}

/// Before a project's effects render (effect_inputs.ts `keepBeneath`): each that draws what's beneath it (its folder
/// has a mark) gets it made again if that changed, lowest lane first, so a graphic is made over those below it as they
/// end up. One with a graphic below it not drawn yet waits for that: its picture would be of the clear still. `only`:
/// that effect alone; `redraw`: made whatever its render.
pub async fn keep(app: &Arc<App>, project: &str, only: Option<&str>, redraw: bool) {
    let names = {
        let (app, project, only) = (Arc::clone(app), project.to_owned(), only.map(str::to_owned));
        tokio::task::spawn_blocking(move || -> Vec<String> {
            let Some(live) = app.store.get(&project) else {
                return Vec::new();
            };
            let order = lanes(&live.project);
            let mut names: Vec<(i64, String)> = effects::on_timeline(&live.project)
                .into_iter()
                .filter(|name| only.as_deref().is_none_or(|only| only == name))
                .filter(|name| {
                    effects::folder(&app.store, &project, name)
                        .is_ok_and(|dir| dir.join(BENEATH_MARK).exists())
                })
                .map(|name| {
                    let lane = clip_of(&live.project, &name)
                        .and_then(|clip| order.iter().position(|id| *id == clip.track))
                        .map_or(-1, |at| at as i64);
                    (lane, name)
                })
                .collect();
            names.sort_by_key(|(lane, _)| *lane);
            names.into_iter().map(|(_, name)| name).collect()
        })
        .await
        .unwrap_or_default()
    };
    for name in names {
        if app.effects.renders.stopped() {
            break;
        }
        let waits = {
            let (app, project, name) = (Arc::clone(app), project.to_owned(), name.clone());
            tokio::task::spawn_blocking(move || !below_not_drawn(&app, &project, &name).is_empty())
                .await
                .unwrap_or(true)
        };
        if waits {
            continue;
        }
        if let Err(error) = beneath(app, project, &name, !redraw).await {
            crate::diag::warn(
                "effects",
                &format!("{project}: what's beneath {name}: {error}"),
            );
        }
    }
}

fn beneath_now(app: &App, project: &str, name: &str, for_render: bool) -> Result<Beneath, String> {
    let live = app.store.get(project).ok_or("no such project")?;
    let dir = effects::folder(&app.store, project, name)?;
    if !dir.join(ENTRY).exists() {
        return Err(format!("no effect \"{name}\""));
    }
    let code_of =
        |effect: &str, whole: bool| app.effects.code_now(&app.store, project, effect, whole);
    let found = under(&live.project, name, &code_of, regions(&dir).as_deref()).ok_or_else(|| {
        format!("{name} isn't on the timeline: place it first (what's beneath it is what's on the tracks below its clip)")
    })?;
    // A graphic below it not drawn yet shows as its clear still: made now, marked so, and again once it's drawn.
    let early = !below_not_drawn(app, project, name).is_empty();
    let seconds = (found.end - found.start) as f64 / live.project.fps();
    let key_file = dir.join(BENEATH_MARK);
    let text = std::fs::read_to_string(&key_file).ok();
    let holds = if early {
        said_key(text.as_deref()).as_deref() == Some(found.key.as_str())
    } else {
        mark_holds(app, project, name, text.as_deref(), &found.key)
            && !over_stand_in(text.as_deref())
    };
    if holds && dir.join(BENEATH).exists() {
        return Ok(Beneath {
            made: false,
            seconds,
        });
    }
    if holds && !early && for_render && renders_its_code(app, project, name) {
        return Ok(Beneath {
            made: false,
            seconds,
        });
    }
    let work = app.store.cache_dir().join("beneath");
    std::fs::create_dir_all(&work).map_err(|error| error.to_string())?;
    let exported = work.join(format!("{project}-{name}-{}.mp4", found.key));
    let partial = dir.join(format!("{BENEATH}.partial.mp4"));
    let result = (|| -> Result<(), String> {
        render(
            app,
            project,
            &found.project,
            found.start,
            found.end,
            &exported,
        )?;
        let dest = dir.join(BENEATH);
        if let Err(error) = std::fs::rename(&exported, &dest) {
            if error.kind() != std::io::ErrorKind::CrossesDevices {
                return Err(error.to_string());
            }
            std::fs::copy(&exported, &partial).map_err(|error| error.to_string())?;
            std::fs::rename(&partial, &dest).map_err(|error| error.to_string())?;
        }
        // The video alone when the mark still holds (it's never kept in the cloud: made again on each computer).
        if !holds || early {
            let mark = if early {
                json!({ "key": found.key, "over_stand_in": true })
            } else {
                json!({ "key": found.key })
            }
            .to_string();
            crate::files::write_atomic(&key_file, mark.as_bytes())
                .map_err(|error| error.to_string())?;
            own_mark(app, project, name, &mark, &found.key);
        }
        Ok(())
    })();
    let _ = std::fs::remove_file(&exported);
    let _ = std::fs::remove_file(&partial);
    result.map(|()| Beneath {
        made: true,
        seconds,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dec 23: a logo blurred on the footage still showed under the key lines drawn over it.
    #[test]
    fn a_blur_put_on_the_footage_makes_what_is_beneath_again() {
        let project = |masks: Value| -> Project {
            serde_json::from_value(json!({
                "version": 1, "id": "p", "name": "p", "settings": { "width": 1920, "height": 1080, "fps": 30 },
                "tracks": [{ "id": "v1", "kind": "video" }, { "id": "v2", "kind": "video" }],
                "media": [
                    { "id": "m1", "name": "a.mp4", "path": "/a.mp4", "kind": "video", "duration": 60, "masks": masks },
                    { "id": "m2", "name": "line", "path": "/line.png", "kind": "image", "duration": 2, "effect": "line" },
                ],
                "clips": [
                    { "id": "c1", "track": "v1", "start": 0, "duration": 300, "type": "video", "media": "m1", "source_in": 0.0 },
                    { "id": "c2", "track": "v2", "start": 30, "duration": 60, "type": "video", "media": "m2", "source_in": 0.0 },
                ],
            }))
            .unwrap()
        };
        let key = |masks: Value| {
            under(&project(masks), "line", &|_, _| None, None)
                .unwrap()
                .key
        };
        let logo = |x: f64| json!([{ "x": x, "y": 0, "width": 200, "height": 90, "radius": 20 }]);
        assert_ne!(key(json!([])), key(logo(0.0)));
        assert_ne!(key(logo(0.0)), key(logo(40.0)));
        assert_eq!(key(logo(0.0)), key(logo(0.0)));
    }

    #[test]
    fn regions_are_effect_inputs_ts() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(regions(dir.path()), None);
        std::fs::write(
            dir.path().join(BENEATH_REGION),
            r#"{"x":0,"y":0,"width":500,"height":300}"#,
        )
        .unwrap();
        assert_eq!(
            regions(dir.path()),
            Some(vec![Region {
                x: 0.0,
                y: 0.0,
                width: 500.0,
                height: 300.0
            }])
        );
        std::fs::write(
            dir.path().join(BENEATH_REGION),
            r#"{"regions":[{"x":1,"y":2,"width":3,"height":4},{"x":"no"}]}"#,
        )
        .unwrap();
        assert_eq!(
            regions(dir.path()),
            Some(vec![Region {
                x: 1.0,
                y: 2.0,
                width: 3.0,
                height: 4.0
            }])
        );
        let a = Region {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        assert!(overlaps(
            a,
            Region {
                x: 90.0,
                y: 0.0,
                width: 100.0,
                height: 10.0
            }
        ));
        assert!(!overlaps(
            a,
            Region {
                x: 200.0,
                y: 0.0,
                width: 100.0,
                height: 10.0
            }
        ));
        assert!(pure_blur(
            &json!({"type": "adjustment", "blur": {"radius": 8}, "grade": {"exposure": 0}})
        ));
        assert!(!pure_blur(
            &json!({"type": "adjustment", "blur": {"radius": 8}, "grade": {"exposure": 0.2}})
        ));
        assert!(!pure_blur(
            &json!({"type": "adjustment", "blur": {"radius": 8}, "keyframes": {"blur.radius": []}})
        ));
        assert!(!pure_blur(&json!({"type": "video", "blur": {"radius": 8}})));
        assert!(over_stand_in(Some(r#"{"key":"a","over_stand_in":true}"#)));
        assert_eq!(said_key(Some(r#"{"key":"a"}"#)).as_deref(), Some("a"));
    }
}
