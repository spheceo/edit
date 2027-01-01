//! A file made twice without writing it twice: on a disk that can (APFS on every Mac, btrfs and XFS on Linux) the new
//! file shares the old one's blocks until either changes, whatever its size, in a millisecond and taking no room. On one
//! that can't it's copied, stopping when the export is cancelled. Two files already here that turn out to be the same
//! are made to share theirs too (`merge`), once every byte of them has been compared.

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// `to` as a twin of `from` that shares its blocks: false where the disk can't, with nothing left at `to`. It's a file
/// made now: a Mac gives a clone the other's date, by which caches would take it for old and let it go.
pub fn share(from: &Path, to: &Path) -> bool {
    let _ = std::fs::remove_file(to);
    let shared = twin(from, to)
        && File::options()
            .append(true)
            .open(to)
            .and_then(|file| file.set_modified(std::time::SystemTime::now()))
            .is_ok();
    if !shared {
        let _ = std::fs::remove_file(to);
    }
    shared
}

#[cfg(target_os = "macos")]
fn twin(from: &Path, to: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let (Ok(from), Ok(to)) = (
        std::ffi::CString::new(from.as_os_str().as_bytes()),
        std::ffi::CString::new(to.as_os_str().as_bytes()),
    ) else {
        return false;
    };
    // SAFETY: both are NUL-ended paths that live through the call.
    unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), 0) == 0 }
}

#[cfg(target_os = "linux")]
fn twin(from: &Path, to: &Path) -> bool {
    use std::os::fd::AsRawFd;
    let (Ok(from), Ok(to)) = (File::open(from), File::create(to)) else {
        return false;
    };
    // SAFETY: both descriptors are open through the call, which takes the one by value.
    unsafe { libc::ioctl(to.as_raw_fd(), libc::FICLONE, from.as_raw_fd()) == 0 }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn twin(_from: &Path, _to: &Path) -> bool {
    false
}

/// What became of two files looked at together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Merged {
    /// The same, and one's room is free again.
    Shared,
    Different,
    /// `other` changed or went meanwhile, has a second name, or was told not to go on.
    No,
    /// Their disk can't.
    Unable,
}

/// How much is compared between two asks whether to go on.
const COMPARED: u64 = 16 << 20;

/// `other` sharing `keep`'s blocks, when every byte of them is the same; its name, bytes and dates stay as they are.
/// Linux compares and shares inside the disk's own code, with both files held still.
#[cfg(target_os = "linux")]
pub fn merge(keep: &Path, other: &Path, go_on: &dyn Fn() -> bool) -> Merged {
    use std::os::fd::AsRawFd;
    /// linux/fs.h `file_dedupe_range` with its one `file_dedupe_range_info`.
    #[repr(C)]
    struct Range {
        from: u64,
        length: u64,
        count: u16,
        reserved: u16,
        reserved_too: u32,
        file: i64,
        at: u64,
        shared: u64,
        status: i32,
        reserved_last: u32,
    }
    const FIDEDUPERANGE: u32 = 0xc018_9436;
    let open = |path: &Path| {
        let both = File::options().read(true).write(true).open(path);
        both.or_else(|_| File::open(path))
    };
    let (Ok(keep), Ok(other)) = (File::open(keep), open(other)) else {
        return Merged::No;
    };
    let size = |file: &File| file.metadata().map(|meta| meta.len()).unwrap_or(0);
    let length = size(&keep);
    if length == 0 || length != size(&other) {
        return Merged::Different;
    }
    let mut from = 0;
    while from < length {
        if !go_on() {
            return Merged::No;
        }
        let mut range = Range {
            from,
            length: (length - from).min(COMPARED),
            count: 1,
            reserved: 0,
            reserved_too: 0,
            file: i64::from(other.as_raw_fd()),
            at: from,
            shared: 0,
            status: 0,
            reserved_last: 0,
        };
        // SAFETY: both descriptors are open through the call, and `range` is the struct it reads and writes.
        let asked = unsafe {
            libc::ioctl(
                keep.as_raw_fd(),
                FIDEDUPERANGE as _,
                std::ptr::from_mut(&mut range),
            )
        };
        match (asked, range.status) {
            (0, 0) if range.shared > 0 => from += range.shared,
            (0, 1) => return Merged::Different,
            // Some Linux filesystems accept the ioctl but report that they
            // can't share in the destination's status (EINVAL on overlayfs).
            // Stop this pass on that disk instead of reading every other pair.
            (0, error)
                if error == -libc::EOPNOTSUPP
                    || (error == -libc::EINVAL
                        && from == 0
                        && size(&keep) == length
                        && size(&other) == length) =>
            {
                return Merged::Unable;
            }
            (0, _) => return Merged::No,
            _ => return Merged::Unable,
        }
    }
    Merged::Shared
}

/// A Mac's disk can't do that by itself: a twin of `keep` is compared with `other` and takes its place in one step.
#[cfg(target_os = "macos")]
pub fn merge(keep: &Path, other: &Path, go_on: &dyn Fn() -> bool) -> Merged {
    use std::os::fd::AsRawFd;
    use std::os::macos::fs::FileTimesExt;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let seen = |path: &Path| {
        let meta = std::fs::symlink_metadata(path).ok()?;
        (meta.is_file() && meta.nlink() == 1)
            .then(|| (meta.ino(), meta.len(), meta.mtime(), meta.mtime_nsec()))
    };
    let (Some(before), Some(name)) = (seen(other), other.file_name()) else {
        return Merged::No;
    };
    let mut aside = name.to_owned();
    aside.push(format!(".partial-{}", std::process::id()));
    let aside = other.with_file_name(aside);
    let _ = std::fs::remove_file(&aside);
    if !twin(keep, &aside) {
        return Merged::Unable;
    }
    let placed = || -> std::io::Result<Merged> {
        let (one, two) = (File::open(&aside)?, File::open(other)?);
        let meta = two.metadata()?;
        if one.metadata()?.len() != meta.len() {
            return Ok(Merged::Different);
        }
        let mut left = meta.len();
        let (mut a, mut b) = (Vec::new(), Vec::new());
        while left > 0 {
            if !go_on() {
                return Ok(Merged::No);
            }
            a.clear();
            b.clear();
            (&one).take(COMPARED).read_to_end(&mut a)?;
            (&two).take(COMPARED).read_to_end(&mut b)?;
            if a.is_empty() || a != b {
                return Ok(Merged::Different);
            }
            left = left.saturating_sub(a.len() as u64);
        }
        // A twin comes with everything of `keep`'s but its name: its tags, dates and permissions are `other`'s again.
        // They can only be put on a file open for writing, which one kept read-only isn't until its last step here.
        std::fs::set_permissions(&aside, std::fs::Permissions::from_mode(0o600))?;
        let made = File::options().append(true).open(&aside)?;
        // SAFETY: both descriptors are open through the call, which takes no state.
        let tagged = unsafe {
            libc::fcopyfile(
                two.as_raw_fd(),
                made.as_raw_fd(),
                std::ptr::null_mut(),
                libc::COPYFILE_XATTR | libc::COPYFILE_ACL,
            )
        };
        if tagged != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let dates = std::fs::FileTimes::new().set_modified(meta.modified()?);
        made.set_times(dates.set_created(meta.created()?))?;
        made.set_permissions(meta.permissions())?;
        let path = |path: &Path| std::ffi::CString::new(path.as_os_str().as_bytes());
        let (from, to) = (path(&aside)?, path(other)?);
        // SAFETY: both are NUL-ended paths that live through the call.
        let swap = || unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) };
        if swap() != 0 {
            return Ok(Merged::No);
        }
        // What's aside now is what was there: written meanwhile, it goes back.
        if seen(&aside) == Some(before) {
            Ok(Merged::Shared)
        } else {
            swap();
            Ok(Merged::No)
        }
    };
    let merged = placed().unwrap_or(Merged::No);
    let _ = std::fs::remove_file(&aside);
    merged
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn merge(_keep: &Path, _other: &Path, _go_on: &dyn Fn() -> bool) -> Merged {
    Merged::Unable
}

/// `to` with everything in `from`: a twin, else a copy saying its share done.
pub fn copy(
    from: &Path,
    to: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> Result<(), String> {
    if share(from, to) {
        return Ok(());
    }
    let mut source = File::open(from).map_err(|error| error.to_string())?;
    let size = source.metadata().map_err(|error| error.to_string())?.len();
    let mut made = File::create(to).map_err(|error| error.to_string())?;
    let mut block = vec![0; 4 << 20];
    let mut done = 0_u64;
    loop {
        edit_formats::reject_if(cancel.load(Ordering::Acquire), "cancelled")?;
        let read = source.read(&mut block).map_err(|error| error.to_string())?;
        let Some(bytes) = block.get(..read).filter(|bytes| !bytes.is_empty()) else {
            break;
        };
        made.write_all(bytes).map_err(|error| error.to_string())?;
        done += bytes.len() as u64;
        progress((done as f64 / size.max(1) as f64) as f32);
    }
    if done == size {
        Ok(())
    } else {
        Err(format!("copied {done} of its {size} bytes"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_twin_has_the_same_bytes_and_a_cancelled_copy_stops() {
        let dir = std::env::temp_dir().join(format!("edit-twin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (from, to) = (dir.join("from"), dir.join("to"));
        let bytes: Vec<u8> = (0..9_000_000_u32).map(|at| at.to_le_bytes()[0]).collect();
        std::fs::write(&from, &bytes).unwrap();
        std::fs::write(&to, b"what was there before").unwrap();
        let mut last = 0.0;
        copy(&from, &to, &AtomicBool::new(false), &mut |done| last = done).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), bytes);
        if !share(&from, &to) {
            assert!((last - 1.0).abs() < 1e-6);
            assert!(!to.exists());
            let stopped = copy(&from, &to, &AtomicBool::new(true), &mut |_| {});
            assert_eq!(stopped, Err("cancelled".to_owned()));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_are_merged_only_when_every_byte_is_the_same() {
        // A disk that can share is only sometimes there to test on: `TWIN_DIR=/mnt/btrfs` names one.
        let dir = std::env::var_os("TWIN_DIR")
            .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
            .join(format!("edit-merge-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (keep, same, near) = (dir.join("keep"), dir.join("same"), dir.join("near"));
        let mut bytes: Vec<u8> = (0..40_000_123_u32)
            .map(|at| (at.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        std::fs::write(&keep, &bytes).unwrap();
        std::fs::write(&same, &bytes).unwrap();
        let date =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        File::options()
            .append(true)
            .open(&same)
            .unwrap()
            .set_modified(date)
            .unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(&near, &bytes).unwrap();
        let can = share(&keep, &dir.join("try"));
        assert!(
            can || std::env::var_os("TWIN_DIR").is_none(),
            "that disk can't share"
        );
        let expected = |merged| if can { merged } else { Merged::Unable };
        assert_eq!(merge(&keep, &near, &|| true), expected(Merged::Different));
        assert_eq!(std::fs::read(&near).unwrap(), bytes);
        assert_eq!(merge(&keep, &same, &|| false), Merged::No);
        assert_eq!(merge(&keep, &same, &|| true), expected(Merged::Shared));
        assert_eq!(std::fs::read(&same).unwrap(), std::fs::read(&keep).unwrap());
        assert_eq!(std::fs::metadata(&same).unwrap().modified().unwrap(), date);
        // Each is still its own file: one written later leaves the other alone.
        std::fs::write(&same, b"new").unwrap();
        assert_eq!(std::fs::metadata(&keep).unwrap().len(), 40_000_123);
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            3 + usize::from(can)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// On a Mac `other` is a new file afterwards: it keeps the tags, dates and permissions it had, and a read-only one
    /// is merged too.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_merged_file_keeps_its_own_tags_dates_and_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("edit-merge-tags-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let xattr = |args: &[&str], path: &Path| {
            let out = std::process::Command::new("/usr/bin/xattr")
                .args(args)
                .arg(path)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        let (keep, other) = (dir.join("keep"), dir.join("other"));
        for (path, tag) in [(&keep, "of-keep"), (&other, "of-other")] {
            std::fs::write(path, vec![7; 100_000]).unwrap();
            xattr(&["-w", &format!("com.example.{tag}"), tag], path);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let read_only = std::fs::Permissions::from_mode(0o440);
        for path in [&keep, &other] {
            std::fs::set_permissions(path, read_only.clone()).unwrap();
        }
        let before = std::fs::metadata(&other).unwrap();
        assert_eq!(merge(&keep, &other, &|| true), Merged::Shared);
        let after = std::fs::metadata(&other).unwrap();
        assert_eq!(after.permissions(), before.permissions());
        assert_eq!(after.modified().unwrap(), before.modified().unwrap());
        assert_eq!(after.created().unwrap(), before.created().unwrap());
        let tags = xattr(&[], &other);
        assert!(
            tags.contains("com.example.of-other") && !tags.contains("of-keep"),
            "{tags}"
        );
        assert!(xattr(&[], &keep).contains("com.example.of-keep"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
