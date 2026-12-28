//! A storage move runs with the project workers stopped. First copy and compare every file, and
//! flush the drive once: flushing each file took a hard disk up to 1.8 s, hours for a full data
//! folder with Edit paused. Until that flush a power cut can leave a copy short, so a copy that
//! doesn't match is made again. Then install stable links at the old names so saved timelines, pins and jobs still
//! work. Only remove the previous copy after all the links and the journal are durable.
//! Repeating any step after a crash must be safe. The journal and credentials stay local.

use std::fs::{self, File, FileTimes};
use std::io::{self, Error, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::{Location, FOLDERS};
use crate::{exports, files::write_atomic};
use serde::{Deserialize, Serialize};

const FILE: &str = "storage-drive.json";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Journal {
    pub active: Option<Location>,
    pub moving: Option<Move>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Move {
    pub to: Location,
    pub phase: Phase,
    /// Exports outside the data directory. Never take ownership of a user's saved files.
    exports: Vec<Export>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) enum Phase {
    Copy,
    Install,
    Cleanup,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Export {
    record: exports::ExportRecord,
    name: String,
}

fn sync(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    Ok(())
}

/// Puts everything written under `root` on its drive.
fn flush(root: &Path) -> io::Result<()> {
    if flush_drive(root) {
        return Ok(());
    }
    // A filesystem that can't be flushed whole: each file on its own.
    if root.symlink_metadata()?.is_dir() {
        for entry in fs::read_dir(root)? {
            flush(&entry?.path())?;
        }
    } else if root.is_symlink() {
        return Ok(());
    }
    sync(root)
}

#[cfg(target_os = "linux")]
fn flush_drive(root: &Path) -> bool {
    use std::os::fd::AsRawFd;
    // SAFETY: syncfs only reads the descriptor, open until it returns.
    File::open(root).is_ok_and(|at| unsafe { libc::syncfs(at.as_raw_fd()) } == 0)
}

#[cfg(target_os = "macos")]
fn flush_drive(root: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        /// <unistd.h>: 0, or what went wrong.
        fn sync_volume_np(path: *const libc::c_char, flags: libc::c_int) -> libc::c_int;
    }
    /// SYNC_VOLUME_FULLSYNC (past the drive's own cache) and SYNC_VOLUME_WAIT.
    const FULL_AND_WAIT: libc::c_int = 0x01 | 0x02;
    std::ffi::CString::new(root.as_os_str().as_bytes())
        // SAFETY: `path` is a NUL-terminated string that outlives the call.
        .is_ok_and(|path| unsafe { sync_volume_np(path.as_ptr(), FULL_AND_WAIT) } == 0)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn flush_drive(_: &Path) -> bool {
    false
}

/// A `._name` file: what macOS keeps beside a file on a drive that can't hold its attributes (exFAT). It comes and
/// goes with that file, so it's never carried to the next drive.
fn sidecar(path: &Path) -> bool {
    let mut magic = [0; 4];
    path.file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("._"))
        && input(path).is_ok_and(|mut file| file.read_exact(&mut magic).is_ok())
        && magic == [0, 5, 0x16, 7]
}

fn bytes(path: &Path) -> io::Result<u64> {
    let meta = path.symlink_metadata()?;
    if meta.is_file() {
        return Ok(meta.len());
    }
    if meta.is_symlink() {
        return Ok(0);
    }
    fs::read_dir(path)?.try_fold(0u64, |sum, entry| {
        Ok(sum.saturating_add(bytes(&entry?.path())?))
    })
}

fn directory(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Err(e) if e.kind() == ErrorKind::AlreadyExists && path.symlink_metadata()?.is_dir() => {
            Ok(())
        }
        answer => answer,
    }
}

fn link(target: &Path, path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, path)
    }
    #[cfg(not(unix))]
    {
        Err(Error::other("moving storage requires filesystem links"))
    }
}

fn input(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::other("the source is no longer a file"));
    }
    Ok(file)
}

/// Compare contents, including the tail. File times and sizes alone are insufficient for deletion.
fn verified(old: &Path, new: &Path) -> io::Result<()> {
    let (mut a, mut b) = (input(old)?, input(new)?);
    let size = usize::try_from(a.metadata()?.len().min(256 * 1024))
        .unwrap_or(1)
        .max(1);
    let (mut left, mut right) = (vec![0; size], vec![0; size]);
    loop {
        let n = a.read(&mut left)?;
        let (chunk, _) = right.split_at_mut(n);
        b.read_exact(chunk)?;
        if left.split_at(n).0 != chunk || (n == 0 && b.read(&mut right)? != 0) {
            return Err(Error::other(
                "a copied file did not match its source; the original has been kept",
            ));
        }
        if n == 0 {
            return Ok(());
        }
    }
}

/// A cut-off cleanup can be repeated. Never recursively delete an unchecked tree.
fn reclaim(old: &Path, new: &Path) -> io::Result<()> {
    let meta = match old.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.is_dir() && new.symlink_metadata()?.is_dir() {
        for entry in fs::read_dir(old)? {
            let entry = entry?;
            reclaim(&entry.path(), &new.join(entry.file_name()))?;
        }
        return fs::remove_dir(old);
    }
    if sidecar(old) {
        // It may go by itself, as the file it belongs to does.
        let _ = fs::remove_file(old);
        return Ok(());
    }
    if meta.is_file() && new.symlink_metadata()?.is_file() {
        verified(old, new)?;
    } else if !meta.is_symlink() || fs::read_link(old)? != fs::read_link(new)? {
        return Err(Error::other(
            "a file changed after verification; the old copy has been kept",
        ));
    }
    fs::remove_file(old)
}

struct Copier<'a> {
    partial: PathBuf,
    done: &'a AtomicU64,
}

impl Copier<'_> {
    fn copy(&self, from: &Path, to: &Path) -> io::Result<()> {
        let meta = from.symlink_metadata()?;
        if meta.is_dir() {
            directory(to)?;
            for entry in fs::read_dir(from)? {
                let entry = entry?;
                if !sidecar(&entry.path()) {
                    self.copy(&entry.path(), &to.join(entry.file_name()))?;
                }
            }
            return Ok(());
        }
        // Preserve references to external originals without ever following them.
        if meta.is_symlink() {
            let target = fs::read_link(from)?;
            return if fs::read_link(to).is_ok_and(|at| at == target) {
                Ok(())
            } else {
                link(&target, to)
            };
        }
        if !meta.is_file() {
            return Err(Error::other("a special file cannot be safely moved"));
        }
        let copied = match to.symlink_metadata() {
            Ok(there) if !there.is_file() => {
                return Err(Error::other("a storage destination is no longer a file"));
            }
            // Cut short by a power cut before the flush. The original is untouched, so make it again.
            Ok(_) if verified(from, to).is_err() => {
                fs::remove_file(to)?;
                false
            }
            Ok(_) => true,
            Err(e) if e.kind() == ErrorKind::NotFound => false,
            Err(e) => return Err(e),
        };
        if !copied {
            let mut source = input(from)?;
            let mut output = File::create_new(&self.partial)?;
            io::copy(&mut source, &mut output)?;
            output.set_permissions(meta.permissions())?;
            output.set_times(FileTimes::new().set_modified(meta.modified()?))?;
            drop(output);
            fs::rename(&self.partial, to)?;
            verified(from, to)?;
        }
        self.done.fetch_add(meta.len(), Ordering::Relaxed);
        Ok(())
    }
}

impl Journal {
    pub fn load(home: &Path) -> io::Result<Self> {
        match fs::read(home.join(FILE)) {
            Ok(data) => serde_json::from_slice(&data).map_err(Error::other),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }
    fn save(&self, home: &Path) -> io::Result<()> {
        write_atomic(&home.join(FILE), &serde_json::to_vec(self)?)?;
        sync(home)
    }

    pub fn begin(&mut self, home: &Path, to: Location, available: u64) -> io::Result<()> {
        if self.moving.is_some() {
            return Err(Error::other("a storage move is already under way"));
        }
        let mut exports = Vec::new();
        let roots = crate::export_folder::export_roots(home);
        let records = exports::read_records(home);
        let mut paths = std::collections::HashMap::new();
        for record in records.values().flatten() {
            *paths.entry(&record.path).or_insert(0) += 1;
        }
        for record in records.values().flatten() {
            let path = Path::new(&record.path);
            if path.starts_with(home)
                || paths.get(&record.path) != Some(&1)
                || !roots.iter().any(|root| path.parent() == Some(root))
                || !exports::managed::edits_own(home, record)
                || path.canonicalize()? != path
            {
                continue;
            }
            let name = format!(
                "{:016x}-{}",
                crate::wyhash::hash(record.path.as_bytes()),
                path.file_name().unwrap_or_default().to_string_lossy()
            );
            exports.push(Export {
                record: record.clone(),
                name,
            });
        }
        // Include managed exports already here so their ownership stamps survive the new filesystem.
        for record in records.values().flatten() {
            let path = Path::new(&record.path);
            if path.starts_with(home.join("exports"))
                && paths.get(&record.path) == Some(&1)
                && exports::managed::edits_own(home, record)
            {
                exports.push(Export {
                    record: record.clone(),
                    name: String::new(),
                });
            }
        }
        // Count what will actually be copied, without following a link to an owner's files.
        let root = match &self.active {
            Some(active) => active.require(home)?,
            None => home.to_owned(),
        };
        let mut needed = crate::cache_cleanup::cache_floor();
        for area in FOLDERS {
            let path = root.join(area);
            if path.is_symlink() {
                return Err(Error::other(format!("Edit's {area} folder is already a link. Restore it to its normal location before moving.")));
            }
            if path.try_exists()? {
                needed = needed.saturating_add(bytes(&path)?);
            }
        }
        for one in exports.iter().filter(|e| !e.name.is_empty()) {
            needed = needed.saturating_add(bytes(Path::new(&one.record.path))?);
        }
        if available < needed {
            return Err(Error::other(format!(
                "Not enough room for Edit's files and working space. Need {} GB, have {} GB.",
                needed.div_ceil(1_000_000_000),
                available / 1_000_000_000
            )));
        }
        self.moving = Some(Move {
            to,
            phase: Phase::Copy,
            exports,
        });
        self.save(home)
    }

    pub fn cancel(&mut self, home: &Path) -> io::Result<()> {
        if self.moving.as_ref().is_none_or(|m| m.phase != Phase::Copy) {
            return Err(Error::other(
                "the move has already switched files; reconnect the drive to finish",
            ));
        }
        // Leave the staging folder on the destination alone. It may not be attached.
        self.moving = None;
        self.save(home)
    }

    /// One journal transition, with the next phase written before permitting any destructive step.
    pub fn advance(&mut self, home: &Path, done: &AtomicU64) -> io::Result<()> {
        let Some(moving) = &mut self.moving else {
            return Ok(());
        };
        let target = moving.to.require(home)?;
        if moving.exports.iter().any(|one| {
            !one.name.is_empty()
                && Path::new(&one.name).file_name() != Some(std::ffi::OsStr::new(&one.name))
        }) {
            return Err(Error::other("invalid stored export name"));
        }
        let backup = home.join(format!(".before-{}", moving.to.id));
        let source = match &self.active {
            Some(location) => location.require(home)?,
            None => home.to_owned(),
        };
        if source == target {
            return Err(Error::other("cannot move storage onto itself"));
        }
        let brought = target
            .join("exports")
            .join(format!("Previous-{}", moving.to.id));
        match moving.phase {
            Phase::Copy => {
                if let Some(old) = &self.active {
                    old.check_links(home)?;
                }
                let copy = Copier {
                    partial: target.join(".partial"),
                    done,
                };
                if copy.partial.try_exists()? {
                    fs::remove_file(&copy.partial)?;
                }
                for area in FOLDERS {
                    let original = source.join(area);
                    let dest = target.join(area);
                    if original.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
                        return Err(Error::other(format!("Edit's {area} folder is already a link. Leave it in place and restore its original location before moving.")));
                    }
                    if original.try_exists()? {
                        copy.copy(&original, &dest)?;
                    } else {
                        directory(&dest)?;
                    }
                }
                if moving.exports.iter().any(|one| !one.name.is_empty()) {
                    directory(&brought)?;
                    for one in moving.exports.iter().filter(|one| !one.name.is_empty()) {
                        copy.copy(Path::new(&one.record.path), &brought.join(&one.name))?;
                    }
                }
                flush(&target)?;
                moving.phase = Phase::Install;
            }
            Phase::Install => {
                if self.active.is_none() {
                    directory(&backup)?;
                }
                for area in FOLDERS {
                    let local = home.join(area);
                    let dest = target.join(area);
                    if !dest.symlink_metadata()?.is_dir() {
                        return Err(Error::other("a destination folder was replaced"));
                    }
                    if fs::read_link(&local).is_ok_and(|at| at == dest) {
                        continue;
                    }
                    if self.active.is_some() {
                        if fs::read_link(&local)? != source.join(area) {
                            return Err(Error::other("the current storage link changed"));
                        }
                        let next = home.join(format!(".switch-{}", moving.to.id));
                        if !fs::read_link(&next).is_ok_and(|at| at == dest) {
                            link(&dest, &next)?;
                        }
                        fs::rename(&next, &local)?;
                        sync(home)?;
                        continue;
                    } else if local.try_exists()? {
                        if !local.symlink_metadata()?.is_dir() || backup.join(area).try_exists()? {
                            return Err(Error::other(
                                "the original data folder changed while moving",
                            ));
                        }
                        fs::rename(&local, backup.join(area))?;
                        sync(&backup)?;
                    }
                    link(&dest, &local)?;
                    sync(home)?;
                }
                // Keep the old path valid for review links, old exports and existing media references.
                for one in moving.exports.iter().filter(|one| !one.name.is_empty()) {
                    let path = Path::new(&one.record.path);
                    let dest = home
                        .join(brought.strip_prefix(&target).map_err(Error::other)?)
                        .join(&one.name);
                    if fs::read_link(path).is_ok_and(|to| to == dest) {
                        continue;
                    }
                    if !exports::managed::edits_own(home, &one.record) {
                        return Err(Error::other("an export was changed during the move"));
                    }
                    verified(path, &dest)?;
                    let tmp = path.with_file_name(format!(".moving-{}", moving.to.id));
                    if !fs::read_link(&tmp).is_ok_and(|to| to == dest) {
                        link(&dest, &tmp)?;
                    }
                    fs::rename(tmp, path)?;
                    sync(path.parent().ok_or(ErrorKind::InvalidInput)?)?;
                }
                crate::drives::register(home, &moving.to.root, FOLDERS);
                if !moving.exports.is_empty() {
                    exports::managed::relocated(
                        home,
                        moving.exports.iter().map(|one| {
                            let path = if one.name.is_empty() {
                                PathBuf::from(&one.record.path)
                            } else {
                                home.join("exports")
                                    .join(format!("Previous-{}", moving.to.id))
                                    .join(&one.name)
                            };
                            (&one.record, path)
                        }),
                    )?;
                }
                crate::export_folder::use_storage(home)?;
                moving.to.check_links(home)?;
                moving.phase = Phase::Cleanup;
            }
            Phase::Cleanup => {
                moving.to.check_links(home)?;
                let old = if self.active.is_some() {
                    source
                } else {
                    backup
                };
                for area in FOLDERS {
                    reclaim(&old.join(area), &target.join(area))?;
                }
                if self.active.is_none() {
                    let _ = fs::remove_dir(&old);
                }
                self.active = Some(moving.to.clone());
                self.moving = None;
            }
        }
        self.save(home)
    }
}
