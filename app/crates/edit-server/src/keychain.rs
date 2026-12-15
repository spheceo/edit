//! Where each Edit home keeps its sign-in's refresh token (keychain.ts).
//!
//! Builds signed by Edit's team keep it in a macOS Keychain item, read and
//! written without macOS ever showing a prompt; an item this build can't
//! read (an older build's) stays where it is while a new sign-in is kept
//! under another account of the same service. Everywhere else (an unsigned
//! or ad-hoc build, Linux, tests) it's a private file, `<home>/sign-in.json`
//! (0600, written beside and renamed over: a token rotated and then half
//! written would sign the person out).
//!
//! `EDIT_KEYCHAIN_FILE` puts it in a file of one's own (tests, a headless
//! install). Where the Keychain isn't used, the home remembers that file in
//! `<home>/sign-in.where`, so every later start of the same home, from any
//! shell or launchd, comes up signed in without it. Never over a working
//! Keychain, and never a file in the system's temporary folders (a test's, a
//! smoke run's). Each home's store is worked out once a run.
//!
//! Every function here reads or writes files (or the Keychain): callers run
//! them on a blocking thread.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};

use parking_lot::Mutex;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// The Keychain item's service.
pub const SERVICE: &str = "Edit (accounts.spheceo.com)";
/// What a Keychain item holds once signed out where the old item couldn't be removed.
#[cfg(target_os = "macos")]
const SIGNED_OUT: &str = "!";
/// Where this home's sign-in file was put with `EDIT_KEYCHAIN_FILE`, kept beside it.
pub const WHERE: &str = "sign-in.where";
/// The team that signs Edit's releases (update.ts `EDIT_TEAM`).
pub const EDIT_TEAM: &str = "5PLDN9BDV4";

/// The account a home's secret is kept under: `home-` and the first 16 hex digits of its path's sha256.
pub fn account(home: &Path) -> String {
    let digest = Sha256::digest(home.to_string_lossy().as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("home-{}", hex.get(..16).unwrap_or(&hex))
}

/// Each home's store without `EDIT_KEYCHAIN_FILE` (`None`: the Keychain), once worked out.
static STORES: LazyLock<Mutex<HashMap<PathBuf, Option<PathBuf>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// The homes and files already remembered this run.
static REMEMBERED: LazyLock<Mutex<HashSet<(PathBuf, PathBuf)>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// Whether this build keeps sign-ins in the macOS Keychain: a build signed by Edit's team, asked once a run.
pub fn uses_keychain() -> bool {
    static SIGNED: OnceLock<bool> = OnceLock::new();
    *SIGNED.get_or_init(|| {
        cfg!(target_os = "macos")
            && std::env::current_exe()
                .ok()
                .and_then(|exe| team_of(&exe))
                .as_deref()
                == Some(EDIT_TEAM)
    })
}

/// The team that signed `program` (`codesign -dv`), or `None` for an unsigned or ad-hoc one.
pub fn team_of(program: &Path) -> Option<String> {
    let shown = std::process::Command::new("/usr/bin/codesign")
        .arg("-dv")
        .arg(program)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&shown.stderr);
    let team = text
        .lines()
        .find_map(|line| line.strip_prefix("TeamIdentifier="))?
        .trim()
        .to_owned();
    (team != "not set" && !team.is_empty()).then_some(team)
}

/// Folders whose files are a test's or a smoke run's, never a sign-in to remember.
fn scratch() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = vec![
        std::env::temp_dir(),
        "/tmp".into(),
        "/private/tmp".into(),
        "/var/folders".into(),
        "/private/var/folders".into(),
    ];
    if let Ok(real) = std::fs::canonicalize(std::env::temp_dir()) {
        roots.push(real);
    }
    roots
}

/// Whether `path` is in the system's temporary folders.
pub fn temporary(path: &Path) -> bool {
    let at = absolute(path);
    scratch()
        .iter()
        .filter(|root| !root.as_os_str().is_empty())
        .any(|root| at.starts_with(absolute(root)))
}

fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|dir| dir.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

/// Keeps `given` as `home`'s sign-in file for later starts without `EDIT_KEYCHAIN_FILE`, where that's wanted.
fn remember(home: &Path, given: &Path) {
    if !REMEMBERED
        .lock()
        .insert((home.to_path_buf(), given.to_path_buf()))
    {
        return;
    }
    if temporary(given) || uses_keychain() {
        return;
    }
    let kept = home.join(WHERE);
    let wanted = given.to_string_lossy();
    if std::fs::read_to_string(&kept).is_ok_and(|text| text.trim() == wanted) {
        return;
    }
    let written = std::fs::create_dir_all(home)
        .and_then(|()| write_private(&kept, format!("{wanted}\n").as_bytes()));
    if written.is_ok() {
        STORES.lock().remove(home);
    }
}

/// The file `home` remembered (`remember`), when it's still there and still to be used.
fn remembered_file(home: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(home.join(WHERE)).ok()?;
    let path = PathBuf::from(text.trim());
    (!path.as_os_str().is_empty() && !temporary(&path) && path.exists()).then_some(path)
}

/// Works each home's store out afresh (tests).
pub fn forget_stores() {
    STORES.lock().clear();
    REMEMBERED.lock().clear();
}

/// `home`'s sign-in file, or `None` for the Keychain.
pub fn file(home: &Path) -> Option<PathBuf> {
    if let Some(given) = std::env::var_os("EDIT_KEYCHAIN_FILE").filter(|given| !given.is_empty()) {
        let given = PathBuf::from(given);
        remember(home, &given);
        return Some(given);
    }
    if let Some(known) = STORES.lock().get(home) {
        return known.clone();
    }
    let store = if uses_keychain() {
        None
    } else {
        Some(remembered_file(home).unwrap_or_else(|| home.join("sign-in.json")))
    };
    STORES.lock().insert(home.to_path_buf(), store.clone());
    store
}

fn read_file_store(path: &Path) -> Map<String, Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Map<String, Value>>(&text).ok())
        .unwrap_or_default()
}

/// Written beside and renamed over, readable only by this user.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let next = PathBuf::from(format!(
        "{}.{}.next",
        path.to_string_lossy(),
        std::process::id()
    ));
    std::fs::write(&next, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&next, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&next, path)
}

fn write_file_store(path: &Path, values: &Map<String, Value>) -> Result<(), String> {
    write_private(path, Value::Object(values.clone()).to_string().as_bytes())
        .map_err(|error| format!("keeping the sign-in in {}: {error}", path.display()))
}

/// A token Edit keeps: what the accounts site hands out, never anything that could be more.
pub fn valid_token(value: &str) -> bool {
    (8..=4096).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._~+/=-".contains(&byte))
}

/// This home's stored secret (its sign-in), or `None`.
pub fn get(home: &Path) -> Result<Option<String>, String> {
    match file(home) {
        Some(store) => Ok(read_file_store(&store)
            .get(&account(home))
            .and_then(Value::as_str)
            .map(str::to_owned)),
        None => mac::get(home),
    }
}

/// Keeps this home's secret, replacing what was there.
pub fn set(home: &Path, value: &str) -> Result<(), String> {
    if !valid_token(value) {
        return Err("invalid refresh token".to_owned());
    }
    match file(home) {
        Some(store) => {
            let mut values = read_file_store(&store);
            values.insert(account(home), Value::String(value.to_owned()));
            write_file_store(&store, &values)
        }
        None => mac::set(home, value),
    }
}

/// Forgets this home's secret.
pub fn remove(home: &Path) -> Result<(), String> {
    match file(home) {
        Some(store) => {
            let mut values = read_file_store(&store);
            values.remove(&account(home));
            write_file_store(&store, &values)
        }
        None => mac::remove(home),
    }
}

/// Forgets this home's secret only if it still equals `expected` (compare-and-delete, so a losing refresh after a
/// restart never wipes a newer token another server rotated in). Whether it was forgotten.
pub fn remove_if(home: &Path, expected: &str) -> Result<bool, String> {
    match file(home) {
        Some(store) => {
            let mut values = read_file_store(&store);
            let key = account(home);
            if values.get(&key).and_then(Value::as_str) != Some(expected) {
                return Ok(false);
            }
            values.remove(&key);
            write_file_store(&store, &values)?;
            Ok(true)
        }
        None => {
            if mac::get(home)?.as_deref() != Some(expected) {
                return Ok(false);
            }
            mac::remove(home)?;
            Ok(true)
        }
    }
}

/// The macOS Keychain (edit-engine's Security.framework calls), for builds signed by Edit's team.
#[cfg(target_os = "macos")]
mod mac {
    use std::path::Path;

    use edit_engine::mac_media::{keychain_delete, keychain_get, keychain_set};

    use super::{account, SERVICE, SIGNED_OUT};

    fn checked(status: Result<(), i32>, action: &str) -> Result<(), String> {
        status.map_err(|status| format!("the Keychain couldn't {action} the sign-in ({status})"))
    }

    /// The item a home's sign-in is at, and what it holds: readable items stay at their account; one this build
    /// can't read is left alone and a new one kept beside it (`native-<account>`).
    fn item(home: &Path) -> Result<(String, Option<String>), String> {
        let original = account(home);
        let replacement = format!("native-{original}");
        match keychain_get(SERVICE, &replacement) {
            Ok(Some(value)) => {
                return Ok((replacement, (value != SIGNED_OUT).then_some(value)));
            }
            Ok(None) => {}
            Err(status) => {
                return Err(format!("the Keychain couldn't read the sign-in ({status})"))
            }
        }
        match keychain_get(SERVICE, &original) {
            // errSecInteractionNotAllowed or errSecAuthFailed: signed in again beside it, never touching it.
            Err(-25308 | -25293) => Ok((replacement, None)),
            Err(status) => Err(format!("the Keychain couldn't read the sign-in ({status})")),
            Ok(value) => Ok((original, value)),
        }
    }

    pub fn get(home: &Path) -> Result<Option<String>, String> {
        Ok(item(home)?.1)
    }

    pub fn set(home: &Path, value: &str) -> Result<(), String> {
        let (id, _) = item(home)?;
        checked(keychain_set(SERVICE, &id, value), "save")
    }

    pub fn remove(home: &Path) -> Result<(), String> {
        let (id, _) = item(home)?;
        let original = account(home);
        if id != original && keychain_delete(SERVICE, &original).is_err() {
            // A sign-out marker, so the old token stays ignored if its access changes later.
            return checked(keychain_set(SERVICE, &id, SIGNED_OUT), "clear");
        }
        checked(keychain_delete(SERVICE, &id), "clear")
    }
}

/// No Keychain off macOS: never chosen there (`uses_keychain`), so these only say so.
#[cfg(not(target_os = "macos"))]
mod mac {
    use std::path::Path;

    const NONE: &str = "there's no Keychain on this computer";

    pub fn get(_home: &Path) -> Result<Option<String>, String> {
        Err(NONE.to_owned())
    }

    pub fn set(_home: &Path, _value: &str) -> Result<(), String> {
        Err(NONE.to_owned())
    }

    pub fn remove(_home: &Path) -> Result<(), String> {
        Err(NONE.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_are_named_by_the_home() {
        assert_eq!(account(Path::new("/x")).len(), "home-".len() + 16);
        assert_ne!(account(Path::new("/x")), account(Path::new("/y")));
    }

    #[test]
    fn a_home_keeps_its_token_in_a_private_file() {
        if std::env::var_os("EDIT_KEYCHAIN_FILE").is_some() || uses_keychain() {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        assert_eq!(get(home.path()).unwrap(), None);
        assert!(set(home.path(), "short").is_err());
        set(home.path(), "refresh-token-1").unwrap();
        assert_eq!(
            get(home.path()).unwrap().as_deref(),
            Some("refresh-token-1")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(home.path().join("sign-in.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(!remove_if(home.path(), "another-token").unwrap());
        assert!(remove_if(home.path(), "refresh-token-1").unwrap());
        assert_eq!(get(home.path()).unwrap(), None);
    }

    #[test]
    fn temporary_folders_are_never_remembered() {
        assert!(temporary(&std::env::temp_dir().join("x")));
        assert!(!temporary(Path::new("/home/someone/.edit/sign-in.json")));
    }
}
