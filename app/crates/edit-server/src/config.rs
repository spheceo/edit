//! Where the server keeps its data and how it's reached: the home
//! (`~/.edit` for releases, `~/.edit-dev` for `just dev`, never mixed), the
//! port, the host names it answers to, and the home's API token that Edit's
//! own page and `edit` command carry (apps/server/src/last_run.ts,
//! http/host.ts `allowedHosts`).

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::files::{now_ms, user_home, write_atomic};

/// This build as people see it: `nightly-12`, `v1.2.3`, or the crate's version in a dev build.
pub const BUILD: &str = match option_env!("EDIT_BUILD") {
    Some(build) => build,
    None => concat!("v", env!("CARGO_PKG_VERSION")),
};

/// The port Edit answers on unless told otherwise.
pub const DEFAULT_PORT: u16 = 7700;

/// How a server is started.
#[derive(Clone, Debug)]
pub struct Config {
    /// The data folder.
    pub home: PathBuf,
    /// 0 picks a free port (tests).
    pub port: u16,
    /// The address to listen on and a host name to answer to; loopback when none.
    pub host: Option<String>,
    /// The web UI's built files; the checkout's `apps/web/dist` when none.
    pub web: Option<PathBuf>,
    /// Whether internal `/api/*` routes want the home's token (`checkApiAccess`). On for a real server.
    pub token: bool,
}

impl Config {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self {
            home: home.into(),
            port: DEFAULT_PORT,
            host: None,
            web: None,
            token: true,
        }
    }

    /// The web UI's folder.
    pub fn web_dir(&self) -> PathBuf {
        self.web
            .clone()
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/web/dist"))
    }
}

/// The installed app's data folder: `EDIT_HOME` when set, else `~/.edit`.
pub fn default_home() -> PathBuf {
    match std::env::var_os("EDIT_HOME") {
        Some(home) if !home.is_empty() => PathBuf::from(home),
        _ => user_home().join(".edit"),
    }
}

/// The development data folder (`just dev`, trials, agents): never the installed app's.
pub fn dev_home() -> PathBuf {
    user_home().join(".edit-dev")
}

/// The home's secret token for Edit's own page and `edit` command (`<home>/.api-token`), made once.
pub fn api_token(home: &Path) -> String {
    let path = home.join(".api-token");
    if let Ok(text) = std::fs::read_to_string(&path) {
        let token = text.trim();
        if (32..=128).contains(&token.len())
            && token
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return token.to_owned();
        }
    }
    let mut bytes = [0_u8; 24];
    if getrandom::fill(&mut bytes).is_err() {
        // No randomness from the system: a token from the time and process, for this run only.
        let seed = format!("{}:{}", now_ms(), std::process::id());
        bytes
            .iter_mut()
            .zip(seed.bytes().cycle())
            .for_each(|(byte, from)| *byte = from);
    }
    let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let _ = std::fs::create_dir_all(home);
    if write_atomic(&path, format!("{token}\n").as_bytes()).is_ok() {
        restrict(&path);
    }
    token
}

/// Notes this run as running (`<home>/logs/running.json`): its pid, port and
/// token, which the `edit` command reads to reach it.
pub fn mark_running(home: &Path, port: u16, token: &str) {
    let dir = home.join("logs");
    let path = dir.join("running.json");
    let mark = json!({ "pid": std::process::id(), "started": now_ms(), "build": BUILD, "port": port, "token": token });
    let written = std::fs::create_dir_all(&dir)
        .and_then(|()| write_atomic(&path, mark.to_string().as_bytes()));
    match written {
        Ok(()) => restrict(&path),
        Err(error) => crate::diag::warn(
            "edit",
            &format!("couldn't mark this run as running: {error}"),
        ),
    }
}

/// This run quit: not a stop to report next time.
pub fn mark_quit(home: &Path) {
    let _ = std::fs::remove_file(home.join("logs").join("running.json"));
}

#[cfg(unix)]
fn restrict(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict(_path: &Path) {}

/// This machine's short host name, lowercase (`hostname -s`).
pub fn machine_name() -> Option<String> {
    #[cfg(unix)]
    {
        let mut buffer = [0_u8; 256];
        // SAFETY: gethostname writes at most `len` bytes into the buffer we own.
        let status = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
        if status != 0 {
            return None;
        }
        let end = buffer
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(buffer.len());
        let name = String::from_utf8_lossy(buffer.get(..end)?).into_owned();
        let short = name.split('.').next()?.trim().to_lowercase();
        (!short.is_empty()).then_some(short)
    }
    #[cfg(not(unix))]
    {
        std::env::var("COMPUTERNAME")
            .ok()
            .map(|name| name.to_lowercase())
    }
}

/// The host names this server answers to (http/host.ts `allowedHosts`):
/// localhost, the machine's name when it listens beyond loopback, the host
/// it was told to bind, and `EDIT_HOSTS` (comma-separated).
pub fn allowed_hosts(host: Option<&str>, machine: Option<&str>) -> Vec<String> {
    let mut allowed: Vec<String> = ["localhost", "127.0.0.1", "::1"]
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    let off_loopback = host.is_some_and(|host| {
        !["localhost", "127.0.0.1", "::1"].contains(&host.to_lowercase().as_str())
    });
    if let (true, Some(machine)) = (off_loopback, machine) {
        allowed.push(machine.to_owned());
    }
    if let Some(host) = host {
        allowed.push(host.to_lowercase());
    }
    if let Ok(listed) = std::env::var("EDIT_HOSTS") {
        allowed.extend(
            listed
                .split(',')
                .map(|entry| entry.trim().to_lowercase())
                .filter(|entry| !entry.is_empty()),
        );
    }
    allowed
}

/// FFmpeg as Edit runs it: `edit-ffmpeg` beside this binary (a release), else the one on PATH.
pub fn tool(name: &str) -> std::ffi::OsString {
    let shipped = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(format!("edit-{name}"))));
    match shipped {
        Some(path) if path.is_file() => path.into_os_string(),
        _ => name.into(),
    }
}

/// Holds `<home>/server.lock` for the life of the process; false when another process holds it.
pub fn hold_lock(home: &Path) -> Option<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home.join("server.lock"))
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}
