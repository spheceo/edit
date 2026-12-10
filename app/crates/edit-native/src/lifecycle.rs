//! Lifecycle and process: `init`, `shutdown`, the data folder's lock, and
//! exec-in-place for updates.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use edit_engine::log::{Level, Sink};
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi_derive::napi;
use parking_lot::Mutex;

/// A line of the engine's log, or a timing (`timing: true`).
#[napi(object)]
#[derive(Clone)]
pub struct NativeLog {
    /// Absent on timings.
    #[napi(ts_type = "\"info\" | \"warn\" | \"error\"")]
    pub level: Option<String>,
    /// What it's about: "media", "render", "export", …
    pub area: String,
    pub message: Option<String>,
    pub timing: Option<bool>,
    /// The operation timed ("render: frame", "media: waveform", …).
    pub name: Option<String>,
    pub ms: Option<f64>,
    /// Why it failed, when it did.
    pub failure: Option<String>,
    /// What a timing was of (a project's id), when the engine said: its job's stage in the server's timings.
    pub subject: Option<String>,
    /// A timing's small facts, as a JSON object (frames, ms waited on decoding…).
    pub attrs: Option<String>,
}

type LogFn = ThreadsafeFunction<NativeLog, (), NativeLog, napi::Status, false, true>;

struct ToJs(LogFn);

impl Sink for ToJs {
    fn log(&self, level: Level, area: &str, message: String) {
        self.0.call(
            NativeLog {
                level: Some(level.name().to_owned()),
                area: area.to_owned(),
                message: Some(message),
                timing: None,
                name: None,
                ms: None,
                failure: None,
                subject: None,
                attrs: None,
            },
            ThreadsafeFunctionCallMode::NonBlocking,
        );
    }

    fn record(&self, area: &str, name: &str, took: Duration, failure: Option<&str>) {
        self.0.call(
            NativeLog {
                level: None,
                area: area.to_owned(),
                message: None,
                timing: Some(true),
                name: Some(name.to_owned()),
                ms: Some(took.as_secs_f64() * 1000.0),
                failure: failure.map(str::to_owned),
                subject: None,
                attrs: None,
            },
            ThreadsafeFunctionCallMode::NonBlocking,
        );
    }

    fn span(
        &self,
        area: &str,
        name: &str,
        subject: &str,
        took: Duration,
        failure: Option<&str>,
        attrs: Option<String>,
    ) {
        self.0.call(
            NativeLog {
                level: None,
                area: area.to_owned(),
                message: None,
                timing: Some(true),
                name: Some(name.to_owned()),
                ms: Some(took.as_secs_f64() * 1000.0),
                failure: failure.map(str::to_owned),
                subject: Some(subject.to_owned()),
                attrs,
            },
            ThreadsafeFunctionCallMode::NonBlocking,
        );
    }
}

#[napi(object, object_to_js = false)]
pub struct InitOptions {
    /// The data folder (`~/.edit`).
    pub home: String,
    /// The media cache (`<home>/cache`).
    pub cache_dir: String,
    pub ffmpeg: String,
    pub ffprobe: String,
    #[napi(ts_type = "(line: NativeLog) => void")]
    pub log: LogFn,
}

static HOME: OnceLock<PathBuf> = OnceLock::new();

/// The data folder `init` gave.
pub(crate) fn home() -> Result<PathBuf, String> {
    HOME.get()
        .cloned()
        .ok_or_else(|| "the native engine isn't initialised (call init first)".to_owned())
}

/// Sets the engine up: FFmpeg, the cache, and where its log lines go. Call
/// once, before anything else.
#[napi]
pub fn init(options: InitOptions) -> napi::Result<()> {
    let InitOptions {
        home,
        cache_dir,
        ffmpeg,
        ffprobe,
        log,
    } = options;
    crate::hand_back_freed_memory();
    crate::give_back_as_allocated();
    edit_engine::log::use_sink(Box::new(ToJs(log)));
    edit_engine::util::use_tools(ffmpeg.into(), ffprobe.into());
    edit_engine::util::use_cache_dir(cache_dir.into());
    let _ = HOME.set(PathBuf::from(home));
    Ok(())
}

/// Stops the frame renderer's thread and cancels running exports (the
/// server is quitting).
#[napi]
pub fn shutdown() {
    crate::render::stop();
    crate::export::cancel_all();
}

/// Waits up to `within_ms` for every export's thread to end after `shutdown`:
/// true once none is left. It holds the calling thread, so only for the way
/// out, where nothing else may run: an export left going while the process
/// exits renders and encodes under its teardown.
#[napi]
pub fn exports_ended(within_ms: u32) -> bool {
    crate::export::ended_within(Duration::from_millis(u64::from(within_ms)))
}

/// Locks held for the life of the process, by path.
static HELD: Mutex<Option<HashMap<PathBuf, std::fs::File>>> = Mutex::new(None);

fn lock_file(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
}

/// Takes `path`'s lock (flock) for the life of the process: false when
/// another process holds it (or it can't be opened).
#[napi]
pub fn hold_lock(path: String) -> bool {
    let path = PathBuf::from(path);
    let mut held = HELD.lock();
    let held = held.get_or_insert_with(HashMap::new);
    if held.contains_key(&path) {
        return true;
    }
    let Ok(file) = lock_file(&path) else {
        return false;
    };
    if file.try_lock().is_err() {
        return false;
    }
    held.insert(path, file);
    true
}

/// Becomes `exe` with `args`, in place (same pid, terminal and flags), after
/// marking every descriptor above stderr close-on-exec so no listener leaks
/// into the new server, with `env` added to its environment (this process's
/// own is left as it is: the new one is given its own). Returns only if the
/// exec failed.
#[napi(ts_return_type = "never")]
pub fn reexec(
    exe: String,
    args: Vec<String>,
    env: Option<std::collections::HashMap<String, String>>,
) -> napi::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        close_on_exec_above_stderr();
        // Bun's JavaScriptCore stops threads for its collector with SIGPWR on Linux: one sent this thread as it
        // execs stays pending into the new program, which hasn't its handler yet, and ends it (mandalorian, Dec 10:
        // nightly-133's update left Edit "killed, status=30/PWR", down until started by hand). Ignored, a pending
        // one is dropped; the new program's runtime sets its own handler as it starts.
        #[cfg(target_os = "linux")]
        // SAFETY: setting a signal's disposition to SIG_IGN, just before this process becomes another.
        unsafe {
            libc::signal(libc::SIGPWR, libc::SIG_IGN);
        }
        let error = std::process::Command::new(&exe)
            .args(&args)
            .envs(env.unwrap_or_default())
            .exec();
        Err(crate::fail(format!("could not restart as {exe}: {error}")))
    }
    #[cfg(not(unix))]
    {
        let _ = (args, env);
        Err(crate::fail(format!(
            "restarting as {exe} needs a Unix system"
        )))
    }
}

#[cfg(unix)]
fn close_on_exec_above_stderr() {
    // SAFETY: getrlimit only writes the struct it's given.
    let limit = unsafe {
        let mut limit = std::mem::zeroed::<libc::rlimit>();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 {
            limit.rlim_cur
        } else {
            1024
        }
    };
    let highest = libc::c_int::try_from(limit.min(65_536)).unwrap_or(1024);
    for fd in 3..highest {
        // SAFETY: fcntl on a descriptor that may not be open just fails (EBADF).
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 {
                libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
        }
    }
}
