//! Where the server keeps its data and how it's reached: the home
//! (`~/.edit` for releases, `~/.edit-dev` for `just dev`, never mixed), the
//! port, the host names it answers to, and the home's API token that Edit's
//! own page and `edit` command carry (apps/server/src/last_run.ts,
//! http/host.ts `allowedHosts`).

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::files::{now_ms, user_home, write_atomic};

/// This build as people see it: `nightly-12`, `v1.2.3`, or the crate's version in a dev build.
pub fn current_build() -> &'static str {
    crate::package::build().unwrap_or(match option_env!("EDIT_BUILD") {
        Some(build) => build,
        None => concat!("v", env!("CARGO_PKG_VERSION")),
    })
}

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
    /// Headless in a terminal (`edit serve`): signing in is a code printed on stderr (accounts.rs).
    pub sign_in_on_terminal: bool,
}

impl Config {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self {
            home: home.into(),
            port: DEFAULT_PORT,
            host: None,
            web: None,
            token: true,
            sign_in_on_terminal: false,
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
    let mark = json!({ "pid": std::process::id(), "started": now_ms(), "build": current_build(), "port": port, "token": token });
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

/// This run quit: not a stop to report next time, and `why` is there for the next run to say (`take_last_stop`).
pub fn mark_quit(home: &Path, why: &str) {
    let logs = home.join("logs");
    let _ = write_atomic(&logs.join("stopped-for"), why.as_bytes());
    let _ = std::fs::remove_file(logs.join("running.json"));
}

/// Why the last run ended: what it said as it quit, else that it never did (its mark `running.json` is still there, so
/// this is read before this run's own). `None` when there was no last run.
pub fn take_last_stop(home: &Path) -> Option<String> {
    let logs = home.join("logs");
    let said = std::fs::read_to_string(logs.join("stopped-for")).ok();
    let _ = std::fs::remove_file(logs.join("stopped-for"));
    if logs.join("running.json").exists() {
        return Some(
            "Edit stopped without quitting: it crashed, was killed, or this computer went off"
                .to_owned(),
        );
    }
    said.filter(|why| !why.is_empty())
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

/// A program shipped with this build: beside this binary (a release's folder), else in its Edit.app's Resources
/// (the window's binary, `Contents/MacOS/edit-window`, runs the server since S10; the tools stay in Resources).
pub fn shipped(name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let dir = exe.parent()?;
    [dir.join(name), dir.join("../Resources").join(name)]
        .into_iter()
        .find(|path| path.is_file())
}

/// FFmpeg as Edit runs it: the `edit-ffmpeg` shipped with this build (a release), else the one on PATH.
pub fn tool(name: &str) -> std::ffi::OsString {
    match shipped(&format!("edit-{name}")) {
        Some(path) => path.into_os_string(),
        None => name.into(),
    }
}

/// Whether something already listens on 127.0.0.1:`port` (another Edit, most likely).
pub fn port_taken(port: u16) -> bool {
    port != 0 && std::net::TcpListener::bind(("127.0.0.1", port)).is_err()
}

/// The keys a Finder or launchd start lacks that Edit needs (window.ts `KEYS`): Homebrew's PATH (FFmpeg, Claude)
/// and the library's sign-in.
const SHELL_KEYS: [&str; 5] = [
    "PATH",
    "CLAUDE_CONFIG_DIR",
    "GOOGLE_DRIVE_CLIENT_ID",
    "GOOGLE_DRIVE_CLIENT_SECRET",
    "GOOGLE_DOCS_REFRESH_TOKEN",
];

/// Opened from Finder (the window) or started by launchd or systemd (`EDIT_ADOPT_SHELL_ENV=1`), Edit gets a bare
/// environment: no Homebrew on PATH and none of the shell's keys. They're borrowed from the user's login shell, as a
/// terminal would have them (window.ts `adoptShellEnv`): PATH always, the others only when unset. A shell profile
/// that waits on something is given 3 s. Call it before any thread starts: it sets the process's environment.
pub fn adopt_shell_env() {
    use std::io::{IsTerminal, Read};
    if std::io::stdin().is_terminal() {
        return;
    }
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| "/bin/zsh".to_owned());
    let Ok(mut child) = std::process::Command::new(&shell)
        .args(["-ilc", "env -0"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return;
    };
    let Some(mut stdout) = child.stdout.take() else {
        return;
    };
    let (sender, said) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        let _ = sender.send(out);
    });
    // Ends when the shell has printed everything (its stdout closes), or after 3 s, when it's killed.
    let out = said.recv_timeout(std::time::Duration::from_secs(3));
    let _ = child.kill();
    let _ = child.wait();
    let Ok(out) = out else { return };
    for (key, value) in shell_env(&out) {
        std::env::set_var(key, value);
    }
}

/// What of `env -0`'s output to take: the shell keys Edit needs, PATH always, the others only when unset here.
fn shell_env(out: &[u8]) -> Vec<(String, String)> {
    out.split(|byte| *byte == 0)
        .filter_map(|entry| {
            let entry = String::from_utf8_lossy(entry);
            let (key, value) = entry.split_once('=')?;
            let missing = std::env::var(key).map_or(true, |now| now.is_empty());
            (SHELL_KEYS.contains(&key) && (key == "PATH" || missing) && !value.is_empty())
                .then(|| (key.to_owned(), value.to_owned()))
        })
        .collect()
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

#[cfg(test)]
mod shell_tests {
    use super::*;

    #[test]
    fn only_the_keys_edit_needs_come_from_the_shell() {
        let out = b"PATH=/opt/homebrew/bin:/usr/bin\0SECRET=x\0CLAUDE_CONFIG_DIR=\0junk\0";
        let taken = shell_env(out);
        assert_eq!(
            taken,
            vec![("PATH".to_owned(), "/opt/homebrew/bin:/usr/bin".to_owned())]
        );
    }
}
