//! Coded effects (effects.ts, Edit V2). A graphic is a web page the agent
//! writes, kept as a folder of code among the project's media:
//!
//! ```text
//! <home>/media/<project>/effects/<name>/scene.html   (and whatever it loads from beside it)
//! ```
//!
//! The page draws any moment on request (`window.duration`, `window.ready`,
//! `window.seek(t)`: effect_runtime.html, put into the page by `serve`). The
//! viewer plays it live in a frame over the picture; the agent looks at it as
//! stills (`look`); once its code has settled it's rendered frame by frame
//! (`render`) and the video takes its still's place under the same media id
//! (`Media::effect_key` says which version of the code it is), so the engine
//! plays and exports it like footage. A frame of the edit asked for before
//! its render is done draws it live from its code (`live`, `/frame/{n}`).
//! Looks and render status select the graphics they need before reading any
//! of their folders. Only a full listing walks the project's other effects.
//!
//! The page is shut in wherever it runs: no origin of its own, no network,
//! nothing loaded from outside its own folder (`serve::policy`). Its files are
//! served under `/api/effects/<KEY>/…`, `KEY` made anew each start and told
//! only to Edit's own page, the one path a page with no origin may read
//! (http/host.rs lets it by the host and token checks on that path alone).
//!
//! Three ways an effect is drawn, the first that applies:
//! - **Edit's own compositor** (`edit_engine::fast_effect`): a folder whose
//!   `scene.json` is text and solids (a title, a lower third, a card) is drawn
//!   on the GPU and streamed into FFmpeg, no browser at all (hundreds of frames
//!   a second where a page draws a handful).
//! - **WebKit** (`browser::webkit`): the Mac's own (its `encode` op makes the
//!   video on VideoToolbox inside the helper), or WebKitGTK on Linux, where
//!   even maps can draw with it (`render::webkit_draws`).
//! - **Chrome** (`browser::chrome`), headless, for pages unsuitable for WebKit
//!   and wherever WebKit isn't there or failed.
//!
//! Every render's key (`code_key`) is Edit's runtime and faces (`RENDERER`),
//! the frame it's drawn at and the code's files by content: the same as the
//! Bun server's to the byte, so the renders already on every team Mac and in
//! the cloud stay current when this server takes over.

pub mod fonts;
pub mod hash;
pub mod live;
pub mod look;
pub mod map;
pub mod ready;
pub mod render;
pub mod serve;
pub(crate) mod versions;
pub mod watch;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, OnceLock, Weak};

use edit_core::{ClipContent, Media, Project};
use parking_lot::{Mutex, RwLock};
use regex::Regex;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::browser::Browsers;
use crate::store::Store;
use crate::App;

pub use hash::fingerprint;

/// Edit's side of every effect page, put in ahead of the page's own code.
pub const RUNTIME: &str = include_str!("effect_runtime.html");
/// What Edit watches while a page gets ready: no part of a render's key, as it changes no picture.
pub const WATCH: &str = include_str!("effect_watch.html");
/// Where in its own folder a render's page hands its pictures back (`render::pixels`).
pub const PIXELS: &str = "edit-pixels";
/// The page an effect's folder must have (or `FAST_ENTRY`).
pub const ENTRY: &str = "scene.html";
/// An effect of text and solids Edit's compositor draws (`edit_engine::fast_effect::FastEffect`, as JSON).
pub const FAST_ENTRY: &str = "scene.json";
/// What an effect writes to say what's beneath it was made from (effect_inputs.ts): code, unlike the video itself.
pub const BENEATH_MARK: &str = ".beneath.json";
/// The video Edit makes of what's beneath an effect: never code.
pub const BENEATH: &str = "beneath.mp4";

/// One of Edit's own faces, there for every effect page as if it were in its folder (`edit-fonts/<file>`).
pub struct BuiltInFont {
    pub family: &'static str,
    pub weight: u32,
    pub file: &'static str,
    /// Added after renders were made: no part of a render's key (no page drawn before could have used it).
    pub later: bool,
}

/// Edit's own faces (the renderer's, crates/edit-render/fonts), as effects.ts lists them: their order is the key's.
pub const FONTS: &[BuiltInFont] = &[
    BuiltInFont {
        family: "Geist",
        weight: 400,
        file: "Geist-Regular.ttf",
        later: false,
    },
    BuiltInFont {
        family: "Geist",
        weight: 500,
        file: "Geist-Medium.ttf",
        later: false,
    },
    BuiltInFont {
        family: "Geist",
        weight: 600,
        file: "Geist-SemiBold.ttf",
        later: false,
    },
    BuiltInFont {
        family: "Geist",
        weight: 700,
        file: "Geist-Bold.ttf",
        later: false,
    },
    BuiltInFont {
        family: "Geist",
        weight: 900,
        file: "Geist-Black.ttf",
        later: false,
    },
    BuiltInFont {
        family: "Geist Mono",
        weight: 500,
        file: "GeistMono-Medium.ttf",
        later: false,
    },
    BuiltInFont {
        family: "Geist Mono",
        weight: 600,
        file: "GeistMono-SemiBold.ttf",
        later: false,
    },
    BuiltInFont {
        family: "Montserrat",
        weight: 600,
        file: "Montserrat-SemiBold.ttf",
        later: false,
    },
    BuiltInFont {
        family: "Reenie Beanie",
        weight: 400,
        file: "ReenieBeanie.ttf",
        later: false,
    },
    BuiltInFont {
        family: "VT323",
        weight: 400,
        file: "VT323-Regular.ttf",
        later: false,
    },
    BuiltInFont {
        family: "Tinos",
        weight: 400,
        file: "Tinos-Regular.ttf",
        later: false,
    },
    BuiltInFont {
        family: "Tinos",
        weight: 700,
        file: "Tinos-Bold.ttf",
        later: false,
    },
    BuiltInFont {
        family: "Arimo",
        weight: 400,
        file: "Arimo-Regular.ttf",
        later: false,
    },
    BuiltInFont {
        family: "Arimo",
        weight: 700,
        file: "Arimo-Bold.ttf",
        later: false,
    },
];

fn faces(only_keyed: bool) -> String {
    FONTS
        .iter()
        .filter(|font| !only_keyed || !font.later)
        .map(|font| {
            format!(
                "@font-face {{ font-family: \"{}\"; font-weight: {}; src: url(edit-fonts/{}); }}",
                font.family, font.weight, font.file
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The faces, declared for the page: loaded only when the page uses one.
pub static FACES: LazyLock<String> = LazyLock::new(|| faces(false));
/// The faces a render's key has: all but those added `later`.
pub static KEYED: LazyLock<String> = LazyLock::new(|| faces(true));

/// What of Edit's own is in every render's key: its runtime and its faces. A change to either draws every effect of
/// every project again, on every computer that opens one; the tests pin it so that's never by accident.
pub static RENDERER: LazyLock<String> = LazyLock::new(|| fingerprint(&[RUNTIME, KEYED.as_str()]));

/// What the runtime says of a CSS animation running, which it checks at a page's first seek alone.
pub static ANIMATION: LazyLock<String> = LazyLock::new(|| {
    Regex::new(r#"problem\("(A CSS animation[^"]*)"\)"#)
        .ok()
        .and_then(|found| found.captures(RUNTIME))
        .and_then(|found| found.get(1))
        .map(|found| found.as_str().to_owned())
        .unwrap_or_default()
});

/// Edit's own families (`FONTS`).
pub fn own_families() -> Vec<&'static str> {
    let mut families: Vec<&'static str> = Vec::new();
    for font in FONTS {
        if !families.contains(&font.family) {
            families.push(font.family);
        }
    }
    families
}

static NAME: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,39}$").ok());

/// Whether `name` can be an effect's folder: lower-case letters, digits and hyphens.
pub fn valid_name(name: &str) -> bool {
    NAME.as_ref().is_some_and(|pattern| pattern.is_match(name))
}

/// Where a project's effects are kept: a folder each, by name.
pub fn root(store: &Store, project: &str) -> PathBuf {
    store.uploads_dir(project).join("effects")
}

/// One effect's folder; a name that isn't lower-case letters, digits and hyphens is refused, and so is a link in its
/// place: an agent can make one, and what it led to would be read as the effect's own files.
pub fn folder(store: &Store, project: &str, name: &str) -> Result<PathBuf, String> {
    if !valid_name(name) {
        return Err(format!(
            "an effect's name is lower-case letters, digits and hyphens (its folder's name): \"{name}\" isn't"
        ));
    }
    let dir = root(store, project).join(name);
    if std::fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_symlink()) {
        return Err(format!(
            "{name} is a link to another folder, not an effect: write its files in a folder of its own"
        ));
    }
    Ok(dir)
}

/// Takes out every link under `dir` (a real path) that leads out of it. Nothing a link out of an effect leads to is
/// ever served or drawn; left there, another agent's file tools could follow one that Codex's shell made.
pub(crate) fn drop_links_out(dir: &Path) {
    let mut left = vec![dir.to_path_buf()];
    while let Some(folder) = left.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_symlink() => {
                    if !std::fs::canonicalize(&path).is_ok_and(|real| real.starts_with(dir)) {
                        let _ = std::fs::remove_file(&path);
                    }
                }
                Ok(kind) if kind.is_dir() => left.push(path),
                _ => {}
            }
        }
    }
}

/// A fast effect's scene, the text of `dir`'s `FAST_ENTRY`, when the file itself is in the folder: a link out of it
/// isn't followed.
pub(crate) fn fast_scene(dir: &Path) -> std::io::Result<String> {
    let real = std::fs::canonicalize(dir.join(FAST_ENTRY))?;
    if !real.starts_with(std::fs::canonicalize(dir)?) {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    std::fs::read_to_string(real)
}

/// The size an effect is drawn at, and its frames a second: the project's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
}

impl Frame {
    pub fn of(project: &Project) -> Self {
        Self {
            width: project.settings.width,
            height: project.settings.height,
            fps: project.fps(),
        }
    }

    /// As a key has it: `1920x1080@30`, `1920x1080@29.97002997002997` (JavaScript's numbers, which Rust's match).
    pub fn key_text(&self) -> String {
        format!("{}x{}@{}", self.width, self.height, self.fps)
    }

    /// The project's rate as FFmpeg reads it ("30", "30000/1001").
    pub fn rate_arg(project: &Project) -> String {
        let whole = project.settings.fps.max(1);
        if project.settings.ntsc {
            format!("{}/1001", whole * 1000)
        } else {
            whole.to_string()
        }
    }
}

/// One of a project's effects as the page and the agent see it.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Effect {
    pub name: String,
    /// When its newest file last changed (ms): a new number is a new page to load.
    pub changed: u64,
    /// Its page's address on this server, for the viewer's frame.
    pub page: String,
    /// The version of its code (`code_key`): a media whose `effect_key` is this one plays its render, not the page.
    pub key: String,
    /// Its files' key as renders had it before Nov 16 (`old_key`): a render saved with that is of this code too.
    pub old: String,
}

/// A file of a folder: its path inside it, size, and when it changed (ms).
pub type Listed = (String, u64, u64);

fn modified_ms(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(unix)]
fn inode(meta: &std::fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::ino(meta)
}

#[cfg(not(unix))]
fn inode(_meta: &std::fs::Metadata) -> u64 {
    0
}

/// Every file in a folder, however deep: its path inside the folder, size and when it changed, by path.
pub fn files_in(dir: &Path) -> std::io::Result<Vec<Listed>> {
    let mut found = Vec::new();
    walk(dir, "", &mut found)?;
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found)
}

fn walk(dir: &Path, under: &str, found: &mut Vec<Listed>) -> std::io::Result<()> {
    let here = if under.is_empty() {
        dir.to_path_buf()
    } else {
        dir.join(under)
    };
    for entry in std::fs::read_dir(&here)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let inside = if under.is_empty() {
            name
        } else {
            format!("{under}/{name}")
        };
        let kind = entry.file_type()?;
        if kind.is_dir() {
            walk(dir, &inside, found)?;
        } else if kind.is_file() {
            let meta = std::fs::metadata(dir.join(&inside))?;
            found.push((inside, meta.len(), modified_ms(&meta)));
        }
    }
    Ok(())
}

/// Whether a file is read as code or its settings: what it says shows in what the page draws.
pub(crate) fn code_name(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [
        ".html", ".htm", ".js", ".mjs", ".css", ".json", ".md", ".txt",
    ]
    .iter()
    .any(|kind| lower.ends_with(kind))
}

/// Whether a file of an effect's folder is its code: not what Edit makes again from the timeline (`beneath.mp4`) nor a
/// write that hasn't finished.
pub fn is_code(path: &str) -> bool {
    path != BENEATH && !path.ends_with(".partial.mp4")
}

/// A file's identity while it stays the same: its size, time and inode.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified_ns: u128,
    ino: u64,
}

impl Stamp {
    fn of(meta: &std::fs::Metadata) -> Self {
        Self {
            size: meta.len(),
            modified_ns: meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |since| since.as_nanos()),
            ino: inode(meta),
        }
    }
}

/// The files an effect's folder can name a font in: its page, scripts, styles and drawings.
static NAMES_FONTS: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)\.(html?|m?js|css|svg)$").ok());
/// A file bigger than this is data (a tracked path, sound levels), never read for the fonts it names.
const NAMES_MOST_BYTES: u64 = 2 * 1024 * 1024;

fn names_fonts(path: &str) -> bool {
    NAMES_FONTS
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(path))
}

/// The font families a file names and the ones it declares itself (`fonts::named_in`).
type Namings = Arc<(Vec<String>, Vec<String>)>;

/// What's read of code files, kept while each stays the same: a folder's key is read on every listing and save.
#[derive(Default)]
struct Read {
    contents: Mutex<HashMap<PathBuf, (Stamp, String)>>,
    lower: Mutex<HashMap<PathBuf, (Stamp, Arc<str>)>>,
    namings: Mutex<HashMap<PathBuf, (Stamp, Namings)>>,
    keys: Mutex<HashMap<String, String>>,
}

impl Read {
    /// A file's sha256, read again only when it changed.
    fn sha256_of(&self, path: &Path) -> std::io::Result<String> {
        let meta = std::fs::metadata(path)?;
        let stamp = Stamp::of(&meta);
        if let Some((known, sha)) = self.contents.lock().get(path) {
            if *known == stamp {
                return Ok(sha.clone());
            }
        }
        let mut hasher = Sha256::new();
        let mut file = std::fs::File::open(path)?;
        std::io::copy(&mut file, &mut hasher)?;
        let sha = hex(&hasher.finalize());
        let mut contents = self.contents.lock();
        if contents.len() > 20_000 {
            contents.clear();
        }
        contents.insert(path.to_path_buf(), (stamp, sha.clone()));
        Ok(sha)
    }

    fn lower_text_of(&self, path: &Path, meta: &std::fs::Metadata) -> std::io::Result<Arc<str>> {
        let stamp = Stamp::of(meta);
        if let Some((known, text)) = self.lower.lock().get(path) {
            if *known == stamp {
                return Ok(Arc::clone(text));
            }
        }
        let text: Arc<str> = String::from_utf8_lossy(&std::fs::read(path)?)
            .to_lowercase()
            .into();
        let mut lower = self.lower.lock();
        if lower.len() > 5_000 {
            lower.clear();
        }
        lower.insert(path.to_path_buf(), (stamp, Arc::clone(&text)));
        Ok(text)
    }

    fn namings_of(
        &self,
        path: &Path,
        meta: &std::fs::Metadata,
    ) -> std::io::Result<Arc<(Vec<String>, Vec<String>)>> {
        let stamp = Stamp::of(meta);
        if let Some((known, named)) = self.namings.lock().get(path) {
            if *known == stamp {
                return Ok(Arc::clone(named));
            }
        }
        let named = Arc::new(fonts::named_in(&String::from_utf8_lossy(&std::fs::read(
            path,
        )?)));
        let mut namings = self.namings.lock();
        if namings.len() > 5_000 {
            namings.clear();
        }
        namings.insert(path.to_path_buf(), (stamp, Arc::clone(&named)));
        Ok(named)
    }

    fn fingerprint_kept(&self, asked: String, parts: impl FnOnce() -> Vec<String>) -> String {
        if let Some(known) = self.keys.lock().get(&asked) {
            return known.clone();
        }
        let key = fingerprint(&parts());
        let mut keys = self.keys.lock();
        if keys.len() >= 4096 {
            keys.clear();
        }
        keys.insert(asked, key.clone());
        key
    }
}

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// A file of an effect's code as V2's cloud lists a version's: its path in the folder and its content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Code {
    pub path: String,
    pub sha256: String,
}

/// What a project's timeline needs of one of its effects.
#[derive(Clone, Debug)]
pub struct Needed {
    pub name: String,
    pub media: Media,
    /// Its code here now (None: made on another computer, not here).
    pub current: Option<Effect>,
    /// Its render on the timeline is of its code as it is.
    pub fresh: bool,
}

/// Everything effects keep while Edit runs.
pub struct Effects {
    /// Random per start: part of every effect file's address, so no other site's page can name one.
    pub key: String,
    /// `/api/effects/<KEY>/`, where every effect's files are served.
    base: String,
    /// The machine's browsers (Chrome, WebKit) and their budget.
    pub browsers: Arc<Browsers>,
    read: Read,
    /// The library's fonts as last read, each with its copy here (fonts.ts `cloudFonts`).
    pub cloud_fonts: RwLock<Vec<fonts::Font>>,
    pub fonts_asked: fonts::Asked,
    pub watched: watch::Watchers,
    pub served: serve::Served,
    pub renders: render::Renders,
    versions: versions::Versions,
    pub looks: look::Looks,
    /// The app, once it's started (`start`): what watchers and timers reach back to.
    app: OnceLock<Weak<App>>,
    runtime: OnceLock<tokio::runtime::Handle>,
}

impl Effects {
    /// As if the minute a look at the kept code and fonts stands had passed (tests).
    #[doc(hidden)]
    pub fn forget_looks(&self) {
        self.versions.forget();
    }

    pub fn new(home: &Path) -> Self {
        let mut bytes = [0_u8; 16];
        if getrandom::fill(&mut bytes).is_err() {
            // No randomness from the system: the clock and the process, never a fixed key.
            let now = crate::files::now_ms();
            for (byte, from) in bytes
                .iter_mut()
                .zip(Sha256::digest(format!("{now}-{}", std::process::id())))
            {
                *byte = from;
            }
        }
        let key = hex(&bytes);
        Self {
            base: format!("/api/effects/{key}/"),
            key,
            browsers: Arc::new(Browsers::new(home)),
            read: Read::default(),
            cloud_fonts: RwLock::new(Vec::new()),
            fonts_asked: fonts::Asked::default(),
            watched: watch::Watchers::default(),
            served: serve::Served::default(),
            renders: render::Renders::default(),
            versions: versions::Versions::default(),
            looks: look::Looks::default(),
            app: OnceLock::new(),
            runtime: OnceLock::new(),
        }
    }

    /// Where every effect's files are served: `/api/effects/<KEY>/`.
    pub fn base(&self) -> &str {
        &self.base
    }

    /// An effect's folder as an address on this server (ending "/").
    pub fn address_of(&self, project: &str, name: &str) -> String {
        format!("{}{}/{name}/", self.base(), encode_uri_component(project))
    }

    /// The app, while it runs.
    pub fn app(&self) -> Option<Arc<App>> {
        self.app.get().and_then(Weak::upgrade)
    }

    /// The runtime work started from a watcher's or a thread's callback goes on.
    pub fn runtime(&self) -> Option<tokio::runtime::Handle> {
        self.runtime.get().cloned()
    }

    /// The fonts an effect of `project` has beyond Edit's own.
    pub fn fonts_for(&self, store: &Store, project: &str) -> Vec<fonts::Font> {
        fonts::fonts_for(store, project, &self.cloud_fonts.read())
    }

    /// A file's sha256, kept while it stays the same.
    pub(crate) fn content_of(&self, path: &Path) -> std::io::Result<String> {
        self.read.sha256_of(path)
    }

    /// An effect's code as V2's cloud lists a version's files.
    pub fn code_in(&self, dir: &Path) -> std::io::Result<Vec<Code>> {
        self.code_from(dir, files_in(dir)?)
    }

    fn code_from(&self, dir: &Path, files: Vec<Listed>) -> std::io::Result<Vec<Code>> {
        let mut code = Vec::new();
        for (path, _, _) in files {
            if !is_code(&path) {
                continue;
            }
            let sha256 = self.read.sha256_of(&dir.join(&path))?;
            code.push(Code { path, sha256 });
        }
        Ok(code)
    }

    /// The version of an effect's code: its files by name and content, Edit's runtime and faces, and the frame it's
    /// drawn at (effects.ts `codeKey`). Extra render inputs count only when the effect uses them.
    pub fn code_key(&self, code: &[Code], frame: Frame, used: &str) -> String {
        let mut rest = vec!["content".to_owned()];
        if !used.is_empty() {
            rest.push(used.to_owned());
        }
        rest.push(frame.key_text());
        rest.extend(
            code.iter()
                .map(|file| format!("{} {}", file.path, file.sha256)),
        );
        let asked = rest.join("\0");
        self.read.fingerprint_kept(asked, || {
            let mut parts = vec![RUNTIME.to_owned(), KEYED.clone()];
            parts.extend(rest);
            parts
        })
    }

    /// The key renders had until Nov 16: the files by name, size and when they last changed (effects.ts `oldKey`).
    pub fn old_key(&self, files: &[Listed], frame: Frame, used: &str) -> String {
        let mut rest = Vec::new();
        if !used.is_empty() {
            rest.push(used.to_owned());
        }
        rest.push(frame.key_text());
        rest.extend(
            files
                .iter()
                .map(|(path, size, changed)| format!("{path} {size} {changed}")),
        );
        let asked = format!("old\0{}", rest.join("\0"));
        self.read.fingerprint_kept(asked, || {
            let mut parts = vec![RUNTIME.to_owned(), KEYED.clone()];
            parts.extend(rest);
            parts
        })
    }

    /// The fonts beyond Edit's own an effect's code names, for its key (effects.ts `fontsUsed`): named anywhere in its
    /// code, in any case.
    fn fonts_used(&self, store: &Store, project: &str, dir: &Path) -> String {
        let all = self.fonts_for(store, project);
        if all.is_empty() {
            return String::new();
        }
        let mut named: Vec<&str> = Vec::new();
        if let Ok(files) = files_in(dir) {
            for (path, _, _) in files {
                if !is_code(&path) || !names_fonts(&path) {
                    continue;
                }
                let full = dir.join(&path);
                let Ok(meta) = std::fs::metadata(&full) else {
                    continue;
                };
                if meta.len() > NAMES_MOST_BYTES {
                    continue;
                }
                let Ok(lower) = self.read.lower_text_of(&full, &meta) else {
                    continue;
                };
                for font in &all {
                    if lower.contains(&font.family.to_lowercase())
                        && !named.contains(&font.family.as_str())
                    {
                        named.push(font.family.as_str());
                    }
                }
            }
        }
        let used: Vec<fonts::Font> = all
            .iter()
            .filter(|font| named.contains(&font.family.as_str()))
            .cloned()
            .collect();
        fonts::key_of(&used)
    }

    /// Edit's extra rendering inputs beyond the runtime and bundled faces.
    pub(crate) fn render_inputs(&self, store: &Store, project: &str, dir: &Path) -> String {
        let mut used = self.fonts_used(store, project, dir);
        if let Some(key) = map::roof_glow_key(dir) {
            used.push_str("\0canvas-roof-glow:");
            used.push_str(key);
        }
        used
    }

    /// An effect's folder's version now.
    pub fn key_of(
        &self,
        store: &Store,
        project: &str,
        dir: &Path,
        frame: Frame,
    ) -> std::io::Result<String> {
        let code = self.code_in(dir)?;
        Ok(self.code_key(&code, frame, &self.render_inputs(store, project, dir)))
    }

    /// What effect folder `dir`'s code asks for by font family, and what it declares itself, over all its files.
    fn named_fonts(&self, dir: &Path) -> (Vec<String>, Vec<String>) {
        let mut named: Vec<String> = Vec::new();
        let mut declared: Vec<String> = Vec::new();
        let Ok(files) = files_in(dir) else {
            return (named, declared);
        };
        for (path, _, _) in files {
            if !is_code(&path) || !names_fonts(&path) {
                continue;
            }
            let full = dir.join(&path);
            let Ok(meta) = std::fs::metadata(&full) else {
                continue;
            };
            if meta.len() > NAMES_MOST_BYTES {
                continue;
            }
            let Ok(known) = self.read.namings_of(&full, &meta) else {
                continue;
            };
            for family in &known.0 {
                if !named.iter().any(|one| one.eq_ignore_ascii_case(family)) {
                    named.push(family.clone());
                }
            }
            declared.extend(known.1.iter().cloned());
        }
        (named, declared)
    }

    /// The font families effect `name`'s code asks for that it hasn't (#107): drawn in a stand-in, so said.
    pub fn fonts_missing(&self, store: &Store, project: &str, name: &str) -> Vec<String> {
        let Ok(dir) = folder(store, project, name) else {
            return Vec::new();
        };
        let (named, declared) = self.named_fonts(&dir);
        if named.is_empty() {
            return Vec::new();
        }
        fonts::missing_of(
            &named,
            &declared,
            &own_families(),
            &self.fonts_for(store, project),
        )
    }

    /// The fonts effects `names` ask for and haven't, fetched from Google Fonts into the project's fonts (#107).
    pub async fn fetch_named_fonts(&self, store: &Store, project: &str, names: &[String]) {
        let mut wanted: Vec<String> = Vec::new();
        for name in names {
            for family in self.fonts_missing(store, project, name) {
                if !wanted.iter().any(|one| one.eq_ignore_ascii_case(&family)) {
                    wanted.push(family);
                }
            }
        }
        for family in wanted {
            if let Some(font) = self.fonts_asked.fetch_named(store, project, &family).await {
                if let Some(app) = self.app.get().and_then(Weak::upgrade) {
                    if let Err(why) = fonts::project::send(&app, project, &font).await {
                        crate::diag::warn(
                            "effects",
                            &format!("{project}: keeping {} in the cloud: {why}", font.family),
                        );
                    }
                }
                crate::diag::info(
                    "effects",
                    &format!(
                        "{project}: fetched the {} font an effect names from Google Fonts",
                        font.family
                    ),
                );
            }
        }
    }

    /// The project's effects: every folder with a page in it (or a fast effect's scene), by name.
    pub fn list(&self, store: &Store, project: &str) -> Vec<Effect> {
        let frame = store.get(project).map_or(
            Frame {
                width: 0,
                height: 0,
                fps: 0.0,
            },
            |live| Frame::of(&live.project),
        );
        let Ok(entries) = std::fs::read_dir(root(store, project)) else {
            return Vec::new();
        };
        let mut names: Vec<_> = entries
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        names.sort();
        names
            .into_iter()
            .filter_map(|name| self.read_effect(store, project, &name, frame))
            .collect()
    }

    fn read_effect(
        &self,
        store: &Store,
        project: &str,
        name: &str,
        frame: Frame,
    ) -> Option<Effect> {
        let dir = folder(store, project, name).ok()?;
        if !(dir.join(ENTRY).is_file() || dir.join(FAST_ENTRY).is_file()) {
            // The folder may still be in the process of being written.
            return None;
        }
        let files = files_in(&dir).ok()?;
        let used = self.render_inputs(store, project, &dir);
        let changed = files.iter().map(|one| one.2).max().unwrap_or(0);
        let old = self.old_key(&files, frame, &used);
        let code = self.code_from(&dir, files).ok()?;
        Some(Effect {
            changed,
            page: format!("{}{ENTRY}", self.address_of(project, name)),
            key: self.code_key(&code, frame, &used),
            old,
            name: name.to_owned(),
        })
    }

    /// Effect `name`'s version as it is here (`whole` false leaves out its own mark of what's beneath it); None when
    /// its code isn't on this computer.
    pub fn code_now(
        &self,
        store: &Store,
        project: &str,
        name: &str,
        whole: bool,
    ) -> Option<String> {
        let live = store.get(project)?;
        let dir = folder(store, project, name).ok()?;
        if !(dir.join(ENTRY).exists() || dir.join(FAST_ENTRY).exists()) {
            return None;
        }
        let code: Vec<Code> = self
            .code_in(&dir)
            .ok()?
            .into_iter()
            .filter(|file| whole || file.path != BENEATH_MARK)
            .collect();
        Some(self.code_key(
            &code,
            Frame::of(&live.project),
            &self.render_inputs(store, project, &dir),
        ))
    }

    /// Each effect on the timeline, with whether its render there is of its code now (effects.ts `needed`).
    pub fn needed(&self, store: &Store, project: &str) -> Vec<Needed> {
        self.needed_for(store, project, |_| true)
    }

    /// Keep timeline order and the media of effects whose code is only on another computer.
    pub(crate) fn needed_for(
        &self,
        store: &Store,
        project: &str,
        include: impl Fn(&str) -> bool,
    ) -> Vec<Needed> {
        let Some(live) = store.get(project) else {
            return Vec::new();
        };
        let frame = Frame::of(&live.project);
        on_timeline(&live.project)
            .into_iter()
            .filter(|name| include(name))
            .filter_map(|name| {
                let media = live
                    .project
                    .media
                    .iter()
                    .find(|one| one.effect.as_deref() == Some(name.as_str()))?
                    .clone();
                let current = self.read_effect(store, project, &name, frame);
                let fresh = match &current {
                    None => media.effect_key.is_some(),
                    Some(current) => media
                        .effect_key
                        .as_deref()
                        .is_some_and(|key| self.matches_render(project, current, key)),
                };
                Some(Needed {
                    name,
                    media,
                    current,
                    fresh,
                })
            })
            .collect()
    }

    fn matches_render(&self, project: &str, effect: &Effect, key: &str) -> bool {
        key == effect.key
            || key == effect.old
            || self.versions.same(project, &effect.name, key, &effect.key)
    }
}

/// The effects a project's timeline shows, by the clips of their media.
pub fn on_timeline(project: &Project) -> Vec<String> {
    let used: std::collections::HashSet<&str> = project
        .clips
        .iter()
        .filter_map(|clip| match &clip.content {
            ClipContent::Video { media, .. } | ClipContent::Audio { media, .. } => {
                Some(media.as_str())
            }
            _ => None,
        })
        .collect();
    let mut names: Vec<String> = Vec::new();
    for media in &project.media {
        let Some(effect) = media.effect.as_deref() else {
            continue;
        };
        if used.contains(media.id.as_str()) && !names.iter().any(|one| one == effect) {
            names.push(effect.to_owned());
        }
    }
    // Graphics that draw what's beneath them depend on the lower lanes.
    let order: HashMap<_, _> = project
        .tracks
        .iter()
        .enumerate()
        .map(|(i, track)| (track.id.as_str(), i))
        .collect();
    let graphics: HashMap<_, _> = project
        .media
        .iter()
        .filter_map(|m| m.effect.as_deref().map(|name| (m.id.as_str(), name)))
        .collect();
    let mut first = HashMap::new();
    for clip in &project.clips {
        if let Some(effect) = clip.media_id().and_then(|id| graphics.get(id)) {
            let at = order
                .get(clip.track.as_str())
                .copied()
                .unwrap_or(usize::MAX);
            let lane = first.entry(*effect).or_insert(at);
            *lane = at.min(*lane);
        }
    }
    names.sort_by_key(|name| first.get(name.as_str()).copied().unwrap_or(usize::MAX));
    names
}

/// What's said of fonts an effect asks for and hasn't: "" when it has them all.
pub fn fonts_missing_line(missing: &[String]) -> String {
    if missing.is_empty() {
        return String::new();
    }
    let one = missing.len() == 1;
    let listed = missing
        .iter()
        .map(|family| format!("\"{family}\""))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "It names {} it hasn't, {listed}: {} drawn in a stand-in. Google Fonts has no family by {} (Edit fetches one it has by itself): fetch_font the closest there by its exact name, or use one of Edit's faces.",
        if one { "a font" } else { "fonts" },
        if one { "it's" } else { "they're" },
        if one { "that name" } else { "those names" },
    )
}

/// An error's first line, and where it was thrown when that line says nothing more than its kind ("Error").
pub fn first_lines(error: &str) -> String {
    let lines: Vec<&str> = error
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let first = lines.first().copied().unwrap_or("");
    let bare = first.trim_end_matches(':');
    let kind_only = !bare.is_empty()
        && bare.ends_with("Error")
        && bare.chars().all(|char| char.is_ascii_alphabetic());
    match (kind_only, lines.get(1)) {
        (true, Some(second)) => format!("{first} {second}"),
        _ => first.to_owned(),
    }
}

/// JavaScript's `encodeURIComponent`.
pub fn encode_uri_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Percent-decoding of one path segment (an invalid escape kept as it is).
pub fn decode_segment(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        if byte == b'%' {
            let hex = bytes
                .get(at + 1..at + 3)
                .and_then(|hex| std::str::from_utf8(hex).ok())
                .and_then(|hex| u8::from_str_radix(hex, 16).ok());
            if let Some(value) = hex {
                out.push(value);
                at += 3;
                continue;
            }
        }
        out.push(byte);
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A folder of the cache's for one piece of work, gone with it.
pub struct Scratch(PathBuf);

impl Scratch {
    /// A new folder in `cache` named from `prefix`.
    pub fn new(cache: &Path, prefix: &str) -> std::io::Result<Self> {
        let mut bytes = [0_u8; 6];
        let _ = getrandom::fill(&mut bytes);
        let dir = cache.join(format!(
            "{prefix}{}-{}",
            crate::files::now_ms(),
            hex(&bytes)
        ));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Where an effect's folder says it came from in the library (effect_kept.ts `FROM`): the item's name.
pub const FROM: &str = ".from.json";

/// The library item effect folder `dir` came from, whatever the folder is called (effect_kept.ts `fromOf`).
pub fn kept_from(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join(FROM)).ok()?;
    let read: serde_json::Value = serde_json::from_str(&text).ok()?;
    read.get("name")?
        .as_str()
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

/// Effects start with the server: its app and runtime noted, existing folders watched for changes.
/// Only edits and explicit requests should start rendering.
pub fn start(app: &Arc<App>) {
    let effects = &app.effects;
    let _ = effects.app.set(Arc::downgrade(app));
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let _ = effects.runtime.set(handle);
    }
    crate::browser::chrome::prepare_shell(&app.effects.browsers);
    // A browser asked for and none free: the warm pages looks keep go first.
    let weak = Arc::downgrade(app);
    effects.browsers.slots.when_waited(move || {
        if let Some(app) = weak.upgrade() {
            app.effects.looks.close_free();
        }
    });
    // Warm pages nobody has looked through for a while close.
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        let mut every = tokio::time::interval(std::time::Duration::from_secs(15));
        loop {
            every.tick().await;
            let Some(app) = weak.upgrade() else {
                break;
            };
            if app.effects.renders.stopped() {
                break;
            }
            let _ = tokio::task::spawn_blocking(move || app.effects.looks.close_idle()).await;
        }
    });
    // Every change to a project made the new way brings its renders up to date (not the renders' own saves).
    let mut changes = app.store.events.subscribe();
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        loop {
            let event = match changes.recv().await {
                Ok(event) => event,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            };
            let Some(change) = event.change.as_ref() else {
                continue;
            };
            if change.origin == "effects" {
                continue;
            }
            let Some(app) = weak.upgrade() else {
                break;
            };
            if app.effects.renders.stopped() {
                break;
            }
            let has_effects = change
                .after
                .project
                .media
                .iter()
                .any(|media| media.effect.is_some());
            if !has_effects && !root(&app.store, &change.id).is_dir() {
                continue;
            }
            watch::watch(&app, &change.id);
            if has_effects && !app.cloud_projects.holds_here(&change.id) {
                let (app, id) = (app.clone(), change.id.clone());
                tokio::spawn(async move {
                    versions::bring(&app, &id).await;
                });
            }
            render::render_soon(&app, &change.id);
        }
    });
    // Discovering a folder is not an edit.
    let app = Arc::clone(app);
    tokio::task::spawn_blocking(move || {
        let Ok(entries) = std::fs::read_dir(app.store.home().join("media")) else {
            return;
        };
        for entry in entries.flatten() {
            let id = entry.file_name().to_string_lossy().into_owned();
            if !entry.path().join("effects").is_dir() || app.store.get(&id).is_none() {
                continue;
            }
            watch::watch(&app, &id);
        }
    });
}

/// Effects stop with the server: watchers closed, renders cancelled, kept pages closed.
pub fn stop(app: &App) {
    app.effects.watched.stop();
    app.effects.renders.stop();
    app.effects.looks.close_all();
    app.effects.browsers.stop();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// effects.test.ts pins it: a change draws every effect of every project again, on every team Mac.
    #[test]
    fn the_renderer_key_is_the_bun_servers() {
        assert_eq!(RENDERER.as_str(), "c5cddc666fd4");
        assert!(ANIMATION.starts_with("A CSS animation"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_an_effect_is_never_read_as_its_own() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let app = crate::App::open(&crate::Config::new(home.path())).unwrap();
        let store = &app.store;
        let outside = home.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join(FAST_ENTRY), "secret").unwrap();
        let own = folder(store, "p1", "title").unwrap();
        std::fs::create_dir_all(own.join("parts")).unwrap();
        std::fs::write(own.join(FAST_ENTRY), "scene").unwrap();
        assert_eq!(fast_scene(&own).unwrap(), "scene");

        // The scene a link, and a whole effect a link.
        let linked = folder(store, "p1", "linked").unwrap();
        std::fs::create_dir_all(&linked).unwrap();
        symlink(outside.join(FAST_ENTRY), linked.join(FAST_ENTRY)).unwrap();
        assert!(fast_scene(&linked).is_err());
        symlink(&outside, root(store, "p1").join("whole")).unwrap();
        assert!(folder(store, "p1", "whole")
            .unwrap_err()
            .contains("is a link"));

        assert!(app
            .effects
            .read_effect(
                store,
                "p1",
                "whole",
                Frame {
                    width: 320,
                    height: 180,
                    fps: 30.
                }
            )
            .is_none());
        assert!(!app
            .effects
            .list(store, "p1")
            .iter()
            .any(|one| one.name == "whole"));

        // Links out go before an agent's turn; the rest, and what they led to, stay.
        symlink(outside.join("gone"), own.join("parts/dangling")).unwrap();
        symlink(own.join(FAST_ENTRY), own.join("parts/inside")).unwrap();
        drop_links_out(&root(store, "p1").canonicalize().unwrap());
        assert!(!linked.join(FAST_ENTRY).exists());
        assert!(std::fs::symlink_metadata(own.join("parts/dangling")).is_err());
        assert!(std::fs::symlink_metadata(root(store, "p1").join("whole")).is_err());
        assert!(own.join("parts/inside").exists());
        assert_eq!(
            std::fs::read_to_string(outside.join(FAST_ENTRY)).unwrap(),
            "secret"
        );
    }

    #[test]
    fn names_and_first_lines() {
        assert!(valid_name("lower-third-2"));
        assert!(!valid_name("Lower"));
        assert!(!valid_name("-x"));
        assert!(!valid_name(&"a".repeat(41)));
        assert_eq!(
            first_lines("TypeError:\n at seek (scene.html:3)"),
            "TypeError: at seek (scene.html:3)"
        );
        assert_eq!(first_lines("boom\nmore"), "boom");
        assert_eq!(encode_uri_component("p1-2 x/é"), "p1-2%20x%2F%C3%A9");
        assert_eq!(decode_segment("a%20b%2Fc%zz"), "a b/c%zz");
    }

    #[test]
    fn frames_say_their_rate_as_javascript_does() {
        let frame = Frame {
            width: 1920,
            height: 1080,
            fps: 30.0 * 1000.0 / 1001.0,
        };
        assert_eq!(frame.key_text(), "1920x1080@29.97002997002997");
        let whole = Frame { fps: 30.0, ..frame };
        assert_eq!(whole.key_text(), "1920x1080@30");
    }
}
