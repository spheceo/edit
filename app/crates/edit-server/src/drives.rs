//! An external disk can stop responding to stat, or answer stat and hang on
//! unlink (#74). A dedicated thread per outstanding disk operation keeps
//! those syscalls out of Tokio's shared pool and its shutdown path. Listings
//! read the last answer immediately. A job can wait for one bounded check
//! before deciding to retry. A late unlink blocks further access until it
//! actually returns, even if the mount continues to answer probes. Checks of
//! individual files share one worker per drive and distinguish a silent drive
//! from a file that is gone.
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
/// A file check, including its turn behind another check on the same drive.
pub(crate) const FILE_CHECK: Duration = Duration::from_secs(5);

/// The stable local names can point to a managed volume. Recognize them without a stat on a
/// potentially stalled drive. Unrelated paths under the same Edit home remain local.
struct Managed {
    home: PathBuf,
    root: PathBuf,
    areas: &'static [&'static str],
}
static DATA: parking_lot::RwLock<Vec<Managed>> = parking_lot::RwLock::new(Vec::new());

pub(crate) fn register(home: &Path, root: &Path, folders: &'static [&'static str]) {
    let mut all = DATA.write();
    all.retain(|drive| drive.home != home);
    if home != root {
        all.push(Managed {
            home: home.to_owned(),
            root: root.to_owned(),
            areas: folders,
        });
    }
}

pub fn drive_of(path: impl AsRef<Path>) -> Option<PathBuf> {
    let path = path.as_ref();
    for Managed { home, root, areas } in DATA.read().iter() {
        if let Some(Component::Normal(folder)) = path
            .strip_prefix(home)
            .ok()
            .and_then(|p| p.components().next())
        {
            if areas.iter().any(|name| folder == *name) {
                return Some(root.clone());
            }
        }
    }
    #[cfg(target_os = "linux")]
    if let Some(root) = linux_mount(path) {
        return Some(root);
    }
    let mut parts = path.components();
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

// Mountinfo names devices without looking at any of their files. Match the
// innermost mount, since even a mount under home can live on another drive.
#[cfg(target_os = "linux")]
fn linux_mount(path: &Path) -> Option<PathBuf> {
    type Mounts = Vec<(PathBuf, String, bool)>;
    static MOUNTS: Mutex<Option<(Instant, Mounts)>> = Mutex::new(None);
    let mut cached = MOUNTS.lock();
    if cached.as_ref().is_none_or(|(at, _)| at.elapsed() >= FRESH) {
        let mut mounts: Mounts = std::fs::read_to_string("/proc/self/mountinfo")
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let (mount, filesystem) = line.split_once(" - ")?;
                let fs = filesystem.split_whitespace().next()?;
                // A memory filesystem such as /tmp isn't removable storage.
                let storage = !matches!(fs, "tmpfs" | "ramfs" | "devtmpfs" | "proc" | "sysfs");
                let mut fields = mount.split_whitespace().skip(2);
                let device = fields.next()?.to_owned();
                let encoded = fields.nth(1)?;
                let path = encoded
                    .replace(r"\040", " ")
                    .replace(r"\011", "\t")
                    .replace(r"\012", "\n")
                    .replace(r"\134", "\\");
                Some((PathBuf::from(path), device, storage))
            })
            .collect();
        mounts.sort_by_key(|(root, _, _)| std::cmp::Reverse(root.as_os_str().len()));
        *cached = Some((Instant::now(), mounts));
    }
    let mounts = &cached.as_ref()?.1;
    let containing = |path: &Path| mounts.iter().find(|(root, _, _)| path.starts_with(root));
    let (root, device, storage) = containing(path)?;
    let (_, home, _) = containing(&crate::files::user_home())?;
    (*storage && root != Path::new("/") && home != device).then(|| root.clone())
}

#[derive(Default)]
struct Status {
    answer: Option<(Instant, bool)>,
    looking: Option<Instant>,
    stuck: bool,
    file_started: Option<Instant>,
    file_stuck: bool,
}

impl Status {
    fn unavailable(&self) -> bool {
        self.file_stuck || self.file_blocked()
    }

    fn file_blocked(&self) -> bool {
        self.stuck || self.file_overdue() || (self.file_stuck && self.file_started.is_some())
    }

    fn file_overdue(&self) -> bool {
        self.file_started
            .is_some_and(|at| at.elapsed() >= FILE_CHECK)
    }
}

#[derive(Default)]
struct Drive {
    status: Mutex<Status>,
    changed: Condvar,
    answered: tokio::sync::Notify,
    file_changed: Condvar,
    file_answered: tokio::sync::Notify,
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
        if state.unavailable() {
            return false;
        }
        let cached = state
            .answer
            .is_some_and(|(at, ok)| ok && at.elapsed() <= STALE);
        if state.answer.is_some_and(|(at, _)| at.elapsed() <= FRESH) || state.file_started.is_some()
        {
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
                    // File checks take their turn after the mount probe returns.
                    disk.file_changed.notify_all();
                    disk.file_answered.notify_waiters();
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
        !state.unavailable() && state.answer.is_some_and(|(_, ok)| ok)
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
        if self.status.lock().unavailable() {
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
        if state.unavailable() {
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
    !state.unavailable()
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

pub(crate) fn silent(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!(
            "{}: its drive isn't answering, reconnect it and try again",
            path.display()
        ),
    )
}

type FileWork<T> = Box<dyn FnOnce(&Path) -> io::Result<T> + Send>;
type FileAnswer<T> = Arc<Mutex<Option<io::Result<T>>>>;

impl Drive {
    // Called with the state locked. A late syscall keeps its slot until the
    // kernel returns it, even if all the callers have left.
    fn start_file<T: Send + 'static>(
        self: &Arc<Self>,
        state: &mut Status,
        path: &Path,
        work: &mut Option<FileWork<T>>,
        answer: &FileAnswer<T>,
    ) -> io::Result<()> {
        if state.file_blocked() || state.looking.is_some_and(|at| at.elapsed() >= PROBE) {
            return Err(silent(path));
        }
        if state.file_started.is_some() || state.looking.is_some() {
            return Ok(());
        }
        let Some(work) = work.take() else {
            return Ok(());
        };
        let path = path.to_owned();
        let disk = Arc::clone(self);
        let answer = Arc::clone(answer);
        state.file_started = Some(Instant::now());
        if let Err(error) = std::thread::Builder::new()
            .name("drive file check".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&path)))
                    .unwrap_or_else(|_| Err(io::Error::other("drive file check failed")));
                let mut state = disk.status.lock();
                let answered = result.is_ok()
                    || result
                        .as_ref()
                        .is_err_and(|why| why.kind() == io::ErrorKind::NotFound);
                state.file_stuck = !answered && (state.file_stuck || state.file_overdue());
                *answer.lock() = Some(result);
                state.file_started = None;
                disk.file_changed.notify_all();
                disk.file_answered.notify_waiters();
            })
        {
            state.file_started = None;
            return Err(error);
        }
        Ok(())
    }
}

/// A filesystem check on a blocking caller. Only one check can reach the
/// kernel on a drive. Wait for its answer or the caller's five-second deadline.
pub(crate) fn file_blocking<T: Send + 'static>(
    path: &Path,
    work: impl FnOnce(&Path) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let Some(root) = drive_of(path) else {
        return work(path);
    };
    // Some synchronous readers (cache identities, for example) also run in
    // async workflows. Let Tokio hand off its scheduler core if they do.
    let check = || wait_for_file(path, drive(&root), work);
    if tokio::runtime::Handle::try_current()
        .is_ok_and(|handle| handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
    {
        tokio::task::block_in_place(check)
    } else {
        check()
    }
}

fn wait_for_file<T: Send + 'static>(
    path: &Path,
    disk: Arc<Drive>,
    work: impl FnOnce(&Path) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let deadline = Instant::now() + FILE_CHECK;
    let mut work: Option<FileWork<T>> = Some(Box::new(work));
    let answer = Arc::new(Mutex::new(None));
    let mut state = disk.status.lock();
    loop {
        if let Some(result) = answer.lock().take() {
            return result;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            if work.is_none() {
                state.file_stuck = true;
            }
            return Err(silent(path));
        }
        disk.start_file(&mut state, path, &mut work, &answer)?;
        disk.file_changed.wait_for(&mut state, left);
    }
}

/// Async counterpart to file_blocking, without a Tokio worker waiting for a
/// stalled disk. The same deadline covers waiting for a turn and its reply.
pub(crate) async fn file<T: Send + 'static>(
    path: &Path,
    work: impl FnOnce(&Path) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let Some(root) = drive_of(path) else {
        let path = path.to_owned();
        return tokio::task::spawn_blocking(move || work(&path))
            .await
            .map_err(io::Error::other)?;
    };
    let disk = drive(&root);
    let deadline = tokio::time::Instant::now() + FILE_CHECK;
    let mut work: Option<FileWork<T>> = Some(Box::new(work));
    let answer = Arc::new(Mutex::new(None));
    loop {
        let changed = disk.file_answered.notified();
        {
            let mut state = disk.status.lock();
            if let Some(result) = answer.lock().take() {
                return result;
            }
            disk.start_file(&mut state, path, &mut work, &answer)?;
        }
        if tokio::time::timeout_at(deadline, changed).await.is_err() {
            let mut state = disk.status.lock();
            if let Some(result) = answer.lock().take() {
                return result;
            }
            if work.is_none() {
                state.file_stuck = true;
            }
            return Err(silent(path));
        }
    }
}

fn on_disk(path: &Path) -> io::Result<std::fs::Metadata> {
    #[cfg(test)]
    {
        let paused = STAT_PAUSES.lock().get(path).cloned();
        if let Some(pause) = paused {
            let release = pause.release.lock().take();
            if let Some(release) = release {
                let _ = release.recv();
            }
            return std::fs::metadata(&pause.actual);
        }
    }
    let result = std::fs::metadata(path);
    if result
        .as_ref()
        .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
    {
        if let Some(root) = drive_of(path) {
            if !root.is_dir() {
                return Err(silent(path));
            }
        }
    }
    result
}

#[cfg(test)]
struct PausedStat {
    release: Mutex<Option<mpsc::Receiver<()>>>,
    actual: PathBuf,
}

#[cfg(test)]
static STAT_PAUSES: LazyLock<Mutex<HashMap<PathBuf, Arc<PausedStat>>>> =
    LazyLock::new(Mutex::default);

#[cfg(test)]
pub(crate) struct StatPause(PathBuf, mpsc::Sender<()>);

#[cfg(test)]
impl StatPause {
    pub(crate) fn release(&self) {
        let _ = self.1.send(());
    }
}

#[cfg(test)]
impl Drop for StatPause {
    fn drop(&mut self) {
        self.release();
        STAT_PAUSES.lock().remove(&self.0);
    }
}

#[cfg(test)]
pub(crate) fn pause_stat(path: PathBuf, actual: PathBuf) -> StatPause {
    let (send, release) = mpsc::channel();
    let root = drive_of(&path).unwrap();
    drive(&root).status.lock().answer = Some((Instant::now(), true));
    STAT_PAUSES.lock().insert(
        path.clone(),
        Arc::new(PausedStat {
            release: Mutex::new(Some(release)),
            actual,
        }),
    );
    StatPause(path, send)
}

pub(crate) fn metadata_blocking(path: &Path) -> io::Result<std::fs::Metadata> {
    file_blocking(path, on_disk)
}

pub(crate) async fn metadata(path: &Path) -> io::Result<std::fs::Metadata> {
    file(path, on_disk).await
}

fn presence(path: &Path, found: io::Result<std::fs::Metadata>) -> io::Result<bool> {
    match found {
        Ok(meta) => Ok(meta.is_file()),
        Err(error) if error.kind() == io::ErrorKind::NotFound || drive_of(path).is_none() => {
            Ok(false)
        }
        Err(_) => Err(silent(path)),
    }
}

pub(crate) fn present_blocking(path: &Path) -> io::Result<bool> {
    presence(path, metadata_blocking(path))
}

pub(crate) async fn present(path: &Path) -> io::Result<bool> {
    presence(path, metadata(path).await)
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
pub(crate) async fn mounted() -> Vec<PathBuf> {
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
                    if check(&root, true) {
                        let _ = done.send(root);
                    }
                }
            });
    }
    drop(done);
    let mut found = Vec::new();
    let _ = tokio::time::timeout(PROBE, async {
        while let Some(root) = finished.recv().await {
            found.push(root);
        }
    })
    .await;
    found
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
