//! An external disk can stop responding to stat, or answer stat and hang on
//! unlink (#74). A dedicated thread per outstanding disk operation keeps
//! those syscalls out of Tokio's shared pool and its shutdown path. Listings
//! read the last answer immediately. A job can wait for one bounded check
//! before deciding to retry. A late unlink blocks further access until it
//! actually returns, even if the mount continues to answer probes.
use parking_lot::{Condvar, Mutex};
use std::collections::HashMap;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{mpsc, Arc, LazyLock};
use std::time::{Duration, Instant};

const PROBE: Duration = Duration::from_secs(3);
const FRESH: Duration = Duration::from_secs(5);
const STALE: Duration = Duration::from_secs(15);
const REMOVAL: Duration = Duration::from_secs(10);

pub fn drive_of(path: impl AsRef<Path>) -> Option<PathBuf> {
    let mut parts = path.as_ref().components();
    if parts.next()? != Component::RootDir {
        return None;
    }
    let mut root = PathBuf::from("/");
    let mut next = || {
        let Component::Normal(name) = parts.next()? else {
            return None;
        };
        root.push(name);
        Some(name)
    };
    match next()?.to_str()? {
        "Volumes" | "mnt" => (),
        "media" => {
            next()?;
        }
        "run" if next()? == "media" => {
            next()?;
        }
        _ => return None,
    }
    next()?;
    Some(root)
}

#[derive(Default)]
struct Status {
    answer: Option<(Instant, bool)>,
    looking: Option<Instant>,
    stuck: bool,
}

#[derive(Default)]
struct Drive {
    status: Mutex<Status>,
    changed: Condvar,
    answered: tokio::sync::Notify,
    delete: Mutex<()>,
}

static DRIVES: LazyLock<Mutex<HashMap<PathBuf, Arc<Drive>>>> = LazyLock::new(Mutex::default);

fn drive(root: &Path) -> Arc<Drive> {
    DRIVES.lock().entry(root.to_owned()).or_default().clone()
}

impl Drive {
    fn check(
        self: &Arc<Self>,
        root: PathBuf,
        wait: bool,
        limit: Duration,
        look: impl FnOnce(&Path) -> bool + Send + 'static,
    ) -> bool {
        let mut state = self.status.lock();
        if state.stuck {
            return false;
        }
        let cached = state
            .answer
            .is_some_and(|(at, ok)| ok && at.elapsed() <= STALE);
        if state.answer.is_some_and(|(at, _)| at.elapsed() <= FRESH) {
            return cached;
        }
        let started = if let Some(started) = state.looking {
            started
        } else {
            let started = Instant::now();
            state.looking = Some(started);
            let disk = Arc::clone(self);
            if std::thread::Builder::new()
                .name("drive probe".into())
                .spawn(move || {
                    let ok = look(&root);
                    let mut state = disk.status.lock();
                    let previous = state.answer;
                    state.looking = None;
                    // A very late response may refer to an earlier mount.
                    state.answer = (started.elapsed() < limit).then(|| (Instant::now(), ok));
                    disk.changed.notify_all();
                    disk.answered.notify_waiters();
                    drop(state);
                    if !ok && previous.is_none_or(|(_, was)| was) {
                        crate::diag::warn(
                            "drives",
                            &format!("{} didn't answer, leaving its files alone", root.display()),
                        );
                    } else if ok && previous.is_some_and(|(_, was)| !was) {
                        crate::diag::info("drives", &format!("{} answers again", root.display()));
                    }
                })
                .is_err()
            {
                state.looking = None;
                state.answer = Some((Instant::now(), false));
                return false;
            }
            started
        };
        if !wait {
            return cached && started.elapsed() < limit;
        }
        while state.looking == Some(started) {
            let left = limit.saturating_sub(started.elapsed());
            if left.is_zero() || self.changed.wait_for(&mut state, left).timed_out() {
                return false;
            }
        }
        !state.stuck && state.answer.is_some_and(|(_, ok)| ok)
    }

    fn unlink(
        self: &Arc<Self>,
        path: PathBuf,
        limit: Duration,
        remove: impl FnOnce(&Path) -> io::Result<()> + Send + 'static,
    ) -> io::Result<()> {
        let _turn = self
            .delete
            .try_lock_for(limit)
            .ok_or(io::ErrorKind::TimedOut)?;
        if self.status.lock().stuck {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let (send, receive) = mpsc::channel();
        let disk = Arc::clone(self);
        std::thread::Builder::new()
            .name("drive removal".into())
            .spawn(move || {
                let result = remove(&path);
                let mut state = disk.status.lock();
                if state.stuck {
                    state.stuck = false;
                    state.answer = None;
                }
                let _ = send.send(result);
            })?;
        match receive.recv_timeout(limit) {
            Ok(result) => result,
            Err(_) => {
                let mut state = self.status.lock();
                // Completion and timeout can cross. The worker sends under
                // this same lock, so a finished unlink cannot leave us stuck.
                if let Ok(result) = receive.try_recv() {
                    return result;
                }
                state.stuck = true;
                crate::diag::warn("drives", "an external disk didn't finish deleting a file, leaving it alone until it does");
                Err(io::ErrorKind::TimedOut.into())
            }
        }
    }
}

fn check(path: &Path, wait: bool) -> bool {
    drive_of(path).is_none_or(|root| drive(&root).check(root, wait, PROBE, |dir| dir.is_dir()))
}

pub fn answering(path: impl AsRef<Path>) -> bool {
    check(path.as_ref(), false)
}

/// On a blocking worker, for synchronous export operations.
pub fn require_blocking(path: &Path) -> Result<(), String> {
    if check(path, true) {
        Ok(())
    } else {
        Err(format!(
            "{}: its drive didn't answer, reconnect it and try again",
            path.display()
        ))
    }
}

pub async fn settled(path: impl AsRef<Path>) -> bool {
    let Some(root) = drive_of(path) else {
        return true;
    };
    let disk = drive(&root);
    // Subscribe before checking so completion cannot slip between checking
    // and waiting. All async callers share one probe without holding any
    // workers in the blocking pool while the drive is silent.
    let changed = disk.answered.notified();
    disk.check(root, false, PROBE, |dir| dir.is_dir());
    let looking = {
        let state = disk.status.lock();
        if state.stuck {
            return false;
        }
        state.looking
    };
    if let Some(started) = looking {
        let left = PROBE.saturating_sub(started.elapsed());
        if left.is_zero() || tokio::time::timeout(left, changed).await.is_err() {
            return false;
        }
    }
    let state = disk.status.lock();
    !state.stuck
        && state
            .answer
            .is_some_and(|(at, ok)| ok && at.elapsed() <= STALE)
}

pub async fn require(path: &Path) -> Result<(), String> {
    if settled(path).await {
        Ok(())
    } else {
        Err(format!(
            "{}: its drive didn't answer, reconnect it and try again",
            path.display()
        ))
    }
}

/// Like remove_file, including NotFound, for a caller on a blocking worker.
pub fn remove_blocking(path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref();
    let Some(root) = drive_of(path) else {
        return std::fs::remove_file(path);
    };
    if !check(&root, true) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    drive(&root).unlink(path.to_owned(), REMOVAL, |path| std::fs::remove_file(path))
}

pub async fn remove(path: impl AsRef<Path>) -> bool {
    let path = path.as_ref().to_owned();
    tokio::task::spawn_blocking(move || match remove_blocking(path) {
        Ok(()) => true,
        Err(e) => e.kind() == io::ErrorKind::NotFound,
    })
    .await
    .unwrap_or(false)
}

/// Scan mount parents concurrently. A hung listing cannot hold startup or
/// shutdown. All drives share a single startup deadline.
pub async fn warm() {
    let mut holders = vec![PathBuf::from("/Volumes"), PathBuf::from("/mnt")];
    if let Some(user) = std::env::var_os("USER")
        .filter(|u| !u.is_empty() && Path::new(u).file_name() == Some(u.as_os_str()))
    {
        for base in ["/media", "/run/media"] {
            holders.push(Path::new(base).join(&user));
        }
    }
    let (done, mut finished) = tokio::sync::mpsc::unbounded_channel();
    for holder in holders {
        let done = done.clone();
        let _ = std::thread::Builder::new()
            .name("mounted drives".into())
            .spawn(move || {
                let Ok(entries) = std::fs::read_dir(holder) else {
                    return;
                };
                let mut roots = Vec::new();
                for entry in entries.flatten() {
                    let root = entry.path();
                    if drive_of(&root).as_ref() == Some(&root) {
                        answering(&root);
                        roots.push(root);
                    }
                }
                for root in roots {
                    check(&root, true);
                }
                let _ = done.send(());
            });
    }
    drop(done);
    let _ = tokio::time::timeout(PROBE, async { while finished.recv().await.is_some() {} }).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_roots_match_the_mac_and_linux_mounts() {
        for root in [
            "/Volumes/USB Drive",
            "/mnt/data",
            "/media/jj/USB",
            "/run/media/jj/USB",
        ] {
            assert_eq!(drive_of(root), Some(PathBuf::from(root)));
            assert_eq!(
                drive_of(format!("{root}/Edit/file.mp4")),
                Some(PathBuf::from(root))
            );
        }
        for path in [
            "/Users/jj/Movies/Edit/x",
            "/tmp/x",
            "mnt/data",
            "/media/jj",
            "/mnt",
            "/run/media/jj",
        ] {
            assert!(drive_of(path).is_none());
            assert!(answering(path));
        }
    }

    #[test]
    fn one_probe_per_drive_and_a_late_answer_needs_a_new_probe() {
        let disk = Arc::new(Drive::default());
        let (release, stuck) = mpsc::channel();
        let limit = Duration::from_millis(30);
        let root = PathBuf::from("/Volumes/test-probe");
        assert!(!disk.check(root.clone(), false, limit, move |_| {
            let _ = stuck.recv();
            true
        }));
        let started = disk.status.lock().looking;
        assert!(started.is_some());
        for _ in 0..5 {
            assert!(!disk.check(root.clone(), true, limit, |_| true));
            assert_eq!(disk.status.lock().looking, started);
        }
        release.send(()).unwrap();
        {
            let mut status = disk.status.lock();
            disk.changed
                .wait_while_for(&mut status, |s| s.looking.is_some(), PROBE);
            assert!(status.looking.is_none());
            assert!(status.answer.is_none());
        }
        assert!(disk.check(root.clone(), true, PROBE, |_| true));
        assert!(disk.check(root, false, PROBE, |_| false));
    }

    #[tokio::test]
    async fn jobs_share_a_pending_probe_without_holding_the_runtime() {
        let root = PathBuf::from("/mnt/edit-shared-test");
        let disk = drive(&root);
        let (release, waiting) = mpsc::channel();
        assert!(!disk.check(root.clone(), false, PROBE, move |_| waiting.recv().is_ok()));
        let (one, two, ()) = tokio::join!(
            settled(root.join("one")),
            settled(root.join("two")),
            async {
                tokio::task::yield_now().await;
                release.send(()).unwrap();
            }
        );
        assert!(one && two && answering(&root));
        DRIVES.lock().remove(&root);
    }

    #[test]
    fn stale_success_expires_even_while_a_new_probe_is_pending() {
        let disk = Arc::new(Drive::default());
        let root = PathBuf::from("/mnt/test-age");
        let now = Instant::now();
        {
            let mut state = disk.status.lock();
            state.answer = Some((now - FRESH - Duration::from_secs(1), true));
            state.looking = Some(now);
        }
        assert!(disk.check(root.clone(), false, PROBE, |_| false));
        disk.status.lock().answer = Some((now - STALE - Duration::from_secs(1), true));
        assert!(!disk.check(root, false, PROBE, |_| false));
    }

    #[tokio::test]
    async fn a_late_delete_suspends_the_drive_until_the_worker_returns() {
        let disk = Arc::new(Drive::default());
        let root = PathBuf::from("/mnt/test-remove");
        assert!(disk.check(root.clone(), true, PROBE, |_| true));
        let (release, stuck) = mpsc::channel();
        let first = Arc::clone(&disk);
        let file = root.join("file.mp4");
        let result = tokio::task::spawn_blocking(move || {
            first.unlink(file, Duration::from_millis(30), move |_| {
                let _ = stuck.recv();
                Ok(())
            })
        });
        assert_eq!(
            result.await.unwrap().unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        assert!(!disk.check(root.clone(), false, PROBE, |_| true));
        assert!(!disk.check(root.clone(), true, PROBE, |_| true));
        assert!(disk
            .unlink(root.join("other.mp4"), PROBE, |_| Ok(()))
            .is_err());
        release.send(()).unwrap();
        tokio::time::timeout(PROBE, async {
            while disk.status.lock().stuck {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
        assert!(disk.status.lock().answer.is_none());
        assert!(disk.check(root.clone(), true, PROBE, |_| true));
        assert!(disk
            .unlink(root.join("other.mp4"), PROBE, |_| Ok(()))
            .is_ok());
    }

    #[test]
    fn an_unavailable_drive_does_not_lose_an_export_or_redirect_the_saved_folder() {
        let home = tempfile::tempdir().unwrap();
        let root = PathBuf::from("/Volumes/edit-test-unavailable");
        let folder = root.join("Edit");
        let output = folder.join("Case.mp4");
        let disk = drive(&root);
        disk.status.lock().stuck = true;
        let record = serde_json::json!({
            "path": output, "name": "Case.mp4", "finished_ms":1, "seconds":1,
            "bytes":50, "frames":30, "whole":true, "format":"h264"
        });
        std::fs::write(
            home.path().join("exports.json"),
            serde_json::json!({"p1":[record]}).to_string(),
        )
        .unwrap();
        std::fs::write(
            home.path().join("export-folder.json"),
            serde_json::json!({"path":folder}).to_string(),
        )
        .unwrap();
        let exports = crate::exports::Exports::default();
        let before = exports.list(home.path(), "p1");
        assert_eq!(before.len(), 1);
        assert!(before.iter().all(|(_, missing)| !missing));
        assert!(exports
            .delete(home.path(), "p1", &output.to_string_lossy())
            .is_err());
        assert_eq!(exports.list(home.path(), "p1"), before);
        assert_eq!(crate::export_folder::exports_dir(home.path()), folder);
        assert!(!crate::export_folder::export_roots(home.path()).contains(&folder));
        DRIVES.lock().remove(&root);
    }

    #[tokio::test]
    async fn removing_a_local_file_also_succeeds_if_already_gone() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("sample");
        std::fs::write(&path, "file").unwrap();
        assert!(remove(&path).await);
        assert!(!path.exists());
        assert!(remove(&path).await);
        assert!(!remove(temp.path()).await);
    }
}
