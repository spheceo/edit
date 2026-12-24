//! A file made twice without writing it twice: on a disk that can (APFS on every Mac, btrfs and XFS on Linux) the new
//! file shares the old one's blocks until either changes, whatever its size, in a millisecond and taking no room. On one
//! that can't it's copied, stopping when the export is cancelled.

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
        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".to_owned());
        }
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
}
