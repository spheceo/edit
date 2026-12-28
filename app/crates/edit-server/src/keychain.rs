//! Where each Edit home keeps its sign-in's refresh token.
//!
//! Builds signed by Edit's team keep it in a macOS Keychain item, read and
//! written without macOS ever showing a prompt. Everywhere else (an unsigned
//! or ad-hoc build, Linux, tests) it's a private file, `<home>/sign-in.json`
//! (0600, written beside and renamed over: a token rotated and then half
//! written would sign the person out).
//!
//! In the Keychain a home has a row of accounts under one service (`items`):
//! `home-<16 hex>` (the Bun server's first), `native-home-…`, then
//! `native-2-home-…` and on. An item this program isn't trusted for answers
//! -25293 or -25308 instead of a prompt, and is never its sign-in: a read
//! takes the newest item it can read, and a sign-in kept where there's none
//! clears what it can of the rest and goes to the first free account, so
//! signing in never fails on an item some other program made. That broke
//! sign-in on nightly-138/139 (Dec 16): the Bun server, running as
//! `Resources/edit`, had made `native-home-…`, the window that serves now
//! (`edit-window`, another identifier) couldn't read or delete it, and only
//! `home-…` was passed over. New items trust both of Edit.app's programs
//! (mac_media.m), so it can't happen between them again.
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

use crate::fields::Fields as _;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};

use parking_lot::Mutex;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// The Keychain item's service.
pub const SERVICE: &str = "Edit (accounts.spheceo.com)";
/// What a Keychain item holds once signed out where an older item couldn't be removed.
#[cfg(any(target_os = "macos", test))]
const SIGNED_OUT: &str = "!";
/// Where this home's sign-in file was put with `EDIT_KEYCHAIN_FILE`, kept beside it.
pub const WHERE: &str = "sign-in.where";
/// The team that signs Edit's releases (update.ts `EDIT_TEAM`).
pub const EDIT_TEAM: &str = "5PLDN9BDV4";

/// The account a home's secret is kept under: `home-` and the first 16 hex digits of its path's sha256.
pub fn account(home: &Path) -> String {
    let digest = Sha256::digest(home.to_string_lossy().as_bytes());
    let hex: String = crate::ids::hex(&digest);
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
    crate::files::optional_json::<Map<String, Value>>(path).unwrap_or_default()
}

/// Written beside and renamed over, readable only by this user.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    crate::files::ensure_parent(path)?;
    let mut options = std::fs::File::options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    edit_engine::util::write_with(path, &mut options, |file| file.write_all(bytes))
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
    crate::reject_if(!valid_token(value), "invalid refresh token")?;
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
            if values.string(&key) != Some(expected) {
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

/// A home's Keychain accounts, as `items` walks them, and how many there may be.
#[cfg(any(target_os = "macos", test))]
fn accounts(home: &Path) -> Vec<String> {
    const ACCOUNTS: usize = 8;
    let original = account(home);
    let mut all = vec![original.clone(), format!("native-{original}")];
    all.extend((2..ACCOUNTS).map(|number| format!("native-{number}-{original}")));
    all
}

/// Which of a home's Keychain items is its sign-in (the module's comment), over any store of items: the Keychain's
/// (`mac`) or the tests' own.
#[cfg(any(target_os = "macos", test))]
mod items {
    use super::SIGNED_OUT;

    /// A store of items, one per account, answering OSStatus codes.
    pub trait Items {
        /// What the item holds and when it last changed (seconds since 1970), `None` with no item.
        fn get(&self, account: &str) -> Result<Option<(String, f64)>, i32>;
        /// Kept in place, or a new item.
        fn set(&self, account: &str, value: &str) -> Result<(), i32>;
        /// Gone (none there is fine).
        fn delete(&self, account: &str) -> Result<(), i32>;
    }

    enum Found {
        Missing,
        Kept(String, f64),
        /// Some other program's (or not text): never this program's sign-in.
        Unusable,
    }

    /// An answer that is the item's alone, not the Keychain's: errSecAuthFailed and errSecInteractionNotAllowed (this
    /// program isn't trusted for it), errSecDecode and errSecBufferTooSmall (it holds no token).
    fn unusable(status: i32) -> bool {
        matches!(status, -25293 | -25308 | -26275 | -25301)
    }

    /// Each account and what's there for this program.
    fn look<'a>(
        items: &impl Items,
        accounts: &'a [String],
    ) -> Result<Vec<(&'a str, Found)>, String> {
        accounts
            .iter()
            .map(|account| match items.get(account) {
                Ok(None) => Ok((account.as_str(), Found::Missing)),
                Ok(Some((value, modified))) => Ok((account.as_str(), Found::Kept(value, modified))),
                Err(status) if unusable(status) => Ok((account.as_str(), Found::Unusable)),
                Err(status) => Err(format!("the Keychain couldn't read the sign-in ({status})")),
            })
            .collect()
    }

    /// The newest item this program reads (the later account on a tie): its account and what it holds.
    fn newest<'a>(found: &'a [(&'a str, Found)]) -> Option<(&'a str, &'a str)> {
        found
            .iter()
            .enumerate()
            .filter_map(|(at, (account, one))| match one {
                Found::Kept(value, modified) => Some((at, *modified, *account, value.as_str())),
                _ => None,
            })
            .max_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)))
            .map(|(_, _, account, value)| (account, value))
    }

    pub fn read(items: &impl Items, accounts: &[String]) -> Result<Option<String>, String> {
        let found = look(items, accounts)?;
        Ok(newest(&found)
            .map(|(_, value)| value)
            .filter(|value| *value != SIGNED_OUT)
            .map(str::to_owned))
    }

    /// Keeps `value` in the newest item this program reads, else at the first free account once what can be is
    /// cleared, the next one if that fails; the older items it reads go.
    pub fn write(items: &impl Items, accounts: &[String], value: &str) -> Result<(), String> {
        let mut found = look(items, accounts)?;
        let newest = newest(&found).map(|(account, _)| account.to_owned());
        if newest.is_none() {
            for (account, one) in &mut found {
                // One that can't be deleted (errSecInvalidOwnerEdit) stays, passed over.
                if matches!(one, Found::Unusable) && items.delete(account).is_ok() {
                    *one = Found::Missing;
                }
            }
        }
        let free = found
            .iter()
            .filter(|(_, one)| matches!(one, Found::Missing))
            .map(|(account, _)| (*account).to_owned());
        let mut failed = None;
        for at in newest.into_iter().chain(free) {
            match items.set(&at, value) {
                Ok(()) => {
                    for (account, one) in &found {
                        if *account != at && matches!(one, Found::Kept(..)) {
                            items.delete(account).ok();
                        }
                    }
                    return Ok(());
                }
                Err(status) => failed = Some(status),
            }
        }
        Err(match failed {
            Some(status) => format!("the Keychain couldn't save the sign-in ({status})"),
            None => {
                "the Keychain couldn't save the sign-in: every item for it is another program's"
                    .to_owned()
            }
        })
    }

    /// Deletes every item it can; with one left that it can't read, a newer sign-out marker, so a program that can
    /// read that one is signed out too.
    pub fn clear(items: &impl Items, accounts: &[String]) -> Result<(), String> {
        let mut left = false;
        for (account, one) in look(items, accounts)? {
            let gone = match one {
                Found::Missing => true,
                Found::Kept(..) => {
                    items.delete(account).is_ok() || items.set(account, SIGNED_OUT).is_ok()
                }
                Found::Unusable => items.delete(account).is_ok(),
            };
            left |= !gone;
        }
        if left {
            write(items, accounts, SIGNED_OUT)
                .map_err(|error| error.replace("save the sign-in", "clear the sign-in"))?;
        }
        Ok(())
    }
}

/// The macOS Keychain (edit-engine's Security.framework calls), for builds signed by Edit's team.
#[cfg(target_os = "macos")]
mod mac {
    use std::path::{Path, PathBuf};

    use edit_engine::mac_media::{keychain_delete, keychain_get, keychain_set};

    use super::items::{self, Items};
    use super::{accounts, SERVICE};

    /// The login keychain, its new items trusting both of Edit.app's programs.
    struct Keychain {
        programs: Vec<PathBuf>,
    }

    impl Keychain {
        fn new() -> Self {
            Keychain {
                programs: programs(),
            }
        }
    }

    /// Edit.app's programs besides this one's own: the app (the window, which serves) and `Resources/edit` (the
    /// `edit` command, and the Bun server's program before it), from either. None outside an app.
    fn programs() -> Vec<PathBuf> {
        let Ok(exe) = std::env::current_exe().and_then(std::fs::canonicalize) else {
            return Vec::new();
        };
        let Some(app) = exe
            .ancestors()
            .find(|dir| dir.extension().is_some_and(|ext| ext == "app"))
        else {
            return Vec::new();
        };
        // The window is the app itself; this program is trusted already.
        let mine = if exe.starts_with(app.join("Contents/MacOS")) {
            app.to_path_buf()
        } else {
            exe.clone()
        };
        [app.to_path_buf(), app.join("Contents/Resources/edit")]
            .into_iter()
            .filter(|path| *path != mine && path.exists())
            .collect()
    }

    impl Items for Keychain {
        fn get(&self, account: &str) -> Result<Option<(String, f64)>, i32> {
            keychain_get(SERVICE, account)
        }

        fn set(&self, account: &str, value: &str) -> Result<(), i32> {
            let programs: Vec<&Path> = self.programs.iter().map(PathBuf::as_path).collect();
            keychain_set(SERVICE, account, value, &programs)
        }

        fn delete(&self, account: &str) -> Result<(), i32> {
            keychain_delete(SERVICE, account)
        }
    }

    pub fn get(home: &Path) -> Result<Option<String>, String> {
        items::read(&Keychain::new(), &accounts(home))
    }

    pub fn set(home: &Path, value: &str) -> Result<(), String> {
        items::write(&Keychain::new(), &accounts(home), value)
    }

    pub fn remove(home: &Path) -> Result<(), String> {
        items::clear(&Keychain::new(), &accounts(home))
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

    #[cfg(unix)]
    #[test]
    fn a_leftover_file_cannot_receive_another_sign_in() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("sign-in.json");
        let leftover = home
            .path()
            .join(format!("sign-in.json.{}.next", std::process::id()));
        std::fs::write(&leftover, b"busy").unwrap();
        write_private(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&leftover).unwrap(), b"busy");
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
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

    /// A store of Keychain items for the fall-over (`items`): each item another program's (its status on a read)
    /// or this one's, deletable or not; every write a second later than the last.
    #[derive(Default)]
    struct Fake {
        items: std::cell::RefCell<HashMap<String, FakeItem>>,
        clock: std::cell::Cell<f64>,
        failing: Option<i32>,
    }

    struct FakeItem {
        value: String,
        modified: f64,
        refused: Option<i32>,
        deletable: bool,
    }

    impl Fake {
        fn put(&self, account: &str, value: &str, refused: Option<i32>, deletable: bool) {
            self.clock.set(self.clock.get() + 1.0);
            let item = FakeItem {
                value: value.to_owned(),
                modified: self.clock.get(),
                refused,
                deletable,
            };
            self.items.borrow_mut().insert(account.to_owned(), item);
        }

        fn has(&self, account: &str) -> bool {
            self.items.borrow().contains_key(account)
        }
    }

    impl items::Items for Fake {
        fn get(&self, account: &str) -> Result<Option<(String, f64)>, i32> {
            if let Some(status) = self.failing {
                return Err(status);
            }
            match self.items.borrow().get(account) {
                None => Ok(None),
                Some(item) => match item.refused {
                    Some(status) => Err(status),
                    None => Ok(Some((item.value.clone(), item.modified))),
                },
            }
        }

        fn set(&self, account: &str, value: &str) -> Result<(), i32> {
            if self
                .items
                .borrow()
                .get(account)
                .is_some_and(|item| item.refused.is_some())
            {
                // An update to an item this program isn't trusted for only ever breaks it (seen on a Mac): never made.
                panic!("{account} is another program's");
            }
            self.put(account, value, None, true);
            Ok(())
        }

        fn delete(&self, account: &str) -> Result<(), i32> {
            let mut items = self.items.borrow_mut();
            match items.get(account) {
                Some(item) if !item.deletable => Err(-25244),
                _ => {
                    items.remove(account);
                    Ok(())
                }
            }
        }
    }

    #[test]
    fn a_sign_in_passes_over_items_another_program_made() {
        // nightly-139 (Dec 16): the Bun server's `home-…` and its `native-home-…`, neither readable nor deletable.
        let home = Path::new("/Users/someone/.edit");
        let all = accounts(home);
        let fake = Fake::default();
        fake.put(&all[0], "bun-token-0001", Some(-25308), false);
        fake.put(&all[1], "bun-token-0002", Some(-25293), false);
        assert_eq!(items::read(&fake, &all).unwrap(), None);
        items::write(&fake, &all, "rust-token-001").unwrap();
        assert_eq!(all[2], format!("native-2-{}", account(home)));
        assert!(fake.has(&all[2]));
        assert_eq!(
            items::read(&fake, &all).unwrap().as_deref(),
            Some("rust-token-001")
        );
        // A refresh rotates it in place.
        items::write(&fake, &all, "rust-token-002").unwrap();
        assert_eq!(
            items::read(&fake, &all).unwrap().as_deref(),
            Some("rust-token-002")
        );
        assert_eq!(fake.items.borrow().len(), 3);
    }

    #[test]
    fn an_item_another_program_made_goes_when_it_can() {
        let all = accounts(Path::new("/h"));
        let fake = Fake::default();
        fake.put(&all[1], "bun-token-0002", Some(-25293), true);
        items::write(&fake, &all, "rust-token-001").unwrap();
        assert!(!fake.has(&all[1]));
        assert!(fake.has(&all[0]));
        assert_eq!(
            items::read(&fake, &all).unwrap().as_deref(),
            Some("rust-token-001")
        );
    }

    #[test]
    fn the_newest_readable_item_wins_and_the_older_ones_go() {
        let all = accounts(Path::new("/h"));
        let fake = Fake::default();
        fake.put(&all[3], "older-token-1", None, true);
        fake.put(&all[0], "newer-token-1", None, true);
        fake.put(&all[1], "hidden-token-1", Some(-25293), false);
        assert_eq!(
            items::read(&fake, &all).unwrap().as_deref(),
            Some("newer-token-1")
        );
        items::write(&fake, &all, "rotated-token").unwrap();
        assert!(!fake.has(&all[3]));
        assert_eq!(
            items::read(&fake, &all).unwrap().as_deref(),
            Some("rotated-token")
        );
    }

    #[test]
    fn signing_out_hides_what_it_cannot_delete() {
        let all = accounts(Path::new("/h"));
        let fake = Fake::default();
        fake.put(&all[0], "bun-token-0001", Some(-25293), false);
        items::write(&fake, &all, "rust-token-001").unwrap();
        items::clear(&fake, &all).unwrap();
        assert_eq!(items::read(&fake, &all).unwrap(), None);
        // The marker is newer than the item left, for a program that can read that one.
        let marker = fake
            .items
            .borrow()
            .values()
            .filter(|item| item.value == SIGNED_OUT)
            .map(|item| item.modified)
            .next();
        assert!(marker > Some(1.0));
        items::write(&fake, &all, "rust-token-002").unwrap();
        assert_eq!(
            items::read(&fake, &all).unwrap().as_deref(),
            Some("rust-token-002")
        );
        // With nothing left behind, signing out leaves nothing at all.
        let clean = Fake::default();
        items::write(&clean, &all, "rust-token-003").unwrap();
        items::clear(&clean, &all).unwrap();
        assert!(clean.items.borrow().is_empty());
    }

    #[test]
    fn a_keychain_that_fails_says_so_and_a_full_row_is_an_error() {
        let all = accounts(Path::new("/h"));
        let broken = Fake {
            failing: Some(-25291),
            ..Fake::default()
        };
        assert!(items::read(&broken, &all).unwrap_err().contains("-25291"));
        assert!(items::write(&broken, &all, "rust-token-001").is_err());
        let full = Fake::default();
        for account in &all {
            full.put(account, "bun-token-0001", Some(-25293), false);
        }
        assert_eq!(items::read(&full, &all).unwrap(), None);
        assert!(items::write(&full, &all, "rust-token-001")
            .unwrap_err()
            .contains("another program's"));
    }

    #[test]
    fn temporary_folders_are_never_remembered() {
        assert!(temporary(&std::env::temp_dir().join("x")));
        assert!(!temporary(Path::new("/home/someone/.edit/sign-in.json")));
    }
}
