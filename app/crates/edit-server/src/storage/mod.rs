//! An optional data drive. Leave the app, credentials, logs, jobs and this computer's identity on
//! the local disk. Never treat an empty mount point or a replacement with the same name as the drive.
//! With a move pending or a missing drive, only the control plane runs. A restart returns to the
//! regular workers and job recovery after the drive has been checked.

mod migration;
#[cfg(all(test, unix))]
mod tests;

use crate::{cache_cleanup::disk_space, drives, update, App, ResultMessage};
use migration::{Journal, Phase};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::io::{self, Error};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};
use std::time::Duration;

/// Owned trees only. User-supplied references outside them remain references.
const FOLDERS: &[&str] = &[
    "projects",
    "media",
    "cache",
    "exports",
    "export-maps",
    "uploads",
    "script",
    "research",
    "reviews",
    "voice",
    "library",
    "sfx",
];
const MARK: &str = ".edit-volume";
const INTERNAL: &str = "internal";
const AWAY: &str =
    "Storage paused. Reconnect the selected Edit drive. No work will be saved to another disk.";

/// The name to save for `real`: a file in a folder Edit moved goes by its place in the data folder, which outlasts
/// the next move. Its place on the drive doesn't. A link someone made themselves is left as they made it.
pub(crate) fn stable(home: &Path, real: PathBuf) -> PathBuf {
    let named = FOLDERS.iter().find_map(|area| {
        let name = home.join(area);
        let at = fs::read_link(&name).ok()?;
        let folder = at.parent()?.file_name()?.to_str()?;
        folder.strip_prefix("Edit-").filter(|id| id.len() == 32)?;
        let rest = real.strip_prefix(&at).ok()?;
        Some(if rest.as_os_str().is_empty() {
            name
        } else {
            name.join(rest)
        })
    });
    named.unwrap_or(real)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Location {
    root: PathBuf,
    id: String,
    proof: String,
}
impl Location {
    fn reserve(root: &Path) -> io::Result<Self> {
        let mut random = [0; 32];
        getrandom::fill(&mut random).map_err(|_| Error::other("could not identify this drive"))?;
        let (id, proof) = random.split_at(16);
        let loc = Self {
            root: root.to_path_buf(),
            id: crate::ids::hex(id),
            proof: crate::ids::hex(proof),
        };
        let dir = loc.folder();
        let mut make = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            make.mode(0o700);
        }
        make.create(&dir)?;
        crate::files::write_atomic(&dir.join(MARK), loc.proof.as_bytes())?;
        Ok(loc)
    }
    fn folder(&self) -> PathBuf {
        self.root.join(format!("Edit-{}", self.id))
    }
    fn require(&self, home: &Path) -> io::Result<PathBuf> {
        let dir = self.folder();
        if self.id.len() != 32
            || !self.id.bytes().all(|ch| ch.is_ascii_hexdigit())
            || (self.root != home && !self.root.is_absolute())
            || dir.canonicalize().as_deref().ok() != Some(dir.as_path())
            || !dir.join(MARK).symlink_metadata()?.is_file()
            || fs::read(dir.join(MARK))? != self.proof.as_bytes()
        {
            return Err(Error::other(AWAY));
        }
        Ok(dir)
    }
    fn check_links(&self, home: &Path) -> io::Result<()> {
        let root = self.require(home)?;
        for name in FOLDERS {
            if fs::read_link(home.join(name))? != root.join(name)
                || !root.join(name).symlink_metadata()?.is_dir()
            {
                return Err(Error::other(
                    "a storage directory no longer belongs to Edit",
                ));
            }
        }
        Ok(())
    }
    fn online(&self, home: &Path, links: bool) -> bool {
        let (this, home) = (self.clone(), home.to_path_buf());
        drives::file_blocking(&self.root, move |_| {
            if links {
                this.check_links(&home)
            } else {
                this.require(&home).map(drop)
            }
        })
        .is_ok()
    }
    fn label(&self, home: &Path) -> String {
        if self.root == home {
            "Internal".to_owned()
        } else {
            label(&self.root)
        }
    }
}

fn label(root: &Path) -> String {
    root.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// Only offer an actual mounted filesystem, never a symlink or a leftover directory on the boot disk.
#[cfg(unix)]
fn volume(root: &Path, internal: u64) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = root.symlink_metadata().ok()?;
    if !meta.is_dir()
        || meta.dev() == internal
        || meta.dev() == root.parent()?.metadata().ok()?.dev()
        || root.canonicalize().ok()? != root
        || meta.permissions().readonly()
    {
        return None;
    }
    let key = format!("{}:{}:{}", root.to_str()?, meta.dev(), meta.ino());
    Some(format!("{:016x}", crate::wyhash::hash(key.as_bytes())))
}
#[cfg(not(unix))]
fn volume(_: &Path, _: u64) -> Option<String> {
    None
}

struct Disk {
    root: PathBuf,
    key: String,
    name: String,
    free: u64,
    total: u64,
}
impl Disk {
    fn reserve(&self, home: &Path) -> io::Result<Location> {
        if self.key == INTERNAL {
            return Location::reserve(home);
        }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(unix)]
        let internal = home.metadata()?.dev();
        #[cfg(not(unix))]
        let internal = 0;
        // The disk may have disappeared since listing or while creating the destination.
        let verify = || {
            if volume(&self.root, internal).as_ref() != Some(&self.key) {
                return Err(Error::other(AWAY));
            }
            Ok(())
        };
        verify()?;
        let to = Location::reserve(&self.root)?;
        verify()?;
        to.require(home)?;
        Ok(to)
    }
}

async fn disks(home: &Path) -> io::Result<Vec<Disk>> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    #[cfg(unix)]
    let internal = home.metadata()?.dev();
    #[cfg(not(unix))]
    let internal = 0;
    let mut out = Vec::new();
    let (free, total) = disk_space(home).unwrap_or_default();
    out.push(Disk {
        root: home.to_owned(),
        key: INTERNAL.into(),
        name: "Internal".into(),
        free,
        total,
    });
    let mut scan = tokio::task::JoinSet::new();
    for root in drives::mounted().await {
        scan.spawn(async move {
            drives::file(&root, move |at| {
                let key = volume(at, internal).ok_or(io::ErrorKind::NotFound)?;
                let (free, total) = disk_space(at).ok_or(io::ErrorKind::NotFound)?;
                Ok(Disk {
                    root: at.to_owned(),
                    key,
                    name: label(at),
                    free,
                    total,
                })
            })
            .await
        });
    }
    while let Some(answer) = scan.join_next().await {
        if let Ok(Ok(disk)) = answer {
            out.push(disk);
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

pub(crate) struct Storage {
    home: PathBuf,
    journal: Mutex<Journal>,
    message: Mutex<Option<String>>,
    moving: AtomicBool,
    copied: AtomicU64,
    changing: tokio::sync::Mutex<()>,
}
/// What a try at a pending move came to.
#[derive(Debug, PartialEq, Eq)]
enum Went {
    Moved,
    /// Its drive went, or a step failed for the first times: look again in a moment.
    Waiting,
    Stopped,
}
/// Tries of one step with both drives there, before it waits for the person.
const TRIES: u8 = 3;

impl Storage {
    /// Carries the move in `journal` on, from the step on the disk. A drive unplugged on the way isn't a failure: the
    /// move goes on by itself once it's back.
    fn carry_on(&self, journal: &mut Journal, tries: &mut u8) -> Went {
        self.moving.store(true, Ordering::Release);
        self.copied.store(0, Ordering::Relaxed);
        *self.message.lock() =
            Some("Moving and verifying Edit's files. Keep both drives connected.".into());
        let mut failed = None;
        while failed.is_none() && journal.moving.is_some() {
            failed = journal.advance(&self.home, &self.copied).err();
            if failed.is_none() {
                *self.journal.lock() = journal.clone();
            }
        }
        self.moving.store(false, Ordering::Release);
        let Some(error) = failed else {
            return Went::Moved;
        };
        if let Ok(saved) = Journal::load(&self.home) {
            *journal = saved;
        }
        if !self.drives_there(journal) {
            *tries = 0;
            *self.message.lock() = Some(AWAY.into());
            return Went::Waiting;
        }
        *tries += 1;
        *self.message.lock() = Some(format!(
            "Storage move paused: {error}. Check the drives and retry."
        ));
        if *tries < TRIES {
            Went::Waiting
        } else {
            Went::Stopped
        }
    }

    /// Whether the drive in use and the one being moved to both answer as themselves.
    fn drives_there(&self, journal: &Journal) -> bool {
        let moving = journal.moving.as_ref();
        journal
            .active
            .as_ref()
            .is_none_or(|disk| disk.online(&self.home, moving.is_none()))
            && moving.is_none_or(|one| one.to.online(&self.home, false))
    }

    pub fn open(home: &Path) -> io::Result<Self> {
        let home = home.canonicalize()?;
        let journal = Journal::load(&home)?;
        let message = if journal.moving.is_some() {
            Some("Preparing to move Edit's files.".to_owned())
        } else if let Some(disk) = &journal.active {
            if disk.root != home {
                drives::register(&home, &disk.root, FOLDERS);
            }
            (!disk.online(&home, true)).then(|| AWAY.to_owned())
        } else {
            None
        };
        Ok(Self {
            home,
            journal: Mutex::new(journal),
            message: Mutex::new(message),
            moving: AtomicBool::new(false),
            copied: AtomicU64::new(0),
            changing: tokio::sync::Mutex::new(()),
        })
    }
    pub fn pause(&self) -> Option<String> {
        self.message.lock().clone()
    }

    pub async fn report(&self) -> io::Result<Value> {
        let j = self.journal.lock().clone();
        let disks = disks(&self.home).await?;
        let selected = j
            .active
            .as_ref()
            .map_or(self.home.as_path(), |d| d.root.as_path());
        let connected = if let Some(disk) = j.active.clone() {
            let home = self.home.clone();
            drives::file(&disk.root.clone(), move |_| disk.require(&home))
                .await
                .is_ok()
        } else {
            true
        };
        let free = disks
            .iter()
            .find(|disk| disk.root == selected && connected)
            .map(|disk| disk.free);
        let rows: Vec<_> = disks.iter().map(|disk| {
            json!({
                "id": disk.key, "name":disk.name, "external":disk.key!=INTERNAL,
                "free":disk.free, "total":disk.total, "selected":disk.root==selected && connected,
            })
        }).collect();
        Ok(json!({
            "drives":rows, "selected":j.active.as_ref().map_or("Internal".to_owned(),|d|d.label(&self.home)),
            "connected":connected, "free":free,"paused":self.pause(),
            "moving_to":j.moving.as_ref().map(|m|m.to.label(&self.home)),"copied":self.copied.load(Ordering::Relaxed),
            "can_cancel":j.moving.as_ref().is_some_and(|m|m.phase==Phase::Copy)&&!self.moving.load(Ordering::Acquire)
        }))
    }
}

pub(crate) async fn select(app: &Arc<App>, key: &str) -> Result<Value, String> {
    let storage = &app.storage;
    let _held = storage
        .changing
        .try_lock()
        .map_err(|_| "already choosing storage")?;
    if storage.moving.load(Ordering::Acquire) || update::restarting() {
        return Err("a storage move or restart is under way".into());
    }
    let mut journal = storage.journal.lock().clone();
    if journal.moving.is_some() {
        match key {
            "cancel" => journal.cancel(&storage.home).or_message()?,
            "retry" => {}
            _ => return Err(
                "A move is pending. Reconnect its drive and retry, or cancel before files switch."
                    .into(),
            ),
        }
    } else {
        if storage.pause().is_some() {
            return Err(AWAY.into());
        }
        let disk = disks(&storage.home)
            .await
            .or_message()?
            .into_iter()
            .find(|d| d.key == key)
            .ok_or("choose a connected drive from list_drives")?;
        if journal.active.as_ref().map_or(&storage.home, |d| &d.root) == &disk.root {
            return Ok(json!({"now":"Already using this drive."}));
        }
        let home = storage.home.clone();
        let app = Arc::clone(app);
        journal = crate::blocking(move || {
            let idle = || {
                let busy = crate::remote_actions::busy_with(&app);
                if busy.is_empty() {
                    Ok(())
                } else {
                    Err(format!(
                        "Wait for {} to finish before moving storage.",
                        busy.join(", ")
                    ))
                }
            };
            idle()?;
            update::restart_program().or_message()?;
            let to = disk.reserve(&home).or_message()?;
            if let Err(error) = journal.begin(&home, to.clone(), disk.free) {
                if journal.moving.is_none() && to.require(&home).is_ok() {
                    let _ = fs::remove_file(to.folder().join(MARK));
                    let _ = fs::remove_dir(to.folder());
                }
                return Err(error.to_string());
            }
            // Checking the size of the media folder may have taken a while.
            if let Err(reason) = idle() {
                journal.cancel(&home).or_message()?;
                return Err(reason);
            }
            Ok(journal)
        })
        .await??;
    }
    *storage.journal.lock() = journal;
    *storage.message.lock() = Some("Restarting Edit to change storage.".into());
    update::restart_soon(app, Duration::from_secs(2), "changing Edit's storage");
    Ok(
        json!({"now":"Edit is restarting. Check list_drives for progress and wait for the selected drive to be ready."}),
    )
}

/// Only a fresh process runs a migration. No job may still have a file open on the old disk.
pub(crate) fn start(app: &Arc<App>) {
    let mut j = app.storage.journal.lock().clone();
    let moving = j.moving.is_some();
    if j.active.is_none() && !moving {
        return;
    }
    let weak = Arc::downgrade(app);
    let waiting = app.storage.pause().is_some();
    let mut tries = 0;
    crate::spawn_blocking(move || loop {
        let Some(app) = weak.upgrade() else { return };
        if update::restarting() {
            return;
        }
        let s = &app.storage;
        if !s.drives_there(&j) {
            *s.message.lock() = Some(AWAY.into());
            if !waiting {
                update::restart_soon(&app, Duration::ZERO, "storage drive disconnected");
                return;
            }
        } else if moving {
            // Held while someone retries or cancels: look again once they have.
            if let Ok(_held) = s.changing.try_lock() {
                if s.journal.lock().moving.is_none() {
                    return;
                }
                match s.carry_on(&mut j, &mut tries) {
                    Went::Moved => {
                        update::restart_soon(&app, Duration::ZERO, "storage move complete");
                        return;
                    }
                    Went::Waiting => {}
                    Went::Stopped => return,
                }
            }
        } else if waiting {
            update::restart_soon(&app, Duration::ZERO, "storage drive reconnected");
            return;
        }
        drop(app);
        std::thread::sleep(Duration::from_secs(2));
    });
}
