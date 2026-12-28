//! The agent's writes to disk, in order, off the async workers: a chat is saved after nearly every message Claude
//! sends (a few a second while it streams), so each save hands its text here and returns; a thread of its own writes
//! the newest text of each file (earlier ones still waiting are dropped, never written after it). `flush` waits for
//! everything handed over so far (a stop, and tests reading a chat file).

use std::path::PathBuf;
use std::sync::Arc;

use parking_lot::{Condvar, Mutex};

use crate::diag;
use crate::files::write_atomic;

#[derive(Default)]
struct Queue {
    /// Each file's newest text (`None`: remove it), in the order first handed over.
    waiting: Vec<(PathBuf, Option<String>)>,
    writing: bool,
    started: bool,
}

#[derive(Default)]
pub struct Writer {
    inner: Arc<(Mutex<Queue>, Condvar)>,
}

impl Writer {
    /// `text` written to `path` (atomically) soon.
    pub fn write(&self, path: PathBuf, text: String) {
        self.hand(path, Some(text));
    }

    /// `path` removed soon (after anything written to it before).
    pub fn remove(&self, path: PathBuf) {
        self.hand(path, None);
    }

    fn hand(&self, path: PathBuf, op: Option<String>) {
        let (queue, wake) = &*self.inner;
        let mut queue = queue.lock();
        match queue.waiting.iter_mut().find(|(one, _)| *one == path) {
            Some(slot) => slot.1 = op,
            None => queue.waiting.push((path, op)),
        }
        if !queue.started {
            queue.started = true;
            let inner = Arc::clone(&self.inner);
            let spawned = std::thread::Builder::new()
                .name("agent-disk".to_owned())
                .spawn(move || run(&inner));
            if spawned.is_err() {
                queue.started = false;
                // Keep the lock in the fallback. Otherwise a newer write can
                // finish first and be overwritten by this older one.
                for (path, op) in std::mem::take(&mut queue.waiting) {
                    apply(&path, op.as_deref());
                }
            }
        }
        wake.notify_all();
    }

    /// Waits until everything handed over so far is on disk (blocking).
    pub fn flush(&self) {
        let (queue, wake) = &*self.inner;
        let mut queue = queue.lock();
        while !queue.waiting.is_empty() || queue.writing {
            wake.wait(&mut queue);
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // The worker owns the queue, not the writer. Finish pending saves
        // and exit without waiting on disk from the dropping thread.
        let (queue, wake) = &*self.inner;
        queue.lock().started = false;
        wake.notify_all();
    }
}

fn run(inner: &(Mutex<Queue>, Condvar)) {
    let (queue, wake) = inner;
    loop {
        let now = {
            let mut queue = queue.lock();
            while queue.waiting.is_empty() {
                queue.writing = false;
                wake.notify_all();
                if !queue.started {
                    return;
                }
                wake.wait(&mut queue);
            }
            queue.writing = true;
            std::mem::take(&mut queue.waiting)
        };
        for (path, op) in now {
            apply(&path, op.as_deref());
        }
    }
}

fn apply(path: &std::path::Path, op: Option<&str>) {
    match op {
        Some(text) => {
            let _ = crate::files::ensure_parent(path);
            if let Err(error) = write_atomic(path, text.as_bytes()) {
                // Kept in memory; the next save tries again.
                diag::warn!("agent", "saving {}: {error}", path.display());
            }
        }
        None => match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => diag::warn!("agent", "removing {}: {error}", path.display()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_the_writer_drains_the_queue_then_releases_the_worker() {
        use std::time::{Duration, Instant};
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("pending");
        let writer = Writer::default();
        let queue = Arc::downgrade(&writer.inner);
        for i in 0..50 {
            writer.write(file.clone(), i.to_string());
        }
        drop(writer);
        let until = Instant::now() + Duration::from_secs(5);
        while queue.strong_count() != 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(queue.strong_count(), 0);
        assert_eq!(std::fs::read_to_string(file).unwrap(), "49");
    }

    #[test]
    fn the_newest_text_of_each_file_lands_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let writer = Writer::default();
        let a = dir.path().join("a.json");
        for n in 0..50 {
            writer.write(a.clone(), format!("{n}"));
        }
        writer.remove(dir.path().join("missing.json"));
        writer.flush();
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "49");
        writer.remove(a.clone());
        writer.flush();
        assert!(!a.exists());
    }
}
