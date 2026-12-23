//! YouTube with the editor's own sign-in, from Chrome (youtube_signin.ts): an age-restricted or members-only video
//! (or a bot check) needs a signed-in YouTube, and the team signs in to YouTube in Chrome anyway. yt-dlp reads
//! Chrome's cookies itself (`--cookies-from-browser chrome:<profile>`); Edit only works out which profile is signed
//! in and says how it stands.
//!
//! Off until the person turns it on in Settings → YouTube (`turn_on`, youtube_auth/choice.rs): until then nothing of
//! Chrome's is opened, not even the list of profiles. Turning it on picks the profile signed in to YouTube and reads
//! it once; from then on only that profile is read, and yt-dlp is given a copy of its cookies with every site's but
//! YouTube's deleted (`cookies`), never the profile itself. Neither its path nor its name is ever logged.
//!
//! macOS guards Chrome's cookies with a Keychain item ("Chrome Safe Storage"). The first time, a Mac dialog asks for
//! the Mac's password; Always Allow is the whole set-up. `turn_on` brings that dialog up while the editor is looking at
//! Settings, not mid-import. On Linux Chrome keeps its profiles in ~/.config/google-chrome and its cookie key in the
//! desktop's keyring, which yt-dlp opens without asking.
//!
//! Only cookie names are read here (SQLite, read-only, on a copy: Chrome may hold the file), never their values; the
//! cookie file a check writes is deleted at once. yt-dlp is the one set in `EDIT_YTDLP`, else `<home>/bin/yt-dlp`,
//! else on PATH; Edit's own is fetched and kept current here too (`download_binary`), for the downloads.
//!
//! All of it blocks (files, SQLite, a subprocess): callers run it on a blocking thread.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::diag;
use crate::export_capacity::THIS_MACHINE;

mod choice;
use choice::Choice;
pub use choice::{carry_over, turn_off};

/// What a download that needs an account says while the sign-in is off (edit-types problems.ts knows the words).
pub const TURN_ON: &str = "Turn on Sign-in from Chrome in Settings → YouTube.";

/// The cookies that say a YouTube account is signed in.
const SIGNED_IN: [&str; 3] = ["LOGIN_INFO", "SAPISID", "__Secure-3PAPISID"];
/// A public video looked up (never downloaded) to check the sign-in can be read.
const CHECK_VIDEO: &str = "https://www.youtube.com/watch?v=jNQXAC9IVRw";
/// The Keychain dialog waits for the person: time to answer it.
const CHECK_TIMEOUT: Duration = Duration::from_secs(3 * 60);

/// Where reading Chrome's YouTube sign-in works: macOS and Linux.
pub const SUPPORTED: bool = cfg!(any(target_os = "macos", target_os = "linux"));

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    /// Its folder ("Default", "Profile 2").
    pub dir: String,
    /// Its name in Chrome ("Work").
    pub name: String,
    pub signed_in: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct SignIn {
    /// The person turned it on. While it's off, nothing below was looked at.
    pub on: bool,
    /// Chrome is on this computer (true while it's off: not looked at).
    pub chrome: bool,
    /// The profile Edit uses, while it's signed in to YouTube.
    pub profile: Option<Profile>,
    /// The last check: whether yt-dlp could read the sign-in (None: never checked).
    pub allowed: Option<bool>,
    /// What the last check found wrong, in words for a person.
    pub problem: Option<String>,
}

static CHROME: LazyLock<Mutex<Option<PathBuf>>> = LazyLock::new(Mutex::default);

/// Where Chrome keeps its profiles.
pub fn chrome_root() -> PathBuf {
    if let Some(set) = CHROME.lock().clone() {
        return set;
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Google/Chrome")
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|dir| !dir.is_empty())
            .map_or_else(|| home.join(".config"), PathBuf::from)
            .join("google-chrome")
    }
}

/// Points the lookup at another Chrome folder (tests).
pub fn use_chrome_root(root: Option<PathBuf>) {
    *CHROME.lock() = root;
}

fn stamp() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_nanos())
        .unwrap_or_default()
}

/// A profile's cookie file.
fn cookie_file(folder: &Path) -> Option<PathBuf> {
    [
        folder.join("Network").join("Cookies"),
        folder.join("Cookies"),
    ]
    .into_iter()
    .find(|file| file.exists())
}

/// Whether a profile's cookies hold a YouTube sign-in (names only, from a copy).
fn signed_in(folder: &Path) -> bool {
    let Some(file) = cookie_file(folder) else {
        return false;
    };
    let copy = std::env::temp_dir().join(format!(
        "edit-chrome-cookies-{}-{}",
        std::process::id(),
        stamp()
    ));
    let counted = std::fs::copy(&file, &copy)
        .map_err(|error| error.to_string())
        .and_then(|_| count_signed_in(&copy).map_err(|error| error.to_string()));
    let _ = std::fs::remove_file(&copy);
    counted.map_or_else(
        |error| {
            diag::warn(
                "youtube",
                &format!("reading Chrome's cookie names: {}", diag::for_team(&error)),
            );
            false
        },
        |count| count > 0,
    )
}

/// The YouTube cookies of a profile alone, in a folder yt-dlp reads as one: a copy with every other site's rows
/// deleted (the values stay encrypted as Chrome keeps them). The folder goes with this.
fn youtube_only(profile: &Path) -> Result<tempfile::TempDir, String> {
    let file = cookie_file(profile).ok_or("Chrome has no cookies there")?;
    let folder = tempfile::Builder::new()
        .prefix("edit-youtube-")
        .tempdir()
        .map_err(|error| error.to_string())?;
    let copy = folder.path().join("Cookies");
    std::fs::copy(&file, &copy).map_err(|error| error.to_string())?;
    rusqlite::Connection::open(&copy)
        .and_then(|db| {
            db.execute_batch(
                "PRAGMA journal_mode = MEMORY; \
                 DELETE FROM cookies WHERE NOT (host_key = 'youtube.com' OR host_key LIKE '%.youtube.com'); \
                 VACUUM;",
            )
        })
        .map_err(|error| error.to_string())?;
    Ok(folder)
}

fn count_signed_in(copy: &Path) -> rusqlite::Result<i64> {
    let db = rusqlite::Connection::open_with_flags(
        copy,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.query_row(
        "SELECT COUNT(*) FROM cookies WHERE host_key IN ('.youtube.com', 'youtube.com', 'www.youtube.com') \
         AND name IN (?1, ?2, ?3)",
        rusqlite::params![SIGNED_IN[0], SIGNED_IN[1], SIGNED_IN[2]],
        |row| row.get(0),
    )
}

/// "Default" first, then "Profile 2" before "Profile 10".
fn profile_order(a: &str, b: &str) -> std::cmp::Ordering {
    let number = |dir: &str| {
        dir.strip_prefix("Profile ")
            .and_then(|n| n.parse::<u64>().ok())
    };
    match (a == "Default", b == "Default") {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => number(a).cmp(&number(b)).then_with(|| a.cmp(b)),
    }
}

fn is_profile(dir: &str) -> bool {
    dir == "Default"
        || dir
            .strip_prefix("Profile ")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Chrome's profile signed in to YouTube: the one used last, else the first. Only for a person turning the sign-in on
/// (or checking it again): it reads the list of profiles. Err: there's no Chrome here.
fn find_profile() -> Result<Option<Profile>, ()> {
    let root = chrome_root();
    let entries = std::fs::read_dir(&root).map_err(|_| ())?;
    let state: serde_json::Value = std::fs::read(root.join("Local State"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let names = state.pointer("/profile/info_cache");
    let last_used = state
        .pointer("/profile/last_used")
        .and_then(serde_json::Value::as_str);
    let mut dirs: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|dir| is_profile(dir))
        .collect();
    dirs.sort_by(|a, b| {
        (Some(b.as_str()) == last_used)
            .cmp(&(Some(a.as_str()) == last_used))
            .then_with(|| profile_order(a, b))
    });
    Ok(dirs
        .into_iter()
        .find(|dir| signed_in(&root.join(dir)))
        .map(|dir| Profile {
            name: names
                .and_then(|names| names.get(&dir))
                .and_then(|one| one.get("name"))
                .and_then(serde_json::Value::as_str)
                .map_or_else(|| dir.clone(), str::to_owned),
            signed_in: true,
            dir,
        }))
}

/// The profile the person's sign-in is read from, while it's on and still signed in to YouTube.
fn chosen(home: &Path) -> Option<Profile> {
    let choice = Choice::read(home);
    if !SUPPORTED || !choice.on {
        return None;
    }
    let Some(profile) = choice.profile else {
        // On since before the profile was kept: chosen once, now.
        let found = find_profile().ok().flatten()?;
        Choice::update(home, |choice| choice.profile = Some(found.clone()));
        return Some(found);
    };
    (is_profile(&profile.dir) && signed_in(&chrome_root().join(&profile.dir))).then_some(profile)
}

/// Whether the person turned the sign-in on.
pub fn is_on(home: &Path) -> bool {
    Choice::read(home).on
}

/// How the YouTube sign-in from Chrome stands on this computer.
pub fn status(home: &Path) -> SignIn {
    let choice = Choice::read(home);
    if !choice.on {
        return SignIn {
            chrome: true,
            ..SignIn::default()
        };
    }
    SignIn {
        on: true,
        chrome: chrome_root().is_dir(),
        profile: chosen(home),
        allowed: choice.allowed,
        problem: choice.problem,
    }
}

/// The keyring Chrome's cookie key is in, named for yt-dlp on Linux. yt-dlp guesses it from the desktop session's
/// variables, and a server started outside one (a shell, ssh, the trial server) has none, so it guessed "basictext"
/// and decrypted none of Chrome's cookies. GNOME's keyring is the Secret Service every desktop but KDE's speaks.
pub fn keyring(var: impl Fn(&str) -> Option<String>, linux: bool) -> String {
    if !linux {
        return String::new();
    }
    let desktop = format!(
        "{}:{}",
        var("XDG_CURRENT_DESKTOP").unwrap_or_default(),
        var("DESKTOP_SESSION").unwrap_or_default()
    )
    .to_uppercase();
    if desktop.contains("KDE") || desktop.contains("PLASMA") {
        if var("KDE_SESSION_VERSION").as_deref() == Some("5") {
            "+kwallet5".to_owned()
        } else {
            "+kwallet6".to_owned()
        }
    } else {
        "+gnomekeyring".to_owned()
    }
}

/// yt-dlp's arguments for the sign-in, and the copy of YouTube's cookies they name: kept until yt-dlp has ended.
pub struct Cookies {
    pub args: Vec<String>,
    _folder: tempfile::TempDir,
}

fn cookies_of(profile: &Profile) -> Option<Cookies> {
    match youtube_only(&chrome_root().join(&profile.dir)) {
        Ok(folder) => Some(Cookies {
            args: vec![
                "--cookies-from-browser".to_owned(),
                format!(
                    "chrome{}:{}",
                    keyring(|name| std::env::var(name).ok(), cfg!(target_os = "linux")),
                    folder.path().display()
                ),
            ],
            _folder: folder,
        }),
        Err(error) => {
            diag::warn(
                "youtube",
                &format!("reading Chrome's sign-in: {}", diag::for_team(&error)),
            );
            None
        }
    }
}

/// The sign-in for one run of yt-dlp; None while it's off, or when Chrome isn't signed in to YouTube.
pub fn cookies(home: &Path) -> Option<Cookies> {
    if std::env::var("EDIT_YOUTUBE_SIGNIN").as_deref() == Ok("0") {
        return None;
    }
    cookies_of(&chosen(home)?)
}

/// A program on PATH.
fn which(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

/// The yt-dlp to run now, without waiting on a download: `EDIT_YTDLP`, else Edit's own (`<home>/bin/yt-dlp`), else
/// one on PATH. Edit's own is fetched or freshened in the background when it's missing or a day old.
pub fn ytdlp(home: &Path) -> Option<PathBuf> {
    if let Some(set) = std::env::var_os("EDIT_YTDLP").filter(|set| !set.is_empty()) {
        return Some(PathBuf::from(set));
    }
    let own = home.join("bin").join("yt-dlp");
    if stale(&own) {
        let _ = freshen_soon(&own, false);
    }
    if own.is_file() {
        OWN.lock().insert(own.clone());
        return Some(own);
    }
    which("yt-dlp")
}

/// The yt-dlp a download runs: `EDIT_YTDLP`, else Edit's own copy, fetched here the first time and checked against
/// the newest release once a day after (in the background: a run uses the copy there is). PATH only when GitHub can't
/// be reached and Edit has no copy yet: a Homebrew yt-dlp two months old broke YouTube imports the way YouTube breaks
/// every old one (Oct 28), so it never comes first. Dec 18: the Rust port fetched nothing (only with a digest pinned
/// in `EDIT_YTDLP_SHA256`, which no Mac sets), so on a Mac without yt-dlp every YouTube source failed with "yt-dlp
/// isn't on this Mac", where the Bun server had fetched it on first use.
pub(crate) async fn download_binary(home: &Path) -> Option<PathBuf> {
    if let Some(set) = std::env::var_os("EDIT_YTDLP").filter(|set| !set.is_empty()) {
        return Some(PathBuf::from(set));
    }
    let own = home.join("bin").join("yt-dlp");
    if own.is_file() {
        // The installed copy is managed even before the first refresh after a restart.
        OWN.lock().insert(own.clone());
        if stale(&own) {
            let _ = freshen_soon(&own, false);
        }
        return Some(own);
    }
    match freshen(&own, true).await {
        Ok(()) => Some(own),
        Err(error) => {
            let found = which("yt-dlp");
            diag::warn(
                "youtube",
                &format!(
                    "couldn't fetch yt-dlp ({}){}",
                    diag::scrub(&error),
                    found.as_ref().map_or(String::new(), |path| format!(
                        "; using {} for now",
                        path.display()
                    ))
                ),
            );
            found
        }
    }
}

#[tokio::test]
async fn a_previously_installed_downloader_is_managed_on_first_use() {
    if std::env::var_os("EDIT_YTDLP").is_some() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let own = home.path().join("bin/yt-dlp");
    std::fs::create_dir_all(home.path().join("bin")).unwrap();
    std::fs::write(&own, b"stand-in").unwrap();
    assert_eq!(download_binary(home.path()).await, Some(own.clone()));
    assert!(OWN.lock().remove(&own));
}

/// Starts a refresh when a failed run says Edit's copy of yt-dlp is outdated.
/// A question can await it before retrying the same route.
pub(crate) fn after_failure(binary: &Path, said: &str) -> Option<tokio::task::JoinHandle<bool>> {
    if outdated(said) && OWN.lock().contains(binary) {
        return freshen_soon(binary, true);
    }
    None
}

/// Whether yt-dlp's words say it's out of date for what YouTube does now (a newer yt-dlp is the fix).
fn outdated(said: &str) -> bool {
    let said = said.to_ascii_lowercase();
    [
        "unable to extract",
        "nsig extraction failed",
        "signature extraction failed",
        "n challenge",
        "precondition check failed",
        "confirm you are on the latest version",
        "please report this issue",
    ]
    .iter()
    .any(|words| said.contains(words))
}

const RELEASE: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";
/// How often Edit's yt-dlp is checked against the newest release.
const FRESH: Duration = Duration::from_secs(24 * 3600);
/// Edit's own copies (one per home), the only ones ever replaced.
static OWN: LazyLock<Mutex<std::collections::HashSet<PathBuf>>> = LazyLock::new(Default::default);

fn stale(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .map_or(true, |at| at.elapsed().is_ok_and(|age| age > FRESH))
}

/// `freshen` in the background, when there's a runtime to run it on.
fn freshen_soon(own: &Path, force: bool) -> Option<tokio::task::JoinHandle<bool>> {
    let runtime = tokio::runtime::Handle::try_current().ok()?;
    let own = own.to_owned();
    Some(runtime.spawn(async move {
        if let Err(error) = freshen(&own, force).await {
            diag::warn(
                "youtube",
                &format!("checking for a newer yt-dlp: {}", diag::scrub(&error)),
            );
            return false;
        }
        true
    }))
}

/// Brings Edit's yt-dlp at `own` up to the newest release, checked against the release's SHA2-256SUMS: only that small
/// list is fetched when it's current already. One at a time; `force` checks even when it was checked today.
async fn freshen(own: &Path, force: bool) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    static FETCHING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _turn = FETCHING.lock().await;
    OWN.lock().insert(own.to_owned());
    if own.is_file() && !force && !stale(own) {
        return Ok(());
    }
    let asset = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", _) => "yt-dlp_macos",
        ("linux", "aarch64") => "yt-dlp_linux_aarch64",
        ("linux", "x86_64") => "yt-dlp_linux",
        _ => return Err("no yt-dlp release for this computer".to_owned()),
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .https_only(true)
        .build()
        .map_err(|e| e.to_string())?;
    let get = |name: &str| {
        let request = client.get(format!("{RELEASE}/{name}"));
        async move {
            let mut response = request
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|e| e.to_string())?;
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
                if bytes.len().saturating_add(chunk.len()) > 128 << 20 {
                    return Err("oversized yt-dlp release".to_owned());
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok::<_, String>(bytes)
        }
    };
    let sums = get("SHA2-256SUMS").await?;
    let expected = checksum_of(&String::from_utf8_lossy(&sums), asset)
        .ok_or_else(|| format!("yt-dlp's release has no checksum for {asset}"))?;
    if let Ok(bytes) = tokio::fs::read(own).await {
        if format!("{:x}", Sha256::digest(&bytes)) == expected {
            // Current already: only noted as checked.
            let _ = std::fs::File::options()
                .append(true)
                .open(own)
                .and_then(|file| file.set_modified(SystemTime::now()));
            return Ok(());
        }
    }
    let binary = get(asset).await?;
    let target = own.to_owned();
    tokio::task::spawn_blocking(move || install(&target, &binary, &expected))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    diag::info("youtube", "yt-dlp updated to the newest release");
    Ok(())
}

/// The SHA-256 `SHA2-256SUMS` gives for `asset`.
fn checksum_of(sums: &str, asset: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let sum = parts.next()?;
        (parts.next()? == asset && sum.len() == 64 && sum.bytes().all(|c| c.is_ascii_hexdigit()))
            .then(|| sum.to_ascii_lowercase())
    })
}

fn install(target: &Path, bytes: &[u8], expected: &str) -> std::io::Result<()> {
    use sha2::{Digest, Sha256};
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    if bytes.is_empty() || format!("{:x}", Sha256::digest(bytes)) != expected {
        return Err(std::io::Error::other(
            "the yt-dlp download didn't match its checksum",
        ));
    }
    let folder = target
        .parent()
        .ok_or_else(|| std::io::Error::other("missing binary folder"))?;
    std::fs::create_dir_all(folder)?;
    let mut part = tempfile::NamedTempFile::new_in(folder)?;
    part.write_all(bytes)?;
    part.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o755))?;
    part.as_file().sync_all()?;
    part.persist(target)?;
    Ok(())
}

#[test]
fn a_mismatched_binary_cannot_replace_the_managed_copy() {
    let home = tempfile::tempdir().unwrap();
    let target = home.path().join("bin/yt-dlp");
    let sum = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    install(&target, b"abc", sum).unwrap();
    assert!(install(&target, b"changed", sum).is_err());
    assert_eq!(std::fs::read(target).unwrap(), b"abc");
}

#[test]
fn the_release_checksum_is_the_one_for_this_build() {
    let sums = "1111111111111111111111111111111111111111111111111111111111111111  yt-dlp\n\
                BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD  yt-dlp_macos\n\
                2222222222222222222222222222222222222222222222222222222222222222  yt-dlp_macos.zip\n";
    assert_eq!(
        checksum_of(sums, "yt-dlp_macos").as_deref(),
        Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
    );
    assert_eq!(checksum_of(sums, "yt-dlp_linux"), None);
    assert!(outdated(
        "ERROR: [youtube] abc: nsig extraction failed: You may experience throttling"
    ));
    assert!(!outdated(
        "ERROR: [youtube] abc: Sign in to confirm you're not a bot"
    ));
}

/// yt-dlp's JavaScript runtime, for YouTube's player challenges: without one YouTube hands back only storyboard
/// images for the clients a sign-in uses, and yt-dlp says "Requested format is not available". The qjs (QuickJS-ng)
/// Edit ships in its Resources first (`scripts/fetch-quickjs.sh`, the Bun server's `tools.qjs`), so a packaged Edit
/// always has one; then one installed on this computer. Dec 18: the Rust port looked only on PATH, which an Edit
/// opened from the Dock has none of on a Mac with no deno or node, so JJ's sign-in route for a 5-hour video behind
/// the bot check failed every time.
pub(crate) fn runtime_args() -> Vec<String> {
    runtime_of(bundled_qjs(), which)
        .map(|(name, path)| {
            vec![
                "--js-runtimes".to_owned(),
                format!("{name}:{}", path.display()),
            ]
        })
        .unwrap_or_default()
}

/// The qjs shipped with this build, `qjs-<target>` (named as the bundle names it).
fn bundled_qjs() -> Option<PathBuf> {
    let target = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        _ => return None,
    };
    crate::config::shipped(&format!("qjs-{target}"))
}

fn runtime_of(
    bundled: Option<PathBuf>,
    find: impl Fn(&str) -> Option<PathBuf>,
) -> Option<(&'static str, PathBuf)> {
    if let Some(path) = bundled {
        return Some(("quickjs", path));
    }
    [
        ("deno", "deno"),
        ("node", "node"),
        ("bun", "bun"),
        ("quickjs", "qjs"),
        ("quickjs", "quickjs"),
    ]
    .into_iter()
    .find_map(|(name, program)| find(program).map(|path| (name, path)))
}

#[test]
fn the_shipped_quickjs_comes_before_anything_installed() {
    let shipped =
        PathBuf::from("/Applications/Edit.app/Contents/Resources/qjs-aarch64-apple-darwin");
    let installed =
        |program: &str| (program == "node").then(|| PathBuf::from("/opt/homebrew/bin/node"));
    assert_eq!(
        runtime_of(Some(shipped.clone()), installed),
        Some(("quickjs", shipped))
    );
    assert_eq!(
        runtime_of(None, installed),
        Some(("node", PathBuf::from("/opt/homebrew/bin/node")))
    );
    assert_eq!(runtime_of(None, |_| None), None);
}

/// Whether yt-dlp's cookie file holds a YouTube sign-in with a value.
pub fn jar_signed_in(jar: &str) -> bool {
    jar.lines().any(|line| {
        let cells: Vec<&str> = line.split('\t').collect();
        match (cells.first(), cells.get(5), cells.get(6)) {
            (Some(host), Some(name), Some(value)) => {
                host.ends_with("youtube.com")
                    && SIGNED_IN.contains(name)
                    && !value.trim().is_empty()
            }
            _ => false,
        }
    })
}

/// Runs yt-dlp to the end (or the timeout) and answers what it said on stderr.
fn run(binary: &Path, args: &[String], bun: bool) -> std::io::Result<String> {
    let mut command = Command::new(binary);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if bun {
        command.env("BUN_BE_BUN", "1");
    }
    let mut child = command.spawn()?;
    let stderr = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut said = String::new();
        if let Some(mut stderr) = stderr {
            let _ = stderr.read_to_string(&mut said);
        }
        said
    });
    let deadline = Instant::now() + CHECK_TIMEOUT;
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(reader.join().unwrap_or_default())
}

/// Turns the sign-in on, or checks it again: finds the profile signed in to YouTube and has yt-dlp read it now
/// (bringing up the Mac's Keychain dialog the first time). It's on once that worked; a failed first try leaves it off,
/// saying why.
pub fn turn_on(home: &Path) -> SignIn {
    let by = choice::person(home);
    let was_on = is_on(home);
    let refused = |chrome: bool, profile: Option<Profile>, problem: String| {
        if was_on {
            Choice::update(home, |choice| {
                choice.allowed = Some(false);
                choice.problem = Some(problem.clone());
            });
        }
        SignIn {
            on: was_on,
            chrome,
            profile: profile.filter(|_| was_on),
            allowed: Some(false),
            problem: Some(problem),
        }
    };
    let found = match chosen(home).map_or_else(find_profile, |profile| Ok(Some(profile))) {
        Ok(Some(found)) => found,
        Ok(None) => {
            return refused(
                true,
                None,
                "None of Chrome's profiles is signed in to YouTube.".to_owned(),
            )
        }
        Err(()) => return refused(false, None, format!("Chrome isn't on {THIS_MACHINE}.")),
    };
    if let Err(problem) = read_with_ytdlp(home, &found) {
        return refused(true, Some(found), problem);
    }
    let now = Choice {
        on: true,
        by,
        profile: Some(found.clone()),
        allowed: Some(true),
        problem: None,
    };
    if was_on {
        // Turned off while it was checked: that stands.
        Choice::update(home, |choice| *choice = now);
    } else if let Err(error) = now.save(home) {
        return refused(
            true,
            Some(found),
            format!("Edit couldn't keep that setting: {error}"),
        );
    }
    status(home)
}

/// Whether yt-dlp can read a profile's YouTube sign-in. A public video is looked up, not downloaded; the cookie file
/// it writes is deleted at once.
fn read_with_ytdlp(home: &Path, profile: &Profile) -> Result<(), String> {
    const COULDNT: &str = "Edit couldn't read the YouTube sign-in from Chrome.";
    let Some(binary) = ytdlp(home) else {
        return Err(format!(
            "Edit couldn't read the YouTube sign-in from Chrome: yt-dlp isn't on {THIS_MACHINE} yet."
        ));
    };
    let cookies = cookies_of(profile).ok_or(COULDNT)?;
    let jar = std::env::temp_dir().join(format!(
        "edit-youtube-check-{}-{}.txt",
        std::process::id(),
        stamp()
    ));
    let runtime = runtime_args();
    let bun = runtime.iter().any(|arg| arg.starts_with("bun:"));
    let mut args: Vec<String> = [
        "--ignore-config",
        "--no-warnings",
        "--skip-download",
        "--simulate",
        "--no-playlist",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    args.extend(runtime);
    args.extend(cookies.args.iter().cloned());
    args.push("--cookies".to_owned());
    args.push(jar.display().to_string());
    args.push(CHECK_VIDEO.to_owned());
    let stderr = run(&binary, &args, bun).unwrap_or_else(|error| error.to_string());
    let read = std::fs::read_to_string(&jar).is_ok_and(|text| jar_signed_in(&text));
    let _ = std::fs::remove_file(&jar);
    if read {
        return Ok(());
    }
    let lines: Vec<&str> = stderr.trim().lines().collect();
    let tail = lines
        .get(lines.len().saturating_sub(2)..)
        .unwrap_or_default()
        .join("\n");
    diag::warn(
        "youtube",
        &format!(
            "checking the YouTube sign-in: {}",
            diag::for_team(&tail).replace('\n', " ")
        ),
    );
    let lowered = stderr.to_lowercase();
    Err(if !["keychain", "safe storage", "decrypt"]
        .iter()
        .any(|words| lowered.contains(words))
    {
        COULDNT
    } else if cfg!(target_os = "macos") {
        "The Mac didn't let Edit read Chrome's sign-in (the Keychain dialog was denied or closed)."
    } else {
        "The PC didn't let Edit read Chrome's sign-in (its keyring is locked, or said no)."
    }
    .to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_are_ordered_as_chrome_lists_them() {
        let mut dirs = vec!["Profile 10", "Profile 2", "Default", "Profile 1"];
        dirs.sort_by(|a, b| profile_order(a, b));
        assert_eq!(dirs, ["Default", "Profile 1", "Profile 2", "Profile 10"]);
        assert!(is_profile("Profile 3"));
        assert!(!is_profile("Profile x"));
        assert!(!is_profile("System Profile"));
    }

    #[test]
    fn the_keyring_follows_the_desktop() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned())
            }
        };
        assert_eq!(keyring(env(&[]), true), "+gnomekeyring");
        assert_eq!(
            keyring(env(&[("XDG_CURRENT_DESKTOP", "KDE")]), true),
            "+kwallet6"
        );
        assert_eq!(
            keyring(
                env(&[("DESKTOP_SESSION", "plasma"), ("KDE_SESSION_VERSION", "5")]),
                true
            ),
            "+kwallet5"
        );
        assert_eq!(keyring(env(&[]), false), "");
    }

    #[test]
    fn the_jar_says_whether_the_sign_in_was_read() {
        assert!(jar_signed_in(
            "#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t0\tLOGIN_INFO\tabc\n"
        ));
        assert!(!jar_signed_in(
            ".youtube.com\tTRUE\t/\tTRUE\t0\tLOGIN_INFO\t \n"
        ));
        assert!(!jar_signed_in(
            ".google.com\tTRUE\t/\tTRUE\t0\tSAPISID\tabc\n"
        ));
    }
}

/// Against GitHub (`cargo test -- --ignored`): a home with no yt-dlp gets the newest release, and it runs.
#[tokio::test]
#[ignore]
async fn a_computer_without_yt_dlp_is_given_one() {
    let home = tempfile::tempdir().unwrap();
    let binary = download_binary(home.path()).await.unwrap();
    assert_eq!(binary, home.path().join("bin/yt-dlp"));
    let version = Command::new(&binary).arg("--version").output().unwrap();
    assert!(
        version.status.success(),
        "{}",
        String::from_utf8_lossy(&version.stderr)
    );
}
