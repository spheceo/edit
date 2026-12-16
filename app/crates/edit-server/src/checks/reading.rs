//! Files the checks read in the background: a job a file and kind, two at once, in the order asked for, beneath the
//! player and exports. One that fails isn't read again (nor counted as being read) for ten minutes, so an audit is
//! never "still reading" a file that can't be read. Nothing waits on a job: an audit counts it and comes back.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use edit_core::Media;
use parking_lot::Mutex;

/// Each is an FFmpeg over a file: 139 at once took a server down.
const AT_ONCE: usize = 2;
const RETRY: Duration = Duration::from_secs(600);

type Work = Box<dyn FnOnce() -> Result<(), String> + Send>;

#[derive(Default)]
struct Jobs {
    queue: VecDeque<(String, String, Work)>,
    /// Queued or running.
    known: HashSet<String>,
    running: usize,
    failed: HashMap<String, Instant>,
}

static JOBS: LazyLock<Mutex<Jobs>> = LazyLock::new(Mutex::default);

/// Whether a media's file can be read here: on this computer, or in the cloud.
pub fn readable(media: &Media) -> bool {
    let path = Path::new(&media.path);
    edit_engine::util::is_url(path) || path.is_file()
}

/// Starts `work` unless it's already queued or running (`key`: the file and what's read of it). False when it failed
/// lately and so isn't being read.
pub fn start(
    key: String,
    named: &str,
    work: impl FnOnce() -> Result<(), String> + Send + 'static,
) -> bool {
    let mut jobs = JOBS.lock();
    if jobs.failed.get(&key).is_some_and(|at| at.elapsed() < RETRY) {
        return false;
    }
    if !jobs.known.insert(key.clone()) {
        return true;
    }
    jobs.failed.remove(&key);
    jobs.queue
        .push_back((key, named.to_owned(), Box::new(work)));
    if jobs.running < AT_ONCE {
        jobs.running += 1;
        std::thread::spawn(drain);
    }
    true
}

fn drain() {
    edit_engine::util::background_thread();
    loop {
        let next = {
            let mut jobs = JOBS.lock();
            let next = jobs.queue.pop_front();
            if next.is_none() {
                jobs.running = jobs.running.saturating_sub(1);
            }
            next
        };
        let Some((key, named, work)) = next else {
            return;
        };
        let done = edit_engine::util::catch("reading a file for the checks", work)
            .and_then(std::convert::identity);
        let mut jobs = JOBS.lock();
        jobs.known.remove(&key);
        if let Err(error) = done {
            crate::diag::warn("audit", &format!("reading {named}: {error}"));
            jobs.failed.insert(key, Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_cant_be_read_isnt_still_being_read() {
        let key = "reading-test/one".to_owned();
        let (done, wait) = std::sync::mpsc::channel();
        assert!(start(key.clone(), "one", move || {
            done.send(()).ok();
            Err("no".to_owned())
        }));
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while start(key.clone(), "one", || Ok(())) {
            assert!(Instant::now() < until, "still counted as being read");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
