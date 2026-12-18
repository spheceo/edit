//! A thumbnail drawn on this computer for Claude to look at (and for the list), by the same drawing the editor runs
//! (thumbnail_render.ts, as renderer.js), in a headless Chrome kept open a few minutes between looks: what Claude
//! sees is what the person sees, fonts and all (thumbnails/render.ts). The page is this server's
//! (`/api/thumbnails/renderer`); its pictures and fonts come from here too, authenticated with a path-scoped HttpOnly cookie.
//!
//! renderer.js is the drawing's TypeScript with its types taken off, made again whenever thumbnail_render.ts changes
//! (a test holds them together) by, from `app/`:
//! `bun -e 'const fs=require("fs");process.stdout.write(new Bun.Transpiler({loader:"ts"}).transformSync(fs.readFileSync("packages/edit-types/src/thumbnail_render.ts","utf8")).replace(/^import .*$/gm,""))'`
//! with its first line saying the source's sha256.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use parking_lot::Mutex;
use serde_json::{json, Value};

use super::types::{Design, HEIGHT, WIDTH};
use crate::browser::{self, Opening, Page};
use crate::{diag, App};

/// The drawing, as plain JavaScript (its imports are types only).
pub const RENDERER_JS: &str = include_str!("renderer.js");

/// How long Chrome is kept open after its last drawing.
const IDLE: Duration = Duration::from_secs(5 * 60);
/// The profiles' folder name: each Chrome drawing thumbnails runs in one of its own under the temp folder.
const PROFILE: &str = "edit-thumbnail-";

/// The house's fonts, from this server: the page's own, and a graphic's (its frame names this server, so they load
/// there too).
fn font_faces(origin: &str) -> String {
    format!(
        r#"
@font-face {{ font-family: "Montserrat"; src: url("{origin}/api/thumbnails/fonts/Montserrat.ttf") format("truetype"); font-weight: 100 900; font-style: normal; }}
@font-face {{ font-family: "Arabic-font-2013"; src: url("{origin}/api/thumbnails/fonts/Arabic-font-2013.ttf") format("truetype"); font-weight: 100 900; font-style: normal; }}
@font-face {{ font-family: "ITC Avant Garde Gothic"; src: url("{origin}/api/thumbnails/fonts/ITCAvantGardeGothic-Bold.otf") format("opentype"); font-weight: 100 900; font-style: normal; }}"#
    )
}

/// The page's own script after the drawing: `render`, `compare`, `graphicStart`/`graphicEnd`, then `ready`.
const PAGE_SCRIPT: &str = r##"
const pictures = new Map();
function picture(url) {
  if (!pictures.has(url)) pictures.set(url, new Promise((resolve) => { const image = new Image(); image.onload = () => resolve(image); image.onerror = () => { pictures.delete(url); resolve(null); }; image.src = url; }));
  return pictures.get(url);
}
const sourceUrl = (id, source) => source.startsWith("asset:") ? "/api/thumbnails/assets/" + encodeURIComponent(source.slice(6)) + "/file" : "/api/thumbnails/" + encodeURIComponent(id) + "/images/" + encodeURIComponent(source);
async function drawDesign(design, id) {
  const loaded = new Map();
  for (const layer of design.layers) {
    if (layer.kind === "image") loaded.set(layer.source, await picture(sourceUrl(id, layer.source)));
    else await document.fonts.load(fontOf(layer), layer.text).catch(() => {});
  }
  const canvas = document.createElement("canvas");
  canvas.width = 1280; canvas.height = 720;
  const context = canvas.getContext("2d", { willReadFrequently: true });
  drawThumbnail(context, design, { picture: (source) => loaded.get(source) ?? null, canvas: (w, h) => { const c = document.createElement("canvas"); c.width = w; c.height = h; return c; } }, 1280, 720);
  return { canvas, context, missing: [...loaded].filter(([, one]) => one === null).map(([source]) => source) };
}
window.compare = async (panels, id, area) => {
  const drawn = [];
  for (const panel of panels) drawn.push({ ...(await drawDesign(panel.design, id)), label: panel.label });
  const across = drawn.length <= 2 ? drawn.length : 2;
  const down = Math.ceil(drawn.length / across);
  const width = drawn.length <= 2 ? 1000 : 820;
  const height = Math.round(Math.min(width * (area.height / area.width), 900));
  const gap = 12;
  const out = document.createElement("canvas");
  out.width = across * width + (across - 1) * gap; out.height = down * height + (down - 1) * gap;
  const context = out.getContext("2d");
  context.fillStyle = "#000"; context.fillRect(0, 0, out.width, out.height);
  drawn.forEach((one, index) => {
    const x = (index % across) * (width + gap);
    const y = Math.floor(index / across) * (height + gap);
    context.imageSmoothingQuality = "high";
    context.drawImage(one.canvas, area.x, area.y, area.width, area.height, x, y, width, height);
    context.font = "bold 20px Helvetica";
    const text = one.label;
    const box = context.measureText(text).width + 20;
    context.fillStyle = "rgba(0,0,0,0.78)"; context.fillRect(x + 10, y + 10, box, 32);
    context.fillStyle = "#fff"; context.textBaseline = "middle"; context.fillText(text, x + 20, y + 27);
  });
  return { data: out.toDataURL("image/png"), missing: drawn.flatMap((one) => one.missing) };
};
window.render = async (design, id, grid, type, marks, area) => {
  const { canvas, context, missing } = await drawDesign(design, id);
  if (grid) {
    context.save();
    context.strokeStyle = "rgba(0,255,255,0.55)"; context.fillStyle = "rgba(0,255,255,0.95)"; context.lineWidth = 1; context.font = "bold 14px Helvetica";
    for (let x = 160; x < 1280; x += 160) { context.beginPath(); context.moveTo(x, 0); context.lineTo(x, 720); context.stroke(); context.fillText(String(x), x + 3, 16); }
    for (let y = 120; y < 720; y += 120) { context.beginPath(); context.moveTo(0, y); context.lineTo(1280, y); context.stroke(); context.fillText(String(y), 3, y - 3); }
    context.restore();
  }
  for (const mark of marks ?? []) {
    context.save();
    context.beginPath(); context.arc(mark.x, mark.y, 17, 0, Math.PI * 2);
    context.fillStyle = "#ffd60a"; context.fill();
    context.lineWidth = 3; context.strokeStyle = "#000"; context.stroke();
    context.fillStyle = "#000"; context.font = "bold 17px Helvetica"; context.textAlign = "center"; context.textBaseline = "middle";
    context.fillText(String(mark.n), mark.x, mark.y + 1);
    context.restore();
  }
  let out = canvas;
  if (area) {
    out = document.createElement("canvas");
    out.width = 1280; out.height = 720;
    out.getContext("2d").drawImage(canvas, area.x, area.y, area.width, area.height, 0, 0, 1280, 720);
  }
  return { data: out.toDataURL(type, 0.9), missing };
};
window.graphicStart = (html, width, height, waits) => new Promise((resolve) => {
  document.documentElement.style.background = "transparent";
  document.body.style.background = "transparent";
  const frame = document.createElement("iframe");
  frame.id = "graphic";
  frame.setAttribute("sandbox", "allow-scripts");
  frame.style.cssText = "position:fixed;left:0;top:0;border:0;background:transparent;z-index:10;width:" + width + "px;height:" + height + "px";
  let done = false;
  const finish = () => { if (!done) { done = true; window.removeEventListener("message", told); resolve({ data: "drawn" }); } };
  const heard = new Set();
  const told = (event) => {
    if (event.source !== frame.contentWindow || (event.data !== "drawn" && event.data !== "ready")) return;
    heard.add(event.data);
    if (heard.has("drawn") && (!waits || heard.has("ready"))) finish();
  };
  window.addEventListener("message", told);
  setTimeout(finish, 8000);
  frame.srcdoc = html;
  document.body.appendChild(frame);
});
window.graphicEnd = () => {
  document.getElementById("graphic")?.remove();
  document.documentElement.style.background = "";
  document.body.style.background = "";
};
window.ready = true;
"##;

/// The page Chrome draws on: the drawing, the fonts, and `render(design, id, grid, …)` answering a data URL.
pub fn page() -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><style>{}\nhtml, body {{ margin: 0; background: #000; }}\n</style></head><body><script type=\"module\">\n{RENDERER_JS}\n{PAGE_SCRIPT}</script></body></html>",
        font_faces("")
    )
}

/// Graphics are at most the canvas's size, and at least a few pixels.
pub const GRAPHIC_MOST: (f64, f64) = (WIDTH, HEIGHT);

/// A graphic's code as its frame's page: the house's fonts, nothing behind it, its size.
pub fn graphic_page(origin: &str, code: &str, width: u32, height: u32) -> String {
    let style = format!(
        "<style>{}\nhtml, body {{ margin: 0; background: transparent; width: {width}px; height: {height}px; overflow: hidden; }}</style>",
        font_faces(origin)
    );
    // Once it's loaded and its fonts are in, two frames on: "drawn".
    let drawn = r#"<script>addEventListener("load", () => document.fonts.ready.then(() => requestAnimationFrame(() => requestAnimationFrame(() => parent.postMessage("drawn", "*")))));</script>"#;
    if let Some(head) = crate::re!(r"(?i)<head[^>]*>").and_then(|re| re.find(code)) {
        let (before, after) = (
            code.get(..head.end()).unwrap_or(""),
            code.get(head.end()..).unwrap_or(""),
        );
        return format!("{before}<meta charset=\"utf-8\">{style}{drawn}{after}");
    }
    format!("<!doctype html><html><head><meta charset=\"utf-8\">{style}{drawn}</head><body>{code}</body></html>")
}

/// A part of the canvas, in its px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Area {
    pub fn whole() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            width: WIDTH,
            height: HEIGHT,
        }
    }

    fn json(self) -> Value {
        json!({ "x": self.x, "y": self.y, "width": self.width, "height": self.height })
    }
}

/// How a design is drawn: a grid every 160 px across and 120 down; comments' numbered pins; one area of it blown up
/// to the whole size; JPEG rather than PNG.
#[derive(Clone, Debug, Default)]
pub struct Options {
    pub grid: bool,
    pub jpeg: bool,
    pub marks: Vec<(f64, f64, i64)>,
    pub area: Option<Area>,
}

/// A drawing: its bytes, and the pictures it lacked.
pub type Drawn = (Vec<u8>, Vec<String>);

/// Tests' stand-in for Chrome drawing a design: `(id, design, options)`.
pub type DrawHook =
    Arc<dyn Fn(String, Design, Options) -> BoxFuture<'static, Result<Drawn, String>> + Send + Sync>;

/// The one Chrome thumbnails are drawn in, kept open between drawings, and when it was last used.
#[derive(Default)]
pub struct Renderer {
    page: Arc<Mutex<Option<(Page, String)>>>,
    used: Arc<Mutex<Option<Instant>>>,
}

impl Renderer {
    /// Chrome closed (Edit stopping).
    pub fn close(&self) {
        let open = self.page.lock().take();
        drop(open);
    }
}

fn origin(app: &App) -> String {
    format!("http://127.0.0.1:{}", app.port())
}

/// A Chrome on the renderer page, ready to draw (blocking).
fn launch(app: &App, origin: &str) -> Result<Page, String> {
    let opening = Opening {
        profile: PROFILE,
        width: 1400,
        height: 900,
        gpu: false,
        off_card: false,
        what: "Drawing a thumbnail".to_owned(),
        webkit: false,
        spare: false,
    };
    let page = browser::open(&app.effects.browsers, &opening).map_err(|error| match error {
        browser::OpenError::Failed(why) if why.contains("needs Google Chrome") => {
            "Drawing a thumbnail needs Chrome installed.".to_owned()
        }
        other => other.to_string(),
    })?;
    let wait = Duration::from_secs(15);
    // Graphics run in a sandboxed frame. A page-wide token header
    // would also accompany a graphic's requests to unrelated sites.
    if let Some(token) = app.api_token.as_deref() {
        page.call("Network.enable", json!({}), wait)?;
        let answer = page.call(
            "Network.setCookie",
            json!({
                "name":crate::http::host::SESSION_COOKIE,"value":token,"url":origin,
                "path":"/api/thumbnails/","httpOnly":true,"sameSite":"Strict"
            }),
            wait,
        )?;
        if answer.get("success") == Some(&Value::Bool(false)) {
            return Err("Chrome couldn't set the thumbnail session.".to_owned());
        }
    }
    page.navigate(&format!("{origin}/api/thumbnails/renderer"), wait)?;
    let until = Instant::now() + wait;
    loop {
        if page.evaluate("window.ready === true", wait)? == Value::Bool(true) {
            return Ok(page);
        }
        if Instant::now() > until {
            return Err("The thumbnail page didn't load in Chrome.".to_owned());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Work on the page in the Chrome kept open, one at a time (started again once if it went away).
async fn on_page<T: Send + 'static>(
    app: &Arc<App>,
    work: impl Fn(&Page) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let held = Arc::clone(&app.thumbnails.renderer.page);
    let used = Arc::clone(&app.thumbnails.renderer.used);
    let weak = Arc::downgrade(app);
    let answer = tokio::task::spawn_blocking(move || {
        let Some(app) = weak.upgrade() else {
            return Err("Edit is stopping.".to_owned());
        };
        let mut open = held.lock();
        // Cancel any outstanding idle close before using this page again.
        // Check and clear under the same lock as the actual close.
        *app.thumbnails.renderer.used.lock() = None;
        let origin = origin(&app);
        for attempt in 0..2 {
            let warm = open
                .as_ref()
                .is_some_and(|(page, at)| !page.closed() && *at == origin);
            if !warm {
                *open = None;
                match launch(&app, &origin) {
                    Ok(page) => *open = Some((page, origin.clone())),
                    Err(error) if attempt == 0 && !error.contains("needs Chrome") => {
                        diag::warn(
                            "thumbnails",
                            &format!("starting Chrome to draw: {error}; trying again"),
                        );
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            }
            let Some((page, _)) = open.as_ref() else {
                continue;
            };
            let started = Instant::now();
            match work(page) {
                Ok(answer) => {
                    diag::record(
                        "thumbnails",
                        "draw",
                        started.elapsed().as_secs_f64() * 1000.0,
                        None,
                    );
                    return Ok(answer);
                }
                // A drawing's own error (a graphic's code) is its caller's; Chrome gone is tried again once.
                Err(error) => {
                    if !lost_page(page.closed(), &error) {
                        return Err(error);
                    }
                    *open = None;
                    if attempt >= 1 {
                        return Err(error);
                    }
                }
            }
        }
        Err("Chrome drew nothing".to_owned())
    })
    .await
    .map_err(|error| error.to_string())?;
    *used.lock() = Some(Instant::now());
    // Closed once it's been idle a while.
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        tokio::time::sleep(IDLE).await;
        let Some(app) = weak.upgrade() else {
            return;
        };
        let idle = app
            .thumbnails
            .renderer
            .used
            .lock()
            .is_some_and(|at| at.elapsed() >= IDLE);
        if idle {
            let held = Arc::clone(&app.thumbnails.renderer.page);
            let used = Arc::clone(&app.thumbnails.renderer.used);
            let _ = tokio::task::spawn_blocking(move || {
                if let Some(mut open) = held.try_lock() {
                    if used.lock().is_some_and(|at| at.elapsed() >= IDLE) {
                        open.take();
                    }
                }
            })
            .await;
        }
    });
    answer
}

fn lost_page(closed: bool, error: &str) -> bool {
    closed
        || error == "Chrome closed"
        || (error.starts_with("Chrome ") && error.ends_with(" timed out"))
}

fn decoded(value: &Value) -> Result<Drawn, String> {
    use base64::Engine;
    let data = value
        .get("data")
        .and_then(Value::as_str)
        .ok_or("Chrome drew nothing")?;
    let comma = data.find(',').map_or(0, |at| at + 1);
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data.get(comma..).unwrap_or(""))
        .map_err(|error| format!("Chrome's picture: {error}"))?;
    if bytes.is_empty() {
        return Err("Chrome drew nothing".into());
    }
    let missing = value
        .get("missing")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    Ok((bytes, missing))
}

const DRAWING: Duration = Duration::from_secs(60);

/// The design drawn as a PNG (or JPEG): the grid, the pins and the area as asked. Missing pictures are named.
pub async fn draw(
    app: &Arc<App>,
    id: &str,
    design: &Design,
    options: Options,
) -> Result<Drawn, String> {
    let hook = app.thumbnails.hooks.lock().draw.clone();
    if let Some(hook) = hook {
        return hook(id.to_owned(), design.clone(), options).await;
    }
    let marks: Vec<Value> = options
        .marks
        .iter()
        .map(|(x, y, n)| json!({ "x": x, "y": y, "n": n }))
        .collect();
    let expression = format!(
        "window.render({}, {}, {}, {}, {}, {})",
        serde_json::to_string(design).unwrap_or_default(),
        json!(id),
        options.grid,
        json!(if options.jpeg {
            "image/jpeg"
        } else {
            "image/png"
        }),
        Value::Array(marks),
        options.area.map_or(Value::Null, Area::json),
    );
    on_page(app, move |page| {
        decoded(&page.evaluate(&expression, DRAWING)?)
    })
    .await
}

/// Layouts side by side as one PNG, the same area of each (canvas px) blown up and labelled.
pub async fn compare(
    app: &Arc<App>,
    id: &str,
    panels: &[(Design, String)],
    area: Area,
) -> Result<Drawn, String> {
    let hook = app.thumbnails.hooks.lock().draw.clone();
    if let Some(hook) = hook {
        let first = panels
            .first()
            .map(|(design, _)| design.clone())
            .unwrap_or_default();
        return hook(
            id.to_owned(),
            first,
            Options {
                area: Some(area),
                ..Options::default()
            },
        )
        .await;
    }
    let panels: Vec<Value> = panels
        .iter()
        .map(|(design, label)| json!({ "design": design, "label": label }))
        .collect();
    let expression = format!(
        "window.compare({}, {}, {})",
        Value::Array(panels),
        json!(id),
        area.json()
    );
    on_page(app, move |page| {
        decoded(&page.evaluate(&expression, DRAWING)?)
    })
    .await
}

/// A graphic drawn from its code (HTML and CSS, script sandboxed) at its size, on nothing, as a PNG that keeps
/// what's see-through: drawn once it has loaded and its fonts are in; code that draws later says when with
/// parent.postMessage("ready", "*"). Eight seconds at most.
pub async fn graphic(
    app: &Arc<App>,
    code: &str,
    width: f64,
    height: f64,
) -> Result<Vec<u8>, String> {
    let (w, h) = (width.round(), height.round());
    if !(w >= 4.0 && h >= 4.0 && w <= GRAPHIC_MOST.0 && h <= GRAPHIC_MOST.1) {
        return Err(format!(
            "A graphic is 4×4 to {}×{} px.",
            GRAPHIC_MOST.0, GRAPHIC_MOST.1
        ));
    }
    let (w, h) = (w as u32, h as u32);
    let hook = app.thumbnails.hooks.lock().graphic.clone();
    if let Some(hook) = hook {
        return hook(code.to_owned(), w, h).await;
    }
    let framed = graphic_page(&origin(app), code, w, h);
    let waits = crate::team_docs::matches(crate::re!(r#"postMessage\(\s*["']ready["']"#), code);
    on_page(app, move |page| {
        let wait = Duration::from_secs(15);
        page.call(
            "Emulation.setDefaultBackgroundColorOverride",
            json!({ "color": { "r": 0, "g": 0, "b": 0, "a": 0 } }),
            wait,
        )?;
        let drawn = page
            .evaluate(
                &format!("window.graphicStart({}, {w}, {h}, {waits})", json!(framed)),
                wait,
            )
            .and_then(|_| page.shot(w, h, 1.0, wait));
        let _ = page.evaluate("window.graphicEnd()", wait);
        let _ = page.call(
            "Emulation.setDefaultBackgroundColorOverride",
            json!({}),
            wait,
        );
        drawn
    })
    .await
}

/// Tests' stand-in for drawing a graphic: `(code, width, height)`.
pub type GraphicHook =
    Arc<dyn Fn(String, u32, u32) -> BoxFuture<'static, Result<Vec<u8>, String>> + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn a_stalled_browser_is_reopened_but_a_broken_design_is_not_retried() {
        assert!(lost_page(true, "pipe disconnected"));
        assert!(lost_page(false, "Chrome Runtime.evaluate timed out"));
        assert!(!lost_page(false, "Uncaught Error: bad layer"));
        assert!(decoded(&json!({"data":"data:image/png;base64,"})).is_err());
        let (bytes, missing) =
            decoded(&json!({"data":"data:image/png;base64,QQ==","missing":["im2"]})).unwrap();
        assert_eq!(bytes, b"A");
        assert_eq!(missing, vec!["im2"]);
    }

    #[test]
    fn the_drawing_is_the_editors() {
        let source = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../packages/edit-types/src/thumbnail_render.ts"
        ))
        .unwrap();
        let sha: String = Sha256::digest(&source)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let first = RENDERER_JS.lines().next().unwrap();
        assert!(
            first.contains(&sha),
            "thumbnail_render.ts changed: make renderer.js again (render.rs says how) with its new sha256 {sha}"
        );
        assert!(RENDERER_JS.contains("function drawThumbnail"));
        assert!(page().contains("window.ready = true"));
    }

    #[test]
    fn a_graphic_gets_the_house_fonts() {
        let whole = graphic_page("http://127.0.0.1:1", "<div>hi</div>", 100, 50);
        assert!(whole.contains("<body><div>hi</div></body>"));
        assert!(whole.contains("http://127.0.0.1:1/api/thumbnails/fonts/Montserrat.ttf"));
        let headed = graphic_page("", "<html><HEAD><title>x</title></head></html>", 4, 4);
        assert!(headed.starts_with("<html><HEAD><meta charset=\"utf-8\"><style>"));
    }
}
