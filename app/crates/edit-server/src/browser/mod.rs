//! The browsers Edit drives (chrome_devtools.ts, webkit_page.ts, browser_slots.ts): a page in WebKit where it's here
//! and asked for (an effect's render: a Mac's own, WebKitGTK on Linux), else headless Chrome, each taking a lease of the
//! machine's budget first (`slots`). Both answer the same few DevTools commands (`Page`), so looks, live frames and
//! renders drive either alike, all of it blocking work on the blocking pool.
//!
//! What a page does with an effect is said here once: loaded and waited for as long as it's getting anywhere
//! (`load`), a moment drawn (`seek`) and shot (`shot`), as effects.ts and frame_capture.ts did.

pub mod capture;
pub mod chrome;
pub mod evidence;
pub mod slots;
pub mod webkit;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{json, Value};

pub use chrome::ChromePage;
pub use webkit::WebKitPage;

/// What a page is opened for.
#[derive(Clone, Debug)]
pub struct Opening {
    /// The profile folder's prefix under the temp folder ("edit-effect-"): names whose Chrome it is.
    pub profile: &'static str,
    pub width: u32,
    pub height: u32,
    /// Draw on the graphics card (Metal on a Mac, Vulkan on Linux, OpenGL under WSL).
    pub gpu: bool,
    /// Its page needs no card (no WebGL): Linux's WebKit draws it without one when the card has no slot free.
    pub off_card: bool,
    /// What it's for, in an error's words: "Looking at an effect".
    pub what: String,
    /// Drawn in WebKit when it's here, else in Chrome.
    pub webkit: bool,
    /// Opened only if the machine's budget has room now (a render's pages past its first).
    pub spare: bool,
}

/// One page, in Chrome or WebKit.
pub enum Page {
    Chrome(ChromePage),
    WebKit(WebKitPage),
}

/// A page's errors with what it means: no page now (a spare not opened) or why it can't be.
#[derive(Debug)]
pub enum OpenError {
    /// A spare asked for with the machine's browsers all in use: not an error, just no more pages.
    NoSpare,
    Failed(String),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoSpare => formatter.write_str("the machine's browsers are all in use"),
            Self::Failed(why) => formatter.write_str(why),
        }
    }
}

/// What an open browser holds until it ends: its share of the machine's budget and its slot of the card.
pub type Held = (slots::Lease, Option<edit_engine::gpu::Slot>);

/// The machine's browsers: their budget, which Chrome and which WebKit, and what's known of them.
pub struct Browsers {
    pub home: PathBuf,
    pub slots: Arc<slots::Slots>,
    /// Edit's headless shell (macOS), once found or fetched.
    pub shell: Mutex<Option<PathBuf>>,
    /// Tests: the Chrome to run (`Some(None)`: none here).
    pub chrome_override: Mutex<Option<Option<PathBuf>>>,
    /// Linux: whether Chrome draws WebGL on Vulkan here, once asked.
    pub vulkan: Mutex<Option<bool>>,
    /// Profile prefixes swept of Chromes an earlier Edit left.
    pub swept: Mutex<HashSet<String>>,
    /// Tests: the WebKit helper to run (`Some(None)`: none here).
    webkit_override: Mutex<Option<Option<PathBuf>>>,
    /// The helper found (and built in a dev run), once looked for.
    webkit_found: Mutex<Option<Option<PathBuf>>>,
    /// Whether Chrome may draw on the graphics card (tests turn it off).
    gpu: AtomicBool,
}

impl Browsers {
    pub fn new(home: &Path) -> Self {
        Self {
            home: home.to_path_buf(),
            slots: Arc::new(slots::Slots::default()),
            shell: Mutex::new(None),
            chrome_override: Mutex::new(None),
            vulkan: Mutex::new(None),
            swept: Mutex::new(HashSet::new()),
            webkit_override: Mutex::new(None),
            webkit_found: Mutex::new(None),
            gpu: AtomicBool::new(true),
        }
    }

    pub fn gpu_allowed(&self) -> bool {
        self.gpu.load(Ordering::Relaxed)
    }

    /// Tests: draw on the CPU only.
    pub fn allow_gpu(&self, on: bool) {
        self.gpu.store(on, Ordering::Relaxed);
    }

    /// Tests: the WebKit helper to run, or none.
    pub fn use_webkit(&self, helper: Option<PathBuf>) {
        *self.webkit_override.lock() = Some(helper);
    }

    /// Tests: the Chrome to run, or none.
    pub fn use_chrome(&self, chrome: Option<PathBuf>) {
        *self.chrome_override.lock() = Some(chrome);
    }

    /// The WebKit helper, ready to run (blocking: built first in a dev run whose sources changed), or None.
    pub fn webkit_helper(&self) -> Option<PathBuf> {
        if let Some(chosen) = self.webkit_override.lock().clone() {
            return chosen;
        }
        let mut found = self.webkit_found.lock();
        if let Some(known) = found.clone() {
            return known;
        }
        let ready =
            webkit::find().and_then(|(path, build)| webkit::prepare(&path, build.as_deref()));
        *found = Some(ready.clone());
        ready
    }

    fn webkit_overridden(&self) -> bool {
        self.webkit_override
            .lock()
            .as_ref()
            .is_some_and(Option::is_some)
    }

    /// Whether any Chrome is here to draw in.
    pub fn has_chrome(&self) -> bool {
        chrome::headless_binary(self).is_some()
    }

    /// The server is stopping: no browser waits for a lease any more.
    pub fn stop(&self) {
        self.slots.stop();
    }
}

/// A page at `opening`'s size (blocking): WebKit when asked and here, else Chrome, which is started again once when it
/// doesn't start. Linux's WebKit draws on the graphics card with a slot of it, else without the card (`cpu`) for a page
/// that needs none (`off_card`, or not asked to draw on it); one that needs the card and gets no slot is drawn in
/// Chrome.
pub fn open(browsers: &Arc<Browsers>, opening: &Opening) -> Result<Page, OpenError> {
    open_on(browsers, opening, None)
}

/// A place on Linux's graphics card for a page that needs it, waited for while every place is taken: `most` at most,
/// less once `stop` says so. None when there's none by then, or when the card can't be used at all (a Mac's is always
/// free): the page is then drawn without it.
pub fn card(
    browsers: &Browsers,
    what: &str,
    most: Duration,
    stop: &dyn Fn() -> bool,
) -> Option<edit_engine::gpu::Slot> {
    if !cfg!(target_os = "linux") || !browsers.gpu_allowed() {
        return None;
    }
    let started = Instant::now();
    loop {
        if let Some(slot) = edit_engine::gpu::take(what) {
            if started.elapsed() > Duration::from_secs(1) {
                crate::diag::info(
                    "browser",
                    &format!(
                        "{what}: on the graphics card after {} s",
                        started.elapsed().as_secs()
                    ),
                );
            }
            return Some(slot);
        }
        if !edit_engine::gpu::nvenc() || stop() {
            return None;
        }
        if started.elapsed() >= most {
            if !most.is_zero() {
                crate::diag::warn(
                    "browser",
                    &format!(
                        "{what}: the graphics card had no place free for {} s, so it's drawn without it",
                        most.as_secs()
                    ),
                );
            }
            return None;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// `open`, on the card's place `card` already taken for it.
pub fn open_on(
    browsers: &Arc<Browsers>,
    opening: &Opening,
    mut card: Option<edit_engine::gpu::Slot>,
) -> Result<Page, OpenError> {
    let take = || {
        if opening.spare {
            browsers
                .slots
                .try_take(&opening.what)
                .ok_or(OpenError::NoSpare)
        } else {
            browsers
                .slots
                .take(&opening.what)
                .map_err(OpenError::Failed)
        }
    };
    let wants_webkit = opening.webkit && cfg!(any(target_os = "macos", target_os = "linux"));
    if wants_webkit {
        if let Some(helper) = browsers.webkit_helper() {
            let card = card.take().or_else(|| {
                (cfg!(target_os = "linux") && opening.gpu)
                    .then(|| edit_engine::gpu::take(&format!("WebKit: {}", opening.what)))
                    .flatten()
            });
            let cpu =
                cfg!(target_os = "linux") && card.is_none() && (!opening.gpu || opening.off_card);
            let may =
                !cfg!(target_os = "linux") || card.is_some() || cpu || browsers.webkit_overridden();
            if may {
                let lease = take()?;
                match webkit::open(&helper, opening, lease, card, cpu) {
                    Ok(page) => return Ok(Page::WebKit(page)),
                    Err(error) => {
                        crate::diag::warn("webkit", &format!("{error}: drawn in Chrome instead"))
                    }
                }
            }
        }
    }
    let lease = take()?;
    match chrome::open(browsers, opening, lease, card) {
        Ok(page) => Ok(Page::Chrome(page)),
        Err(error)
            if error.contains("Chrome didn't start") || error.contains("Chrome has no page") =>
        {
            crate::diag::warn("chrome", &format!("{error} Starting another."));
            let lease = take()?;
            chrome::open(browsers, opening, lease, None)
                .map(Page::Chrome)
                .map_err(OpenError::Failed)
        }
        Err(error) => Err(OpenError::Failed(error)),
    }
}

impl Page {
    /// Closing a CPU page or one whose browser already exited cannot
    /// free a hardware encoder slot.
    pub(crate) fn holds_gpu_slot(&self) -> bool {
        let held = match self {
            Self::Chrome(page) => &page.held,
            Self::WebKit(page) => &page.held,
        };
        held.lock().as_ref().is_some_and(|(_, gpu)| gpu.is_some())
    }

    pub fn call(&self, method: &str, params: Value, wait: Duration) -> Result<Value, String> {
        match self {
            Self::Chrome(page) => page.call(method, params, wait),
            Self::WebKit(page) => page.call(method, &params, wait),
        }
    }

    pub fn evaluate(&self, expression: &str, wait: Duration) -> Result<Value, String> {
        match self {
            Self::Chrome(page) => page.evaluate(expression, wait),
            Self::WebKit(page) => page.evaluate(expression, wait),
        }
    }

    pub fn closed(&self) -> bool {
        match self {
            Self::Chrome(page) => page.closed(),
            Self::WebKit(page) => page.closed(),
        }
    }

    pub fn close(&self) {
        match self {
            Self::Chrome(page) => page.close(),
            Self::WebKit(page) => page.close(),
        }
    }

    pub fn webkit(&self) -> Option<&WebKitPage> {
        match self {
            Self::WebKit(page) => Some(page),
            Self::Chrome(_) => None,
        }
    }

    pub fn engine(&self) -> &'static str {
        match self {
            Self::Chrome(_) => "Chrome",
            Self::WebKit(_) => "WebKit",
        }
    }

    /// Goes to `url` and waits for its load (Chrome answers a navigation as it starts; WebKit once it's loaded).
    pub fn navigate(&self, url: &str, wait: Duration) -> Result<(), String> {
        match self {
            Self::WebKit(page) => page
                .call("Page.navigate", &json!({ "url": url }), wait)
                .map(|_| ()),
            Self::Chrome(page) => {
                let seen = page.loads.count();
                let answer = page.call("Page.navigate", json!({ "url": url }), wait)?;
                if let Some(error) = answer.get("errorText").and_then(Value::as_str) {
                    return Err(format!("Chrome couldn't load the page ({error})"));
                }
                // The page's own wait (`settle`) is what counts: a load that never fires is waited out there.
                let _ = page
                    .loads
                    .wait_past(seen, Instant::now() + wait.min(Duration::from_secs(15)));
                Ok(())
            }
        }
    }

    /// A PNG of the page's `width`×`height` at `scale`, nothing behind it.
    pub fn shot(
        &self,
        width: u32,
        height: u32,
        scale: f64,
        wait: Duration,
    ) -> Result<Vec<u8>, String> {
        use base64::Engine;
        let answer = self.call(
            "Page.captureScreenshot",
            json!({
                "format": "png", "optimizeForSpeed": true,
                "clip": { "x": 0, "y": 0, "width": width, "height": height, "scale": scale },
            }),
            wait,
        )?;
        let data = answer
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{} drew nothing", self.engine()))?;
        base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|error| format!("{}'s picture: {error}", self.engine()))
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        self.close();
    }
}

/// How long a page may wait on what it never gets: quiet this long (nothing running, nothing arriving), working
/// this long in all, a seek this long.
#[derive(Clone, Copy, Debug)]
pub struct Waits {
    pub quiet: Duration,
    pub working_most: Duration,
    pub seek: Duration,
}

pub const WAITS: Waits = Waits {
    quiet: Duration::from_secs(15),
    working_most: Duration::from_secs(10 * 60),
    seek: Duration::from_secs(60),
};

/// What a page did getting ready: its length, whether it has a seek, how long it took and the longest its code ran
/// without a break (ms).
#[derive(Clone, Debug, Default)]
pub struct Loaded {
    pub duration: f64,
    /// When each of its lines types on (`window.typing`, its own seconds).
    pub typing: Vec<[f64; 2]>,
    pub seek: bool,
    pub ms: u64,
    pub longest: f64,
}

/// What the runtime says of a page (`problems`, `errors`).
#[derive(Clone, Debug, Default)]
pub struct Said {
    pub problems: Vec<String>,
    pub errors: Vec<String>,
}

pub fn said(page: &Page) -> Result<Said, String> {
    let value = page.evaluate(
        "({ problems: [...window.__edit.problems], errors: [...window.__edit.errors] })",
        Duration::from_secs(60),
    )?;
    let list = |key: &str| -> Vec<String> {
        value
            .get(key)
            .and_then(Value::as_array)
            .map(|all| {
                all.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    Ok(Said {
        problems: list("problems"),
        errors: list("errors"),
    })
}

/// The words a page that never got ready is failed with.
pub struct Stuck<'a> {
    pub name: &'a str,
    /// Files it asked for since it started that its folder hasn't.
    pub missed: &'a dyn Fn() -> Vec<String>,
}

/// Opens an effect's page (`url`, carrying `token`) and waits for it to be ready for as long as it's getting anywhere
/// (effects.ts `load`): its code running, a file arriving, a font loading, a worker answering (`settle`).
pub fn load(
    page: &Page,
    url: &str,
    token: &str,
    stuck: &Stuck<'_>,
    waits: Waits,
) -> Result<Loaded, String> {
    let started = Instant::now();
    page.navigate(url, Duration::from_secs(60))?;
    let poll = format!(
        "(() => {{ if (!location.search.includes({}) || !window.__edit) return null; const now = window.__edit.waiting(); return {{ ...now, unplayable: window.__editUnplayable ?? null, done: now.loaded }}; }})()",
        serde_json::to_string(token).unwrap_or_default()
    );
    let never = |errors: &[String]| {
        let mut parts = vec![format!(
            "{}'s window.ready never resolved: its page got nowhere for {} s (no code running, nothing loading), waiting on something that never comes",
            stuck.name,
            waits.quiet.as_secs()
        )];
        let asked: Vec<String> = (stuck.missed)()
            .iter()
            .map(|path| format!("\"{path}\""))
            .collect();
        parts.push(if asked.is_empty() {
            "a picture, font or video whose load it waits for and whose error it never hears, or a Promise nothing resolves".to_owned()
        } else {
            format!("it asked for {}, not in its folder", asked.join(", "))
        });
        if !errors.is_empty() {
            parts.push(format!("it said: {}", errors.join("; ")));
        }
        format!(
            "{}. Everything it loads must be in its own folder.",
            parts.join(": ")
        )
    };
    let done = settle(
        page,
        &poll,
        waits,
        &Settling {
            stuck: &never,
            endless: format!(
                "{}'s page was still working on window.ready after {} minutes: a loop that never ends, or work to make lighter",
                stuck.name,
                waits.working_most.as_secs() / 60
            ),
            unloaded: format!("{}'s page didn't load in {}", stuck.name, page.engine()),
        },
    )?;
    Ok(Loaded {
        duration: done.get("duration").and_then(Value::as_f64).unwrap_or(0.0),
        typing: done
            .get("typing")
            .and_then(|typing| serde_json::from_value(typing.clone()).ok())
            .unwrap_or_default(),
        seek: done.get("seek").and_then(Value::as_bool).unwrap_or(false),
        ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        longest: done.get("longest").and_then(Value::as_f64).unwrap_or(0.0),
    })
}

/// The words a page that got nowhere is failed with (effects.ts `settle`'s `said`): quiet with what it said, still
/// working past the most, or never there at all.
pub struct Settling<'a> {
    pub stuck: &'a dyn Fn(&[String]) -> String,
    pub endless: String,
    pub unloaded: String,
}

/// Waits for `poll` (an expression answering the runtime's `waiting()` with `done`, or null before the runtime is
/// there) to be done, for as long as the page gets anywhere (effects.ts `settle`): its main thread working (Chrome's
/// own count, which it answers even while the page's code runs on without a break), a file arriving, a font loading,
/// a worker answering. Refused with what it was waiting on once nothing has happened for `waits.quiet`, or after
/// `waits.working_most` in all. Answers what `done` was.
pub fn settle(page: &Page, poll: &str, waits: Waits, said: &Settling<'_>) -> Result<Value, String> {
    let started = Instant::now();
    let chrome = matches!(page, Page::Chrome(_));
    if chrome {
        let _ = page.call("Performance.enable", json!({}), Duration::from_secs(5));
    }
    let mut working = Instant::now();
    let mut task: Option<(f64, Instant)> = None;
    let mut seen = false;
    let mut errors: Vec<String> = Vec::new();
    loop {
        if chrome {
            let metrics = page
                .call("Performance.getMetrics", json!({}), Duration::from_secs(5))
                .ok();
            let count = metrics
                .as_ref()
                .and_then(|metrics| metrics.get("metrics"))
                .and_then(Value::as_array)
                .and_then(|all| {
                    all.iter()
                        .find(|one| one.get("name").and_then(Value::as_str) == Some("TaskDuration"))
                })
                .and_then(|one| one.get("value"))
                .and_then(Value::as_f64);
            if let Some(count) = count {
                let now = Instant::now();
                // Its main thread running more than a sliver of the time: still working.
                if let Some((before, at)) = task {
                    if count - before > now.duration_since(at).as_secs_f64() * 0.02 {
                        working = now;
                    }
                }
                task = Some((count, now));
            }
        }
        if page.closed() {
            return Err(format!("{} closed", page.engine()));
        }
        let asked = Instant::now();
        let state = match page.evaluate(poll, Duration::from_secs(5)) {
            Ok(state) => Some(state),
            Err(error) if page.closed() => return Err(error),
            // Its code running on without a break answers nothing: working.
            Err(error) if error.contains("timed out") => {
                working = Instant::now();
                None
            }
            Err(_) => None,
        };
        let now = Instant::now();
        if let Some(state) = state.filter(|state| !state.is_null()) {
            seen = true;
            errors = state
                .get("errors")
                .and_then(Value::as_array)
                .map(|all| {
                    all.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            // A video WebKit has no decoder for (its shim says so): drawn in Chrome, not waited on.
            if let Some(media) = state.get("unplayable").and_then(Value::as_str) {
                return Err(format!("{} can't play {media} here", page.engine()));
            }
            if let Some(done) = state.get("done").filter(|done| !done.is_null()) {
                return Ok(done.clone());
            }
            let blocked = now.duration_since(asked) > Duration::from_secs(1);
            let unheard = state.get("unheard").and_then(Value::as_f64).unwrap_or(0.0) > 0.0;
            let quiet = state
                .get("quiet")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                .max(0.0);
            let last = if blocked || unheard {
                now
            } else {
                now.checked_sub(Duration::from_secs_f64(quiet / 1000.0))
                    .unwrap_or(now)
            };
            working = working.max(last);
        }
        if now.duration_since(working) > waits.quiet {
            if !seen {
                return Err(said.unloaded.clone());
            }
            return Err((said.stuck)(&errors));
        }
        if now.duration_since(started) > waits.working_most {
            return Err(said.endless.clone());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// How Edit asks an effect page for a frame (effect_seek.ts): `window.__edit.seek(t)`, with a map's tile wait
/// enforced around the page's own seek.
pub fn seek_expression(time: f64) -> String {
    format!(
        r#"(() => {{
    const own = window.seek;
    if (typeof own !== "function") return window.__edit.seek({time});
    window.seek = (t) => {{
      const drawn = own.call(window, t);
      const waiting = typeof window.__editMapWait === "function" ? window.__editMapWait() : null;
      return waiting && typeof waiting.then === "function" ? Promise.resolve(drawn).then(() => waiting) : drawn;
    }};
    try {{
      return window.__edit.seek({time});
    }} finally {{
      window.seek = own;
    }}
  }})()"#
    )
}

/// What's said of a seek that never finished in a page that still answers: its code's, waiting on something that
/// never comes.
pub fn seek_never_finished(time: f64, seek: Duration, said: &[String]) -> String {
    let head = format!(
        "its page's seek({time:.2}) never finished in {} s",
        seek.as_secs()
    );
    if said.is_empty() {
        format!("{head}, though the page answered: it waits on something that never comes (a video that never loads or seeks, a picture or font whose load it awaits and whose error it never hears, a Promise nothing resolves). Give every wait in seek(t) a time limit")
    } else {
        format!("{head}, after it said: {}", said.join("; "))
    }
}

/// Second `time` drawn in `page`; what the page threw at it is the error, in the words a render fails with.
pub fn seek(page: &Page, time: f64, waits: Waits) -> Result<(), String> {
    sought(page, time, waits).map(|_| ())
}

/// `seek`, with what the page said of the picture it left (a render's page names it: effect_prints.html).
pub fn sought(page: &Page, time: f64, waits: Waits) -> Result<Value, String> {
    answered(page, &seek_expression(time), time, waits)
}

/// What `expression`, which asks the page for second `time`, answers.
pub fn answered(page: &Page, expression: &str, time: f64, waits: Waits) -> Result<Value, String> {
    let answer = match page.evaluate(expression, waits.seek) {
        Ok(answer) => answer,
        Err(error) if !page.closed() && error.contains("timed out") => {
            let errors = page
                .evaluate("[...window.__edit.errors]", Duration::from_secs(5))
                .map_err(|_| error.clone())?;
            let said: Vec<String> = errors
                .as_array()
                .map(|all| {
                    all.iter()
                        .filter_map(Value::as_str)
                        .map(crate::effects::first_lines)
                        .collect()
                })
                .unwrap_or_default();
            return Err(seek_never_finished(time, waits.seek, &said));
        }
        Err(error) => return Err(error),
    };
    if let Some(error) = answer.get("error").and_then(Value::as_str) {
        return Err(format!(
            "its page threw at {time:.2} s: {}",
            crate::effects::first_lines(error)
        ));
    }
    Ok(answer)
}

/// Nothing behind the page: what it leaves unpainted is see-through.
pub fn see_through(page: &Page) -> Result<(), String> {
    page.call(
        "Emulation.setDefaultBackgroundColorOverride",
        json!({ "color": { "r": 0, "g": 0, "b": 0, "a": 0 } }),
        Duration::from_secs(15),
    )
    .map(|_| ())
}
