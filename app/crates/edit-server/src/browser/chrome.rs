//! A headless Chrome Edit drives over the DevTools protocol (chrome_devtools.ts): started on a profile of its own, one
//! page, commands sent and answered by id. DevTools goes over Chrome's own pipe (fd 3 to it, fd 4 from it, each
//! message ended by a NUL), never a port: Edit listens on one port and nothing else.
//!
//! Which Chrome: on a Mac, Edit's own copy of Google's headless shell (Chrome for Testing's headless-only build: a bare
//! program, never in the Dock, starting in a third of the time), fetched once into `<home>/bin/chrome-headless-shell/
//! <version>` in the background, checked against the size and MD5 Google's storage gives for it and by its own
//! signature, and brought up to the newest stable once a day; until it's there, Google Chrome. Linux keeps Google
//! Chrome (Ubuntu's AppArmor allows only Chrome's own sandbox).
//!
//! Every Chrome is blocking work here: its pipe is read on a thread of its own and each command waits on its answer
//! with a time limit, so whoever drives a page does it from the blocking pool, never the async workers. A render's
//! frames are shot and written by that same thread (`capture`), so no relay process is needed as Bun's was.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use serde_json::{json, Value};

use super::slots::Lease;
use super::{Browsers, Opening};
use crate::process::{Group, HeavyKind};

/// Chrome's own builds on this machine, the first there wins (never Ubuntu's chromium-browser snap).
const CHROMES: &[&str] = &[
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    "/opt/google/chrome/chrome",
    "/usr/bin/google-chrome-stable",
    "/usr/bin/google-chrome",
    "/usr/bin/chromium",
    "/usr/bin/microsoft-edge",
];

/// Chrome for Testing's newest builds, by channel.
const SHELL_INDEX: &str =
    "https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json";
/// How often the copy is checked against Chrome's newest stable release.
const SHELL_FRESH_MS: u64 = 24 * 3600 * 1000;
/// How long Chrome has to answer its first commands before it's taken as not started.
const FIRST_ANSWER: Duration = Duration::from_secs(15);
/// The fonts Google Chrome on a Mac gives CSS's generic families: the shell has no settings of its own.
const CHROME_FONTS: &str = r#"{"standard":"Times","fixed":"Menlo","serif":"Times","sansSerif":"Helvetica","cursive":"Apple Chancery","fantasy":"Papyrus"}"#;

// Chrome can round an exact frame boundary down at 30 fps. Use the same seek as edit-webkit-linux.js,
// before an effect loads, outside the runtime hashed into its render key.
const EFFECT_SEEK_SHIM: &str = r#"
(() => {
  const time = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, "currentTime");
  Object.defineProperty(HTMLMediaElement.prototype, "currentTime", {
    ...time,
    set(value) {
      time.set.call(this, Number(value) + 0.0001);
    },
  });
})();
"#;

fn shell_platform() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "mac-arm64"
    } else {
        "mac-x64"
    }
}

fn shell_root(home: &Path) -> PathBuf {
    home.join("bin").join("chrome-headless-shell")
}

fn shell_binary(dir: &Path) -> PathBuf {
    dir.join(format!("chrome-headless-shell-{}", shell_platform()))
        .join("chrome-headless-shell")
}

/// Whether `binary` is the headless shell (no `--headless` switch).
pub fn is_shell(binary: &Path) -> bool {
    binary.ends_with("chrome-headless-shell")
}

fn version_parts(version: &str) -> Vec<u64> {
    version
        .split('.')
        .map(|part| part.parse().unwrap_or(0))
        .collect()
}

fn is_version(name: &str) -> bool {
    let parts: Vec<&str> = name.split('.').collect();
    parts.len() >= 2
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

/// The newest shell unpacked under `root`.
fn installed_shell(root: &Path) -> Option<PathBuf> {
    let mut names: Vec<String> = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| is_version(name))
        .collect();
    names.sort_by_key(|name| std::cmp::Reverse(version_parts(name)));
    names
        .iter()
        .map(|name| shell_binary(&root.join(name)))
        .find(|binary| binary.exists())
}

/// Finds Edit's shell and, in the background, fetches Chrome's newest stable one when there's none yet or the copy
/// wasn't checked today (macOS; the server's start). Nothing waits on it.
pub fn prepare_shell(browsers: &Arc<Browsers>) {
    if !cfg!(target_os = "macos") {
        return;
    }
    let root = shell_root(&browsers.home);
    *browsers.shell.lock() = installed_shell(&root);
    let checked = std::fs::metadata(root.join("checked"))
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |at| u64::try_from(at.as_millis()).unwrap_or(0));
    if browsers.shell.lock().is_some()
        && crate::files::now_ms().saturating_sub(checked) < SHELL_FRESH_MS
    {
        return;
    }
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let browsers = Arc::clone(browsers);
    handle.spawn(async move {
        if let Err(error) = fetch_newest_shell(&browsers, &root).await {
            crate::diag::warn(
                "chrome",
                &format!("fetching Chrome's headless shell: {error}"),
            );
        }
    });
}

async fn fetch_newest_shell(browsers: &Browsers, root: &Path) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30 * 60))
        .build()
        .map_err(|error| error.to_string())?;
    let index: Value = client
        .get(SHELL_INDEX)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|error| error.to_string())?
        .bytes()
        .await
        .map_err(|error| error.to_string())
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|error| error.to_string()))?;
    let stable = index
        .pointer("/channels/Stable")
        .cloned()
        .unwrap_or(Value::Null);
    let version = stable
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let url = stable
        .pointer("/downloads/chrome-headless-shell")
        .and_then(Value::as_array)
        .and_then(|all| {
            all.iter()
                .find(|one| one.get("platform").and_then(Value::as_str) == Some(shell_platform()))
        })
        .and_then(|one| one.get("url"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let Some(url) = url.filter(|_| is_version(&version)) else {
        return Err(format!(
            "Chrome for Testing names no stable headless shell for {}",
            shell_platform()
        ));
    };
    std::fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let dir = root.join(&version);
    if !shell_binary(&dir).exists() {
        unpack_shell(&client, &url, root, &dir).await?;
        crate::diag::info(
            "chrome",
            &format!("Chrome's headless shell {version} is the Chrome effects, thumbnails and pages are drawn in"),
        );
    }
    *browsers.shell.lock() = Some(shell_binary(&dir));
    let _ = std::fs::write(root.join("checked"), &version);
    remove_old_shells(root, &version).await;
    Ok(())
}

/// Google Storage can send CRC32C and MD5 in separate fields or in one comma-separated field.
fn shell_md5(headers: &reqwest::header::HeaderMap) -> Option<&str> {
    headers
        .get_all("x-goog-hash")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .find_map(|part| {
            part.trim()
                .strip_prefix("md5=")
                .filter(|hash| !hash.is_empty())
        })
}

/// The zip at `url` downloaded, checked (its size and MD5 as Google's storage gives them, the shell's signature) and
/// unpacked into `dir`.
async fn unpack_shell(
    client: &reqwest::Client,
    url: &str,
    root: &Path,
    dir: &Path,
) -> Result<(), String> {
    use base64::Engine;
    use md5::Digest;
    let part = root.join(format!(".part-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&part);
    std::fs::create_dir_all(&part).map_err(|error| error.to_string())?;
    let result = async {
        let mut response = client
            .get(url)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            return Err(format!("{} for {url}", response.status().as_u16()));
        }
        let md5 = shell_md5(response.headers())
            .map(str::to_owned)
            .ok_or("Google's storage gave no checksum for it")?;
        let length = response.content_length();
        let zip = part.join("shell.zip");
        let mut file = std::fs::File::create(&zip).map_err(|error| error.to_string())?;
        let mut hasher = md5::Md5::new();
        let mut bytes = 0_u64;
        while let Some(chunk) = response.chunk().await.map_err(|error| error.to_string())? {
            hasher.update(&chunk);
            file.write_all(&chunk).map_err(|error| error.to_string())?;
            bytes += chunk.len() as u64;
        }
        file.flush().map_err(|error| error.to_string())?;
        if let Some(length) = length.filter(|length| *length > 0 && *length != bytes) {
            return Err(format!("the download stopped at {bytes} of {length} bytes"));
        }
        if base64::engine::general_purpose::STANDARD.encode(hasher.finalize()) != md5 {
            return Err("the download didn't match its checksum".to_owned());
        }
        let out = part.join("unpacked");
        let unzip: Vec<String> = if Path::new("/usr/bin/ditto").exists() {
            vec![
                "/usr/bin/ditto".into(),
                "-x".into(),
                "-k".into(),
                path_text(&zip),
                path_text(&out),
            ]
        } else {
            vec![
                "unzip".into(),
                "-q".into(),
                path_text(&zip),
                "-d".into(),
                path_text(&out),
            ]
        };
        let done = crate::process::run_async(unzip, Duration::from_secs(600))
            .await
            .map_err(|error| error.to_string())?;
        if !done.status.success() {
            return Err(format!("unpacking it: {}", done.stderr_text().trim()));
        }
        let binary = shell_binary(&out);
        if !binary.exists() {
            return Err("the download has no chrome-headless-shell in it".to_owned());
        }
        verify_shell(&binary).await?;
        let _ = std::fs::remove_file(&zip);
        let _ = std::fs::remove_dir_all(dir);
        std::fs::rename(&out, dir).map_err(|error| error.to_string())
    }
    .await;
    let _ = std::fs::remove_dir_all(&part);
    result
}

/// The shell's own signature checked and the shell run once (the Mac's first look at a new program, done here).
async fn verify_shell(binary: &Path) -> Result<(), String> {
    let codesign = |args: &[&str]| {
        let mut argv = vec!["/usr/bin/codesign".to_owned()];
        argv.extend(args.iter().map(|arg| (*arg).to_owned()));
        argv.push(path_text(binary));
        crate::process::run_async(argv, Duration::from_secs(30))
    };
    let checked = codesign(&["--verify", "--strict"])
        .await
        .map_err(|error| error.to_string())?;
    if !checked.status.success() {
        return Err(format!(
            "its signature didn't verify ({})",
            checked.stderr_text().trim()
        ));
    }
    let said = codesign(&["-dv"])
        .await
        .map_err(|error| error.to_string())?;
    if !said.stderr_text().contains("Identifier=headless_shell") {
        return Err("it isn't Chrome's headless shell".to_owned());
    }
    let ran = crate::process::run_async(
        vec![path_text(binary), "--version".into()],
        Duration::from_secs(60),
    )
    .await
    .map_err(|error| error.to_string())?;
    if ran.stdout_text().contains("Chrome") {
        Ok(())
    } else {
        Err(format!("it didn't run ({:?})", ran.status.code()))
    }
}

/// Versions older than `kept` no Chrome runs from any more.
async fn remove_old_shells(root: &Path, kept: &str) {
    let Ok(listed) = crate::process::run_async(
        vec!["ps".into(), "-axo".into(), "command=".into()],
        Duration::from_secs(10),
    )
    .await
    else {
        return;
    };
    let running = listed.stdout_text();
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let dir = entry.path();
        if name == kept
            || name == "checked"
            || name.starts_with(".part-")
            || running.contains(&format!("{}/", dir.display()))
        {
            continue;
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The Chrome Edit runs headless: Edit's shell where it has one (macOS), else Google Chrome (or Chromium, or Edge).
pub fn headless_binary(browsers: &Browsers) -> Option<PathBuf> {
    if let Some(chosen) = browsers.chrome_override.lock().clone() {
        return chosen;
    }
    if let Some(shell) = browsers.shell.lock().clone().filter(|shell| shell.exists()) {
        return Some(shell);
    }
    CHROMES
        .iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
}

/// Whether this machine is Linux under WSL (the card reached through `/dev/dxg`).
fn wsl() -> bool {
    cfg!(target_os = "linux") && Path::new("/dev/dxg").exists()
}

/// The switches that make Chrome draw on the graphics card: Metal on a Mac, Vulkan on Linux, OpenGL under WSL.
fn gpu_switches(browsers: &Browsers) -> Vec<String> {
    angle(std::env::consts::OS, wsl(), *browsers.vulkan.lock())
}

fn angle(os: &str, wsl: bool, vulkan: Option<bool>) -> Vec<String> {
    let backend = match os {
        "macos" => "metal",
        "linux" if wsl => "gl-egl",
        "linux" if vulkan.unwrap_or(true) => "vulkan",
        _ => return Vec::new(),
    };
    vec![format!("--use-angle={backend}")]
}

/// The switch that has Chrome draw WebGL on the CPU when it isn't on the card (its slots all taken by an export, or no
/// Vulkan): Chrome stopped falling back to that by itself, and every map then failed with "WebGL didn't start".
/// Only Edit's own effect pages are opened in it.
fn software(os: &str) -> Vec<String> {
    if os == "macos" {
        return Vec::new();
    }
    vec!["--enable-unsafe-swiftshader".to_owned()]
}

/// Linux outside WSL: whether headless Chrome draws WebGL on Vulkan here, asked once before a Chrome on the card
/// starts; where it can't, Chrome draws on the CPU (SwiftShader), slower but drawn.
fn gpu_checked(browsers: &Browsers, binary: &Path) {
    if !cfg!(target_os = "linux") || wsl() {
        return;
    }
    let mut known = browsers.vulkan.lock();
    if known.is_some() {
        return;
    }
    let vulkan = webgl_draws(binary, &["--use-angle=vulkan"]).unwrap_or(true);
    if !vulkan {
        crate::diag::warn(
            "chrome",
            "headless Chrome has no WebGL on Vulkan here: effects and maps draw on the CPU",
        );
    }
    *known = Some(vulkan);
}

/// Whether a WebGL page draws in headless Chrome started with `switches`; None when it can't be told in 20 s.
fn webgl_draws(binary: &Path, switches: &[&str]) -> Option<bool> {
    let profile = temp_profile("edit-gl-check-").ok()?;
    let page = "<script>const c=document.createElement('canvas');document.title=(c.getContext('webgl2')||c.getContext('webgl'))?'GL:yes':'GL:no'</script>";
    let mut argv = vec![path_text(binary)];
    if !is_shell(binary) {
        argv.push("--headless=new".into());
    }
    argv.extend(switches.iter().map(|one| (*one).to_owned()));
    argv.push("--no-first-run".into());
    argv.push(format!("--user-data-dir={}", profile.display()));
    argv.push("--dump-dom".into());
    argv.push(format!(
        "data:text/html,{}",
        crate::effects::encode_uri_component(page)
    ));
    let said = crate::process::run(&argv, Duration::from_secs(20))
        .ok()
        .map(|done| done.stdout_text());
    let _ = std::fs::remove_dir_all(&profile);
    gl_answer(&said?)
}

fn gl_answer(said: &str) -> Option<bool> {
    if said.contains("<title>GL:yes</title>") {
        Some(true)
    } else if said.contains("<title>GL:no</title>") {
        Some(false)
    } else {
        None
    }
}

/// A new profile folder under the temp folder, its name starting with `prefix`.
fn temp_profile(prefix: &str) -> std::io::Result<PathBuf> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "{prefix}{}-{}-{}",
        std::process::id(),
        crate::files::now_ms(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Chromes an earlier Edit left running on `profile` (a crash, an update's exec): whatever has nobody left to answer
/// to is closed, its profile gone, and so is every profile of the prefix no Chrome uses, ten minutes old or more.
/// Once a prefix.
fn sweep_orphans(browsers: &Browsers, profile: &str) {
    if !browsers.swept.lock().insert(profile.to_owned()) {
        return;
    }
    let prefix = std::env::temp_dir().join(profile);
    let list = |format: &str| {
        crate::process::output_of(&["ps", "-axo", format], Duration::from_secs(10))
            .unwrap_or_default()
    };
    for line in list("pid=,ppid=,command=").lines() {
        let mut words = line.split_whitespace();
        let (Some(pid), Some(ppid)) = (words.next(), words.next()) else {
            continue;
        };
        let command: Vec<&str> = words.collect();
        let command = command.join(" ");
        if ppid != "1" || !command.contains(&format!("--user-data-dir={}", prefix.display())) {
            continue;
        }
        if let Ok(pid) = pid.parse::<libc::pid_t>() {
            // SAFETY: kill only sends a signal to the orphaned Chrome named by ps.
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
        }
        if let Some(dir) = command
            .split_whitespace()
            .find_map(|word| word.strip_prefix("--user-data-dir="))
        {
            let _ = std::fs::remove_dir_all(dir);
        }
        crate::diag::info(
            "chrome",
            &format!("closed a Chrome an earlier Edit left running (pid {pid}, {profile})"),
        );
    }
    let now = list("command=");
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(profile) {
            continue;
        }
        let dir = entry.path();
        if now.contains(&format!("--user-data-dir={}", dir.display())) {
            continue;
        }
        let old = std::fs::metadata(&dir)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|age| age >= Duration::from_secs(600));
        if old {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

type Pending = Arc<Mutex<HashMap<u64, mpsc::Sender<Value>>>>;

/// A page's loads as Chrome tells them: a count, and a wait for the next.
#[derive(Default)]
pub struct Loads {
    count: Mutex<u64>,
    landed: Condvar,
}

impl Loads {
    pub fn count(&self) -> u64 {
        *self.count.lock()
    }

    pub fn landed(&self) {
        *self.count.lock() += 1;
        self.landed.notify_all();
    }

    /// Waits until there have been more than `seen` loads, until `deadline`.
    pub fn wait_past(&self, seen: u64, deadline: Instant) -> bool {
        let mut count = self.count.lock();
        while *count <= seen {
            if self.landed.wait_until(&mut count, deadline).timed_out() {
                return *count > seen;
            }
        }
        true
    }
}

/// One Chrome and its page.
pub struct ChromePage {
    what: String,
    writer: Mutex<Option<std::fs::File>>,
    pending: Pending,
    next: AtomicU64,
    session: Mutex<Option<String>>,
    gone: Arc<AtomicBool>,
    pub loads: Arc<Loads>,
    group: Mutex<Option<Group>>,
    profile: PathBuf,
    /// The machine's budget and the card's slot, given back as Chrome ends.
    pub(super) held: Arc<Mutex<Option<super::Held>>>,
}

/// A Chrome with one blank page, ready for commands (blocking).
pub fn open(
    browsers: &Arc<Browsers>,
    opening: &Opening,
    lease: Lease,
    card: Option<edit_engine::gpu::Slot>,
) -> Result<ChromePage, String> {
    sweep_orphans(browsers, opening.profile);
    let Some(binary) = headless_binary(browsers) else {
        return Err(format!("{} needs Google Chrome installed.", opening.what));
    };
    // On the card with a slot of the machine's (a Mac's is always free), given back when Chrome ends; none (the card
    // full or not responding) draws on the CPU.
    let (gpu, card) = if !opening.gpu || !browsers.gpu_allowed() {
        (false, None)
    } else if cfg!(target_os = "macos") {
        (true, None)
    } else {
        match card.or_else(|| edit_engine::gpu::take(&format!("Chrome: {}", opening.what))) {
            Some(slot) => (true, Some(slot)),
            None => (false, None),
        }
    };
    if gpu {
        gpu_checked(browsers, &binary);
    }
    let profile =
        temp_profile(opening.profile).map_err(|error| format!("{}: {error}", opening.what))?;
    let mut argv = vec![path_text(&binary)];
    if !is_shell(&binary) {
        argv.push("--headless=new".into());
    }
    let backend = if gpu {
        gpu_switches(browsers)
    } else {
        Vec::new()
    };
    argv.extend(if backend.is_empty() {
        software(std::env::consts::OS)
    } else {
        backend
    });
    argv.extend(
        [
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            // Chrome's own extensions (its web store, its PDF viewer…) each keep a process open: 45 MB a Chrome.
            "--disable-component-extensions-with-background-pages",
            "--mute-audio",
            "--hide-scrollbars",
            "--force-color-profile=srgb",
        ]
        .map(str::to_owned),
    );
    // Room for the page at full size: a headless window loses some height to the browser's own frame.
    argv.push(format!(
        "--window-size={},{}",
        opening.width + 64,
        opening.height + 200
    ));
    argv.push("--remote-debugging-pipe".into());
    argv.push(format!("--user-data-dir={}", profile.display()));
    argv.push("about:blank".into());
    let argv = crate::process::heavy_command(&argv, HeavyKind::Chrome);
    let started = spawn_piped(&argv, gpu && wsl());
    let (group, to_chrome, from_chrome) = match started {
        Ok(started) => started,
        Err(error) => {
            let _ = std::fs::remove_dir_all(&profile);
            return Err(format!("{}: Chrome didn't start ({error}).", opening.what));
        }
    };
    let page = ChromePage {
        what: opening.what.clone(),
        writer: Mutex::new(Some(to_chrome)),
        pending: Arc::new(Mutex::new(HashMap::new())),
        next: AtomicU64::new(0),
        session: Mutex::new(None),
        gone: Arc::new(AtomicBool::new(false)),
        loads: Arc::new(Loads::default()),
        group: Mutex::new(Some(group)),
        profile,
        held: Arc::new(Mutex::new(Some((lease, card)))),
    };
    page.read_from(from_chrome);
    let ready = page.first_page().and_then(|()| {
        page.call("Page.enable", json!({}), FIRST_ANSWER)?;
        if opening.profile.starts_with(crate::effects::look::PROFILE) {
            page.call(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": EFFECT_SEEK_SHIM }),
                FIRST_ANSWER,
            )?;
        }
        if is_shell(&binary) && cfg!(target_os = "macos") {
            let fonts: Value = serde_json::from_str(CHROME_FONTS).unwrap_or(Value::Null);
            page.call("Page.setFontFamilies", json!({ "fontFamilies": fonts }), FIRST_ANSWER)?;
        }
        page.call(
            "Emulation.setDeviceMetricsOverride",
            json!({ "width": opening.width, "height": opening.height, "deviceScaleFactor": 1, "mobile": false }),
            FIRST_ANSWER,
        )?;
        Ok(())
    });
    if let Err(error) = ready {
        // A Chrome that never got as far as its page goes, with its profile: none is left running.
        page.close();
        return Err(error);
    }
    Ok(page)
}

/// Starts `argv` with a DevTools pipe on fds 3 (to it) and 4 (from it): its group, and this side's two ends.
fn spawn_piped(
    argv: &[String],
    wsl_gl: bool,
) -> std::io::Result<(Group, std::fs::File, std::fs::File)> {
    use std::os::fd::{AsRawFd, OwnedFd};
    let (their_input, our_output) = std::io::pipe()?;
    let (our_input, their_output) = std::io::pipe()?;
    let mut command: Command = Group::command(argv)?;
    command.stdout(Stdio::null()).stderr(Stdio::null());
    if wsl_gl && std::env::var_os("GALLIUM_DRIVER").is_none() {
        command.env("GALLIUM_DRIVER", "d3d12");
    }
    let input_fd = their_input.as_raw_fd();
    let output_fd = their_output.as_raw_fd();
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: only dup/dup2/fcntl run between fork and exec, all async-signal-safe; the ends are moved above any
        // fd they could collide with first, so dup2 onto 3 and 4 always clears their close-on-exec.
        unsafe {
            command.pre_exec(move || {
                let input = libc::fcntl(input_fd, libc::F_DUPFD, 10);
                let output = libc::fcntl(output_fd, libc::F_DUPFD, 10);
                if input < 0 || output < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::dup2(input, 3) < 0 || libc::dup2(output, 4) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let group = Group::spawn(command)?;
    // Chrome has its own copies now.
    drop(their_input);
    drop(their_output);
    let to_chrome = std::fs::File::from(OwnedFd::from(our_output));
    let from_chrome = std::fs::File::from(OwnedFd::from(our_input));
    Ok((group, to_chrome, from_chrome))
}

impl ChromePage {
    /// Reads Chrome's messages on a thread of its own: answers to whoever asked, the page's loads counted.
    fn read_from(&self, from_chrome: std::fs::File) {
        let pending = Arc::clone(&self.pending);
        let gone = Arc::clone(&self.gone);
        let loads = Arc::clone(&self.loads);
        let held = Arc::clone(&self.held);
        let what = self.what.clone();
        let spawned = std::thread::Builder::new()
            .name("edit-chrome-pipe".into())
            .spawn(move || {
                let mut reader = BufReader::with_capacity(1 << 20, from_chrome);
                let mut message = Vec::new();
                loop {
                    message.clear();
                    match reader.read_until(0, &mut message) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                    if message.last() == Some(&0) {
                        message.pop();
                    }
                    let Ok(parsed) = serde_json::from_slice::<Value>(&message) else {
                        continue;
                    };
                    match parsed.get("id").and_then(Value::as_u64) {
                        Some(id) => {
                            if let Some(asker) = pending.lock().remove(&id) {
                                let _ = asker.send(parsed);
                            }
                        }
                        None => {
                            if parsed.get("method").and_then(Value::as_str)
                                == Some("Page.loadEventFired")
                            {
                                loads.landed();
                            }
                        }
                    }
                }
                gone.store(true, Ordering::Release);
                pending.lock().clear();
                // Chrome's gone (or its pipe): its lease and card slot go back.
                held.lock().take();
                let _ = what;
            });
        if spawned.is_err() {
            self.gone.store(true, Ordering::Release);
        }
    }

    fn send(
        &self,
        method: &str,
        params: Value,
        session: Option<&str>,
        wait: Duration,
    ) -> Result<Value, String> {
        if self.closed() {
            return Err("Chrome closed".to_owned());
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (answer, answered) = mpsc::channel();
        self.pending.lock().insert(id, answer);
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let (Some(session), Some(object)) = (session, message.as_object_mut()) {
            object.insert("sessionId".into(), Value::String(session.to_owned()));
        }
        let mut bytes = message.to_string().into_bytes();
        bytes.push(0);
        let wrote = match self.writer.lock().as_mut() {
            Some(writer) => writer.write_all(&bytes).and_then(|()| writer.flush()),
            None => Err(std::io::Error::other("closed")),
        };
        if let Err(error) = wrote {
            self.pending.lock().remove(&id);
            return Err(format!("Chrome {method}: {error}"));
        }
        let answer = match answered.recv_timeout(wait) {
            Ok(answer) => answer,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.pending.lock().remove(&id);
                return Err(format!("Chrome {method} timed out"));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err("Chrome closed".to_owned()),
        };
        if let Some(error) = answer.get("error") {
            return Err(error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Chrome refused")
                .to_owned());
        }
        Ok(answer.get("result").cloned().unwrap_or_else(|| json!({})))
    }

    /// The page Chrome opened with, attached as a flat session; Chrome that never answers in 15 s didn't start.
    fn first_page(&self) -> Result<(), String> {
        let until = Instant::now() + FIRST_ANSWER;
        loop {
            let listed = self
                .send("Target.getTargets", json!({}), None, FIRST_ANSWER)
                .map_err(|error| format!("{}: Chrome didn't start ({error}).", self.what))?;
            let target = listed
                .get("targetInfos")
                .and_then(Value::as_array)
                .and_then(|all| {
                    all.iter()
                        .find(|one| one.get("type").and_then(Value::as_str) == Some("page"))
                })
                .and_then(|one| one.get("targetId"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            if let Some(target) = target {
                let attached = self
                    .send(
                        "Target.attachToTarget",
                        json!({ "targetId": target, "flatten": true }),
                        None,
                        FIRST_ANSWER,
                    )
                    .map_err(|error| format!("{}: Chrome didn't start ({error}).", self.what))?;
                let session = attached
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                *self.session.lock() = Some(session);
                return Ok(());
            }
            if Instant::now() >= until {
                return Err(format!("{}: Chrome has no page.", self.what));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// One DevTools command to the page and its answer.
    pub fn call(&self, method: &str, params: Value, wait: Duration) -> Result<Value, String> {
        let session = self.session.lock().clone();
        self.send(method, params, session.as_deref(), wait)
    }

    /// A JavaScript expression's value in the page, its promise waited for; what the page threw is the error.
    pub fn evaluate(&self, expression: &str, wait: Duration) -> Result<Value, String> {
        let answer = self.call(
            "Runtime.evaluate",
            json!({ "expression": expression, "awaitPromise": true, "returnByValue": true }),
            wait,
        )?;
        if let Some(thrown) = answer.get("exceptionDetails") {
            let described = thrown
                .pointer("/exception/description")
                .and_then(Value::as_str);
            let value = thrown
                .pointer("/exception/value")
                .filter(|value| !value.is_null());
            let text = thrown.get("text").and_then(Value::as_str);
            return Err(described
                .map(str::to_owned)
                .or_else(|| value.map(Value::to_string))
                .or_else(|| text.map(str::to_owned))
                .unwrap_or_else(|| "the page threw".to_owned()));
        }
        Ok(answer
            .pointer("/result/value")
            .cloned()
            .unwrap_or(Value::Null))
    }

    pub fn closed(&self) -> bool {
        self.gone.load(Ordering::Acquire)
    }

    /// Chrome stopped and its profile removed once it has gone.
    pub fn close(&self) {
        self.gone.store(true, Ordering::Release);
        self.writer.lock().take();
        self.pending.lock().clear();
        if let Some(mut group) = self.group.lock().take() {
            group.kill();
        }
        self.held.lock().take();
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

impl Drop for ChromePage {
    fn drop(&mut self) {
        self.close();
    }
}

#[test]
fn shell_md5_handles_repeated_and_combined_storage_headers() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.append("x-goog-hash", "crc32c=E4c/TQ==".parse().unwrap());
    assert_eq!(shell_md5(&headers), None);
    headers.append(
        "x-goog-hash",
        "md5=kgDu/RNAJ2Obo3csETrrBQ==".parse().unwrap(),
    );
    assert_eq!(shell_md5(&headers), Some("kgDu/RNAJ2Obo3csETrrBQ=="));
    headers.insert("x-goog-hash", "crc32c=abcd, md5=abc=".parse().unwrap());
    assert_eq!(shell_md5(&headers), Some("abc="));
}

#[test]
fn webgl_probe_uses_the_title_and_selects_the_machines_backend() {
    let page = "<title>GL:yes</title><script>document.title=draws?'GL:yes':'GL:no'</script>";
    assert_eq!(gl_answer(page), Some(true));
    assert_eq!(gl_answer("<title>GL:no</title>"), Some(false));
    assert_eq!(gl_answer("<script>'GL:no'</script>"), None);
    assert_eq!(angle("linux", false, None), ["--use-angle=vulkan"]);
    assert!(angle("linux", false, Some(false)).is_empty());
    assert_eq!(angle("linux", true, Some(false)), ["--use-angle=gl-egl"]);
    assert_eq!(angle("macos", false, None), ["--use-angle=metal"]);
    // Off the card, WebGL is drawn on the CPU only when it's asked for.
    assert_eq!(software("linux"), ["--enable-unsafe-swiftshader"]);
    assert!(software("macos").is_empty());
}

#[test]
fn newest_installed_shell_must_have_a_real_binary() {
    let root = tempfile::tempdir().unwrap();
    for version in ["9.1", "10.1", "16.0", "checked"] {
        let binary = shell_binary(&root.path().join(version));
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        if version != "16.0" {
            std::fs::write(binary, b"shell").unwrap();
        }
    }
    let expected = shell_binary(&root.path().join("10.1"));
    assert!(is_shell(&expected));
    assert!(!is_shell(Path::new("/usr/bin/chrome")));
    assert_eq!(installed_shell(root.path()), Some(expected));
}
