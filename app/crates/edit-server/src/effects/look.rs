//! Looking at an effect (effects.ts `look`, `drawFrames`, `add`): stills of its page as the agent sees them, the
//! frames Edit's own pictures need of one whose render isn't of its code yet, and its place among the project's media.
//!
//! Pages are kept loaded between looks (two, or three on a machine of 16 GB or more; five minutes idle at most), each
//! for one effect at a time: a second look at the same effect waits its turn on that page and finds it loaded, as long
//! as it's the same version of the code. A kept page nothing is using gives its browser lease back as soon as
//! something else waits on the machine's budget.
//!
//! A look draws in Chrome (WebKit gives a page's errors without their words, which the agent fixes its code by);
//! frames on demand draw as the render does, in WebKit where it's the render's (`render::webkit_draws`), else Chrome.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use serde::Serialize;
use serde_json::{json, Value};

use super::{folder, Frame, ENTRY, FAST_ENTRY};
use crate::browser::{self, Opening, Page, Stuck, WAITS};
use crate::App;

/// How long a kept page nobody uses stays open.
const IDLE: Duration = Duration::from_secs(5 * 60);
/// The profile prefix of the Chromes looks and frames are drawn in.
pub const PROFILE: &str = "edit-effect-";

/// An effect's page loaded in a kept page, ready, and what it said while it loaded.
#[derive(Clone, Debug, Default)]
pub struct Warm {
    map: bool,
    /// The version of the page it is (its code's, its address's): another is loaded afresh.
    pub version: String,
    pub duration: f64,
    pub typing: Vec<[f64; 2]>,
    pub seek: bool,
    pub problems: Vec<String>,
    pub errors: Vec<String>,
    pub animation: Option<String>,
}

struct Slot {
    owner: String,
    webkit: bool,
    width: u32,
    height: u32,
    interval: f64,
    page: Option<Page>,
    warm: Option<Warm>,
    busy: bool,
    used: Instant,
}

/// The pages kept for effects.
pub struct Looks {
    kept: Mutex<Vec<Slot>>,
    freed: Condvar,
    most: usize,
}

impl Default for Looks {
    fn default() -> Self {
        let most = if crate::browser::slots::total_memory() >= 16 << 30 {
            3
        } else {
            2
        };
        Self {
            kept: Mutex::new(Vec::new()),
            freed: Condvar::new(),
            most,
        }
    }
}

impl Looks {
    /// The kept pages nothing is using closed (their leases back), now.
    pub fn close_free(&self) {
        let closed: Vec<Slot> = {
            let mut kept = self.kept.lock();
            let (free, busy): (Vec<Slot>, Vec<Slot>) = kept.drain(..).partition(|slot| !slot.busy);
            *kept = busy;
            free
        };
        drop(closed);
        self.freed.notify_all();
    }

    /// An encoder only needs one slot. Recycle the oldest unused GPU
    /// preview, leaving active draws and all other cached pages alone.
    pub(crate) fn release_gpu_page(&self) {
        self.close_one_free(|slot| slot.page.as_ref().is_some_and(Page::holds_gpu_slot));
    }

    /// The page longest unused goes, for a render to draw in its place, once nobody has looked at anything in it for a
    /// moment. A look finds a place again the instant it asks (`render::hands`).
    pub(crate) fn release_for_render(&self) {
        const REST: Duration = Duration::from_secs(5);
        self.close_one_free(|slot| slot.used.elapsed() >= REST);
    }

    fn close_one_free(&self, eligible: impl Fn(&Slot) -> bool) {
        let closed = {
            let mut kept = self.kept.lock();
            let Some(i) = kept
                .iter()
                .enumerate()
                .filter(|(_, slot)| !slot.busy && eligible(slot))
                .min_by_key(|(_, slot)| slot.used)
                .map(|(i, _)| i)
            else {
                return;
            };
            kept.swap_remove(i)
        };
        drop(closed);
        self.freed.notify_all();
    }

    /// Those nobody has used for five minutes.
    pub fn close_idle(&self) {
        let closed: Vec<Slot> = {
            let mut kept = self.kept.lock();
            let (idle, rest): (Vec<Slot>, Vec<Slot>) = kept
                .drain(..)
                .partition(|slot| !slot.busy && slot.used.elapsed() >= IDLE);
            *kept = rest;
            idle
        };
        drop(closed);
        self.freed.notify_all();
    }

    /// Every kept page closed (the server is stopping).
    pub fn close_all(&self) {
        let closed: Vec<Slot> = self.kept.lock().drain(..).collect();
        for slot in &closed {
            if let Some(page) = &slot.page {
                page.close();
            }
        }
        drop(closed);
        self.freed.notify_all();
    }

    /// How many pages are kept now.
    pub fn count(&self) -> usize {
        self.kept.lock().len()
    }

    /// Takes `owner`'s slot (waiting its turn on it), a free one, or a new one; its page and what it has loaded.
    fn take(&self, owner: &str) -> (Option<Page>, Option<Warm>, bool, u32, u32, f64) {
        let mut kept = self.kept.lock();
        loop {
            if let Some(slot) = kept.iter_mut().find(|slot| slot.owner == owner) {
                if !slot.busy {
                    slot.busy = true;
                    return (
                        slot.page.take(),
                        slot.warm.take(),
                        slot.webkit,
                        slot.width,
                        slot.height,
                        slot.interval,
                    );
                }
            } else if kept.len() < self.most {
                kept.push(Slot {
                    owner: owner.to_owned(),
                    webkit: false,
                    width: 0,
                    height: 0,
                    interval: 0.0,
                    page: None,
                    warm: None,
                    busy: true,
                    used: Instant::now(),
                });
                return (None, None, false, 0, 0, 0.0);
            } else if let Some(slot) = kept
                .iter_mut()
                .filter(|slot| !slot.busy)
                .min_by_key(|slot| slot.used)
            {
                // Taken over from another effect: what it had loaded is gone.
                slot.owner = owner.to_owned();
                slot.busy = true;
                slot.warm = None;
                return (
                    slot.page.take(),
                    None,
                    slot.webkit,
                    slot.width,
                    slot.height,
                    slot.interval,
                );
            }
            // Woken as a kept page comes free.
            self.freed.wait_for(&mut kept, Duration::from_secs(1));
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "a slot's whole state, put back as it was taken"
    )]
    fn give_back(
        &self,
        owner: &str,
        page: Option<Page>,
        warm: Option<Warm>,
        webkit: bool,
        width: u32,
        height: u32,
        interval: f64,
    ) {
        let mut kept = self.kept.lock();
        if let Some(slot) = kept
            .iter_mut()
            .find(|slot| slot.owner == owner && slot.busy)
        {
            slot.page = page;
            slot.warm = warm;
            slot.webkit = webkit;
            slot.width = width;
            slot.height = height;
            slot.interval = interval;
            slot.busy = false;
            slot.used = Instant::now();
        }
        drop(kept);
        self.freed.notify_all();
    }
}

/// The screen's own interval in a page (ms), with nothing to draw: what a frame's cost is held against.
fn interval_of(page: &Page) -> f64 {
    if page.webkit().is_some() {
        return 0.0;
    }
    page.evaluate(
        "new Promise((resolve) => { const gaps = []; let last = 0; const tick = (now) => { if (last) gaps.push(now - last); last = now; if (gaps.length === 12) resolve(gaps.sort((a, b) => a - b)[6]); else requestAnimationFrame(tick); }; requestAnimationFrame(tick); })",
        Duration::from_secs(10),
    )
    .ok()
    .and_then(|value| value.as_f64())
    .unwrap_or(0.0)
}

/// How long a look at a page with WebGL waits for a place on the graphics card.
const CARD_WAIT: Duration = Duration::from_secs(20);

/// One piece of work on a kept page (started again once if it went away): `owner`'s own when there is one. The work
/// is handed the page, the screen's interval and what's loaded (`None`: load it afresh); what it gives back stays.
pub fn in_page<T>(
    app: &Arc<App>,
    width: u32,
    height: u32,
    owner: &str,
    webkit: bool,
    needs_card: bool,
    mut work: impl FnMut(&Page, f64, Option<Warm>) -> Result<(T, Option<Warm>), String>,
) -> Result<T, String> {
    let looks = &app.effects.looks;
    looks.close_idle();
    let (mut page, mut warm, mut kept_webkit, mut kept_width, mut kept_height, mut interval) =
        looks.take(owner);
    let mut attempt = 0;
    let result = loop {
        let usable = page.as_ref().is_some_and(|page| !page.closed())
            && kept_width == width
            && kept_height == height
            && kept_webkit == webkit;
        if !usable {
            drop(page.take());
            warm = None;
            let opening = Opening {
                profile: PROFILE,
                width,
                height,
                gpu: true,
                off_card: false,
                what: "Looking at an effect".to_owned(),
                webkit,
                spare: false,
            };
            // Somebody is waiting for this one, so not for long; and a page with no WebGL is drawn at once without it.
            let card = if needs_card {
                browser::card(&app.effects.browsers, &opening.what, CARD_WAIT, &|| false)
            } else {
                None
            };
            match browser::open_on(&app.effects.browsers, &opening, card) {
                Ok(opened) => {
                    interval = interval_of(&opened);
                    page = Some(opened);
                    kept_width = width;
                    kept_height = height;
                    kept_webkit = webkit;
                }
                Err(error) => break Err(error.to_string()),
            }
        }
        let Some(open) = page.as_ref() else {
            break Err("no page".to_owned());
        };
        match work(open, interval, warm.take()) {
            Ok((value, kept)) => {
                warm = kept;
                break Ok(value);
            }
            Err(error) => {
                warm = None;
                let gone = page.as_ref().is_none_or(Page::closed);
                if retry_tiles(&error) {
                    if attempt >= 1 {
                        break Err(format!(
                            "The map still could not load after a retry. {error}"
                        ));
                    }
                    crate::diag::warn(
                        "maps",
                        &format!("{owner}: {error}. Retrying on a fresh page."),
                    );
                    drop(page.take());
                } else if !gone || attempt >= 1 {
                    break Err(error);
                }
                attempt += 1;
            }
        }
    };
    looks.give_back(
        owner,
        page,
        warm,
        kept_webkit,
        kept_width,
        kept_height,
        interval,
    );
    result
}

/// A still of a look.
#[derive(Clone, Debug, Serialize)]
pub struct Still {
    pub time: f64,
    #[serde(skip)]
    pub picture: Vec<u8>,
    pub mime: &'static str,
    /// What a frame takes while it plays from here (ms; 0 when not measured).
    pub cost: f64,
    /// Some of it is see-through: it plays over what's beneath it.
    pub see_through: bool,
}

/// The effect as the browser draws it.
#[derive(Clone, Debug, Serialize)]
pub struct Look {
    pub duration: f64,
    /// When each of its lines types on (`window.typing`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub typing: Vec<[f64; 2]>,
    pub stills: Vec<Still>,
    pub interval: f64,
    pub problems: Vec<String>,
    pub errors: Vec<String>,
    /// How its page got ready when this look loaded it (ms, and the longest its code ran without a break).
    pub ready: Option<(u64, f64)>,
    pub measured: bool,
}

/// Run in the effect's page: its PNG screenshot, fetched from Edit as a file of its own folder (`edit-look/<handle>`),
/// drawn over a grey checkerboard as a JPEG, and whether any of it was see-through.
const OVER_CHECKS: &str = r##"async (address, quality) => {
  const shot = await createImageBitmap(await (await fetch(address)).blob());
  const plain = new OffscreenCanvas(shot.width, shot.height).getContext("2d");
  plain.drawImage(shot, 0, 0);
  const pixels = plain.getImageData(0, 0, shot.width, shot.height).data;
  let clear = false;
  for (let at = 3; at < pixels.length; at += 4) if (pixels[at] < 250) { clear = true; break; }
  const canvas = document.createElement("canvas");
  canvas.width = shot.width;
  canvas.height = shot.height;
  const ctx = canvas.getContext("2d");
  const cell = Math.max(8, Math.round(shot.width / 60));
  for (let y = 0; y < shot.height; y += cell) for (let x = 0; x < shot.width; x += cell) {
    ctx.fillStyle = ((x / cell + y / cell) & 1) === 0 ? "#9a9a9a" : "#6a6a6a";
    ctx.fillRect(x, y, cell, cell);
  }
  ctx.drawImage(shot, 0, 0);
  const jpeg = canvas.toDataURL("image/jpeg", quality);
  return { jpeg: jpeg.slice(jpeg.indexOf(",") + 1), clear };
}"##;

fn token() -> String {
    let mut bytes = [0_u8; 6];
    let _ = getrandom::fill(&mut bytes);
    format!("{}-{}", crate::files::now_ms(), super::hex(&bytes))
}

/// Where this server's own pages reach it.
pub fn page_host(app: &App) -> String {
    format!("127.0.0.1:{}", app.port())
}

fn missed_since<'a>(
    app: &'a App,
    project: &'a str,
    name: &'a str,
    since: u64,
) -> impl Fn() -> Vec<String> + 'a {
    move || app.effects.served.misses_since(project, name, since)
}

pub(super) fn page_waits(map: bool) -> (browser::Waits, &'static str) {
    // The relay can hold requests for 100s during a quota backoff. A moving
    // map gets the same time to finish in a look, an on-demand frame and an
    // export. The page still stops on 30s with no tiles and no known hold.
    if map {
        (
            browser::Waits {
                seek: Duration::from_secs(180),
                ..WAITS
            },
            "&patience=170000",
        )
    } else {
        (WAITS, "")
    }
}

pub(super) fn retry_tiles(error: &str) -> bool {
    [
        "asked for and unanswered",
        "map's tiles didn't finish",
        "tiles stopped coming",
        "tiles didn't come",
        "map's tiles failed",
        "Google ended the map's session",
    ]
    .iter()
    .any(|reason| error.contains(reason))
}

/// Loads effect `name`'s page in `page` (a render's address, `?<purpose>=<token>`), nothing behind it.
fn load_page(
    app: &Arc<App>,
    page: &Page,
    project: &str,
    name: &str,
    purpose: &str,
    version: &str,
    map: bool,
) -> Result<Warm, String> {
    let token = token();
    let (waits, patience) = page_waits(map);
    let url = format!(
        "http://{}{}{ENTRY}?{purpose}={token}{patience}",
        page_host(app),
        app.effects.address_of(project, name)
    );
    let since = crate::files::now_ms();
    let missed = missed_since(app, project, name, since);
    let loaded = browser::load(
        page,
        &url,
        &token,
        &Stuck {
            name,
            missed: &missed,
        },
        waits,
    )?;
    browser::see_through(page)?;
    let said = browser::said(page)?;
    Ok(Warm {
        map,
        version: version.to_owned(),
        duration: loaded.duration,
        typing: loaded.typing,
        seek: loaded.seek,
        problems: said.problems,
        errors: said.errors,
        animation: None,
    })
}

/// Whether a folder's page is a map's.
pub fn is_map(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join(ENTRY)).is_ok_and(|page| page.contains("edit-map/map.js"))
}

/// The effect as the browser draws it (blocking): its length, a still at each of `times` (None: six spread over its
/// length; `side`: the longest side in pixels, whole frames when 0), what a frame costs to play from each (when
/// `measure`), and everything wrong the page or the runtime noticed. A page that can't be loaded is the error.
pub fn look(
    app: &Arc<App>,
    project: &str,
    name: &str,
    times: Option<&[f64]>,
    side: u32,
    measure: bool,
) -> Result<Look, String> {
    let live = app.store.get(project).ok_or("no such project")?;
    let dir = folder(&app.store, project, name)?;
    if !dir.join(ENTRY).exists() && !dir.join(FAST_ENTRY).exists() {
        let others: Vec<String> = app
            .effects
            .list(&app.store, project)
            .into_iter()
            .map(|one| one.name)
            .collect();
        return Err(format!(
            "no effect \"{name}\": it needs {ENTRY} at effects/{name}/{ENTRY}{}",
            if others.is_empty() {
                String::new()
            } else {
                format!("; there are {}", others.join(", "))
            }
        ));
    }
    let frame = Frame::of(&live.project);
    let version = format!(
        "{} {}",
        page_host(app),
        app.effects
            .key_of(&app.store, project, &dir, frame)
            .unwrap_or_default()
    );
    let started = Instant::now();
    let owner = format!("{project}/{name}");
    let result = in_page(
        app,
        frame.width,
        frame.height,
        &owner,
        false,
        super::render::needs_card(&dir),
        |page, interval, held| {
            let mut ready = None;
            let mut warm = match held.filter(|held| held.version == version) {
                Some(warm) => {
                    // Kept from a look before: it says what it said as it loaded, as a fresh page would.
                    let mut before = warm.problems.clone();
                    before.extend(warm.animation.iter().cloned());
                    page.evaluate(
                    &format!(
                        "(() => {{ const edit = window.__edit; edit.problems.splice(0, edit.problems.length, ...{}); edit.errors.splice(0, edit.errors.length, ...{}); }})()",
                        json!(before),
                        json!(warm.errors)
                    ),
                    Duration::from_secs(10),
                )?;
                    warm
                }
                None => {
                    let began = Instant::now();
                    let warm = load_page(app, page, project, name, "look", &version, is_map(&dir))?;
                    ready = Some((u64::try_from(began.elapsed().as_millis()).unwrap_or(0), 0.0));
                    warm
                }
            };
            let mut stills = Vec::new();
            if warm.seek {
                let duration = warm.duration;
                let wanted: Vec<f64> = match times {
                    Some(times) => times.to_vec(),
                    None if duration > 0.0 => (0..6)
                        .map(|part| {
                            ((f64::from(part) + 0.5) * duration * 100.0 / 6.0).round() / 100.0
                        })
                        .collect(),
                    None => vec![0.0],
                };
                for time in wanted {
                    let step = 1.0 / frame.fps;
                    let cost = if measure {
                        page.evaluate(
                            &format!("window.__edit.cost({time}, {step})"),
                            Duration::from_secs(60),
                        )?
                        .as_f64()
                        .unwrap_or(0.0)
                    } else {
                        page.evaluate(
                        &format!("(() => {{ for (let drawn = 0; drawn < 5; drawn++) window.__edit.seek({time} + drawn * {step}); }})()"),
                        Duration::from_secs(60),
                    )?;
                        0.0
                    };
                    browser::seek(page, time, page_waits(warm.map).0)?;
                    let scale = if side > 0 {
                        (f64::from(side) / f64::from(frame.width.max(frame.height))).min(1.0)
                    } else {
                        1.0
                    };
                    let png =
                        page.shot(frame.width, frame.height, scale, Duration::from_secs(90))?;
                    let handle = token();
                    app.effects.served.hand(project, name, &handle, png);
                    let shown = page.evaluate(
                        &format!(
                            "({OVER_CHECKS})({}, {})",
                            json!(format!("{}/{handle}", super::serve::HANDED)),
                            if side == 0 { 0.92 } else { 0.82 }
                        ),
                        Duration::from_secs(60),
                    );
                    app.effects.served.take_back(project, name, &handle);
                    let shown = shown?;
                    use base64::Engine;
                    let picture = base64::engine::general_purpose::STANDARD
                        .decode(shown.get("jpeg").and_then(Value::as_str).unwrap_or(""))
                        .map_err(|error| format!("its still: {error}"))?;
                    stills.push(Still {
                        time,
                        picture,
                        mime: "image/jpeg",
                        cost,
                        see_through: shown.get("clear").and_then(Value::as_bool).unwrap_or(false),
                    });
                }
            }
            let said = browser::said(page)?;
            if warm.animation.is_none() {
                warm.animation = said
                    .problems
                    .iter()
                    .find(|problem| **problem == *super::ANIMATION)
                    .cloned();
            }
            let measured = measure && !stills.is_empty();
            if !measured {
                for still in &mut stills {
                    still.cost = 0.0;
                }
            }
            let look = Look {
                duration: warm.duration,
                typing: warm.typing.clone(),
                stills,
                interval,
                problems: said.problems,
                errors: said.errors,
                ready,
                measured,
            };
            Ok((look, Some(warm)))
        },
    );
    crate::diag::record(
        "effects",
        "look",
        started.elapsed().as_secs_f64() * 1000.0,
        result.as_ref().err().map(String::as_str),
    );
    let mut look = result?;
    let line = super::fonts_missing_line(&app.effects.fonts_missing(&app.store, project, name));
    if !line.is_empty() {
        look.problems.insert(0, line);
    }
    Ok(look)
}

/// Where effect frames drawn on demand are kept: by project, then by effect and its code's version.
pub fn drawn_dir(app: &App, project: &str) -> PathBuf {
    app.store.cache_dir().join("effect-frames").join(project)
}

/// Frames `indexes` of effect `name` as its code is now (each `index / fps` seconds in), drawn now (blocking): each
/// one's PNG at the project's size, see-through where the page leaves it unpainted, and the code's version they're
/// of. Kept on disk by version and frame, so the same frame of the same code is drawn once.
pub fn draw_frames(
    app: &Arc<App>,
    project: &str,
    name: &str,
    indexes: &[u64],
) -> Result<(String, Vec<(u64, PathBuf)>), String> {
    let dir = folder(&app.store, project, name)?;
    let live = app.store.get(project).ok_or("no such project")?;
    let frame = Frame::of(&live.project);
    let key = app
        .effects
        .key_of(&app.store, project, &dir, frame)
        .map_err(|error| format!("no effect \"{name}\" ({error})"))?;
    let out = drawn_dir(app, project).join(format!("{name}-{key}"));
    let mut files = Vec::new();
    let mut wanted = Vec::new();
    for &index in indexes {
        if files.iter().any(|(one, _)| *one == index) || wanted.contains(&index) {
            continue;
        }
        let path = out.join(crate::browser::capture::frame_name(index));
        if path.exists() {
            files.push((index, path));
        } else {
            wanted.push(index);
        }
    }
    if wanted.is_empty() {
        return Ok((key, files));
    }
    sweep_drawn(app, project, name, &key);
    std::fs::create_dir_all(&out).map_err(|error| error.to_string())?;
    // A fast effect: Edit's compositor draws its frames, no browser at all.
    if let Ok(scene) = super::fast_scene(&dir) {
        if !dir.join(ENTRY).exists() {
            for (index, path) in super::render::fast_frames(&scene, frame, &wanted, &out)? {
                files.push((index, path));
            }
            return Ok((key, files));
        }
    }
    let map = is_map(&dir);
    let version = format!("{} {key}", page_host(app));
    let draw = |webkit: bool, files: &mut Vec<(u64, PathBuf)>| -> Result<(), String> {
        let owner = format!("{project}/{name}{}", if webkit { "#webkit" } else { "" });
        in_page(
            app,
            frame.width,
            frame.height,
            &owner,
            webkit,
            super::render::needs_card(&dir),
            |page, _, held| {
                files.clear();
                let warm = match held.filter(|held| held.version == version) {
                    Some(warm) => warm,
                    None => {
                        let warm = load_page(app, page, project, name, "render", &version, map)?;
                        if let Some(rejected) = warm
                            .errors
                            .iter()
                            .find(|error| error.starts_with("window.ready was rejected"))
                        {
                            return Err(format!("its {rejected}"));
                        }
                        if !warm.seek {
                            return Err("its page has no window.seek(t)".to_owned());
                        }
                        warm
                    }
                };
                for &index in &wanted {
                    let time = index as f64 / frame.fps;
                    browser::seek(page, time, page_waits(warm.map).0)?;
                    let png = page
                        .shot(frame.width, frame.height, 1.0, Duration::from_secs(60))
                        .map_err(|_| format!("it drew nothing at {time:.2} s"))?;
                    let path = out.join(crate::browser::capture::frame_name(index));
                    crate::files::write_atomic(&path, &png).map_err(|error| error.to_string())?;
                    files.push((index, path));
                }
                Ok(((), Some(warm)))
            },
        )
    };
    let webkit =
        super::render::webkit_draws(&dir, map) && app.effects.browsers.webkit_helper().is_some();
    let mut drawn = Vec::new();
    match draw(webkit, &mut drawn) {
        Ok(()) => {}
        // WebKit is the render's faster way, never the only one: Chrome draws it then, as the render would.
        Err(error) if webkit => {
            crate::diag::warn(
                "effects",
                &format!("{project}: {name}'s frames on demand failed in WebKit ({error}); drawing them in Chrome"),
            );
            drawn.clear();
            draw(false, &mut drawn)?;
        }
        Err(error) => return Err(error),
    }
    files.extend(drawn);
    Ok((key, files))
}

/// A media look reads the render when available, or draws only the requested frames from code.
#[derive(Clone)]
pub(crate) struct MediaFrames {
    pub media: edit_core::Media,
    cache: PathBuf,
    source: Option<(Arc<App>, String, String)>,
}

impl MediaFrames {
    pub async fn new(app: &Arc<App>, project: &str, media: edit_core::Media) -> Self {
        let source = if crate::effect_cloud::missing_for_look(app, project, &media).await {
            super::versions::bring(app, project).await;
            media
                .effect
                .as_ref()
                .map(|name| (Arc::clone(app), project.to_owned(), name.clone()))
        } else {
            None
        };
        Self {
            media,
            cache: app.store.cache_dir(),
            source,
        }
    }

    pub fn draws_from_code(&self) -> bool {
        self.source.is_some()
    }

    pub fn frames(
        &self,
        times: &[f64],
        side: u32,
    ) -> Result<Vec<edit_engine::render::RgbaImage>, String> {
        use edit_engine::render::media_frames_at;
        let Some((app, project, name)) = &self.source else {
            return media_frames_at(&self.media, Some(&self.cache), times, side);
        };
        let live = app.store.get(project).ok_or("no such project")?;
        let fps = live.project.fps();
        let count = (self.media.duration * fps - 1e-6).ceil().max(1.0);
        let indexes: Vec<_> = times
            .iter()
            .map(|time| (time * fps + 1e-6).floor().clamp(0.0, count - 1.0) as u64)
            .collect();
        let (_, frames) = draw_frames(app, project, name, &indexes)?;
        let files: std::collections::HashMap<_, _> = frames.into_iter().collect();
        let mut still = self.media.clone();
        still.kind = edit_core::MediaKind::Image;
        still.width = live.project.settings.width;
        still.height = live.project.settings.height;
        still.cloud = None;
        still.stacked_alpha = false;
        indexes
            .into_iter()
            .zip(times)
            .map(|(index, time)| {
                still.path = files
                    .get(&index)
                    .ok_or("effect drew no frame")?
                    .to_string_lossy()
                    .into_owned();
                media_frames_at(&still, Some(&self.cache), &[*time], side)?
                    .into_iter()
                    .next()
                    .ok_or_else(|| "effect drew no frame".to_owned())
            })
            .collect()
    }
}

/// The frames drawn on demand nobody will read again: `name`'s other versions after five minutes, any effect's after
/// an hour untouched, any project's after a day.
fn sweep_drawn(app: &App, project: &str, name: &str, key: &str) {
    let sweep = |root: &Path, gone: &dyn Fn(&str, Duration) -> bool| {
        let Ok(entries) = std::fs::read_dir(root) else {
            return;
        };
        for entry in entries.flatten() {
            let entry_name = entry.file_name().to_string_lossy().into_owned();
            let idle = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|at| at.elapsed().ok())
                .unwrap_or_default();
            if gone(&entry_name, idle) {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    };
    let mine = format!("{name}-{key}");
    let prefix = format!("{name}-");
    sweep(&drawn_dir(app, project), &|entry, idle| {
        let other_version = entry.strip_prefix(&prefix).is_some_and(|rest| {
            !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_hexdigit())
        });
        entry != mine
            && (idle > Duration::from_secs(3600)
                || (other_version && idle > Duration::from_secs(300)))
    });
    sweep(
        &app.store.cache_dir().join("effect-frames"),
        &|entry, idle| entry != project && idle > Duration::from_secs(24 * 3600),
    );
}

/// A 2×2 PNG with nothing in it: what the engine draws for an effect whose render isn't its code's.
const CLEAR_PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAC0lEQVR42mNgQAcAABIAAeRVjecAAAAASUVORK5CYII=";

/// An effect's clear picture among the project's uploads (its own file, so it's its own media).
pub fn clear_still(app: &App, project: &str, name: &str) -> Result<PathBuf, String> {
    use base64::Engine;
    let dir = app.store.uploads_dir(project).join("effect-stills");
    let path = dir.join(format!("{name}.clear.png"));
    if !path.exists() {
        std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(CLEAR_PNG)
            .map_err(|error| error.to_string())?;
        crate::files::write_atomic(&path, &bytes).map_err(|error| error.to_string())?;
    }
    Ok(path)
}

/// The effect as one of the project's media (effects.ts `add`), so it's placed and cut like footage: `media.effect`
/// names it, its length is the page's, and what the engine plays for it is a clear picture until its render is built.
/// Adding one that's there already takes its length again from the page.
pub async fn add(app: &Arc<App>, project: &str, name: &str) -> Result<(String, f64), String> {
    let dir = folder(&app.store, project, name)?;
    let (duration, typing) = match super::fast_scene(&dir) {
        Ok(scene) if !dir.join(ENTRY).exists() => {
            let effect = edit_engine::fast_effect::FastEffect::parse(&scene).map_err(|error| {
                format!("{name} isn't ready for the timeline: its {FAST_ENTRY}: {error}")
            })?;
            (effect.duration, Vec::new())
        }
        _ => {
            let first = {
                let app = Arc::clone(app);
                let (project, name) = (project.to_owned(), name.to_owned());
                tokio::task::spawn_blocking(move || {
                    look(&app, &project, &name, Some(&[]), 960, true)
                })
                .await
                .map_err(|error| error.to_string())??
            };
            let wrong: Vec<String> = first
                .errors
                .iter()
                .chain(first.problems.iter())
                .cloned()
                .collect();
            if first.duration <= 0.0 || !wrong.is_empty() {
                return Err(format!(
                    "{name} isn't ready for the timeline: {}",
                    if wrong.is_empty() {
                        "its page has no window.duration".to_owned()
                    } else {
                        wrong.join(" ")
                    }
                ));
            }
            (first.duration, first.typing)
        }
    };
    let existing = app.store.get(project).and_then(|live| {
        live.project
            .media
            .iter()
            .find(|media| media.effect.as_deref() == Some(name))
            .map(|media| media.id.clone())
    });
    let id = match existing {
        Some(id) => id,
        None => {
            let still = clear_still(app, project, name)?;
            let imported = {
                let app = Arc::clone(app);
                let (project, name) = (project.to_owned(), name.to_owned());
                tokio::task::spawn_blocking(move || {
                    let still = still.to_string_lossy().into_owned();
                    crate::import::import_effect(&app, &project, &name, still)
                })
                .await
                .map_err(|error| error.to_string())??
            };
            imported
                .added
                .into_iter()
                .next()
                .ok_or_else(|| imported.errors.join("; "))?
        }
    };
    let media_id = id.clone();
    let name_owned = name.to_owned();
    let from = super::kept_from(&dir);
    app.store
        .update(project, "agent", move |edited| {
            let (width, height) = (edited.settings.width, edited.settings.height);
            let media = edited
                .media
                .iter_mut()
                .find(|one| one.id == media_id)
                .ok_or_else(|| format!("media {media_id} is gone"))?;
            media.effect = Some(name_owned.clone());
            media.name = name_owned;
            if let Some(from) = from {
                media.effect_from = Some(from);
            }
            media.duration = duration;
            media.typing = typing;
            if media.effect_key.is_none() {
                media.width = width;
                media.height = height;
            }
            Ok(())
        })
        .map_err(|error| error.to_string())?;
    Ok((id, duration))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_encoder_can_reclaim_only_one_unused_gpu_preview() {
        let looks = Looks {
            most: 4,
            ..Looks::default()
        };
        looks.take("drawing");
        for name in ["cpu", "oldest", "recent"] {
            looks.take(name);
            looks.give_back(name, None, None, false, 640, 360, 0.);
        }
        // No real browser (or GPU lease) in this test.
        looks.release_gpu_page();
        assert_eq!(looks.count(), 4);
        looks.close_one_free(|slot| slot.owner != "cpu");
        let kept = looks.kept.lock();
        assert_eq!(
            kept.iter().map(|s| s.owner.as_str()).collect::<Vec<_>>(),
            ["drawing", "cpu", "recent"]
        );
        assert!(kept.iter().any(|slot| slot.owner == "drawing" && slot.busy));
    }

    #[test]
    fn preview_and_export_wait_for_the_same_tiles_and_retry_transient_failures_only() {
        let (map, patience) = page_waits(true);
        assert!(map.seek.as_secs() > 170 && patience == "&patience=170000");
        assert_eq!(page_waits(false).0.seek, WAITS.seek);
        assert!(retry_tiles("its page threw: the map's tiles didn't finish loading in 45 s, 48 asked for and unanswered"));
        assert!(retry_tiles("the map's tiles stopped coming"));
        assert!(retry_tiles("Google ended the map's session"));
        for error in [
            "Google refused the map's key",
            "Google's map quota is used up for now",
            "TypeError",
        ] {
            assert!(!retry_tiles(error));
        }
    }

    #[test]
    fn the_clear_picture_is_a_png() {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(CLEAR_PNG)
            .unwrap_or_default();
        assert_eq!(crate::browser::capture::png_size(&bytes), Some((2, 2)));
        assert!(crate::browser::capture::png_has_alpha(&bytes));
        assert_eq!(json!({}).to_string(), "{}");
    }
}
