//! How many files the process may hold open. A Mac app started from the Dock gets
//! launchd's soft limit of 256, and Edit sits near 200 at rest (WebKit, Metal, its
//! footage readers, sockets). An export's sound mix opens every sound of each chunk at
//! once, and chunks run in parallel; map tiles, FFmpeg and Chrome take more. Past 256
//! every open fails with "Too many open files": FFmpeg reads as missing, effects and
//! exports fail, and saves stop (Mathias's Mac, Dec 21). The hard limit is the
//! system's to give, so the soft limit is raised to it once, before anything starts,
//! and every child (FFmpeg, Chrome, Claude Code) inherits it.

/// The most asked for: far past anything Edit holds, and within every system's per-process cap.
const WANTED: u64 = 65_536;

/// Raises the soft limit toward the hard one: `(before, after)`, or `None` where it can't be read.
#[cfg(unix)]
pub fn raise() -> Option<(u64, u64)> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit writes only the struct it is given.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) } != 0 {
        return None;
    }
    let before: u64 = limit.rlim_cur;
    // macOS refuses more than kern.maxfilesperproc, even under an unlimited hard limit.
    let target = WANTED
        .min(limit.rlim_max)
        .min(per_process_most().unwrap_or(u64::MAX));
    if target <= before {
        return Some((before, before));
    }
    limit.rlim_cur = target;
    // SAFETY: setrlimit reads only the struct it is given.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) } != 0 {
        return Some((before, before));
    }
    Some((before, target))
}

#[cfg(not(unix))]
pub fn raise() -> Option<(u64, u64)> {
    None
}

#[cfg(all(unix, not(target_os = "macos")))]
fn per_process_most() -> Option<u64> {
    None
}

#[cfg(target_os = "macos")]
fn per_process_most() -> Option<u64> {
    let mut most: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    // SAFETY: the name is NUL-terminated and the output is an int of the size given.
    let found = unsafe {
        libc::sysctlbyname(
            c"kern.maxfilesperproc".as_ptr(),
            (&raw mut most).cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (found == 0 && most > 0).then(|| u64::try_from(most).unwrap_or(0))
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn the_soft_limit_rises_and_never_falls() {
        let (before, after) = super::raise().unwrap_or_default();
        assert!(after >= before);
        let (again, kept) = super::raise().unwrap_or_default();
        assert_eq!((again, kept), (after, after));
    }
}
