//! What the engine needs from its host: where FFmpeg is, where the media
//! cache is, atomic writes, and containing panics. The native addon sets
//! them from `init`.

use std::any::Any;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// ---------------------------------------------------------------------------
// FFmpeg

/// The FFmpeg Edit runs. Releases ship it beside the `edit` binary as
/// `edit-ffmpeg` (named so it never shadows the user's own on PATH), or in
/// Edit.app's Resources; a dev build falls back to the one on PATH.
/// `EDIT_FFMPEG` points at another, and a host that knows better
/// ([`use_tools`], called before the first use) says where. There is no
/// ffprobe: what it said of a file, `crate::probe` reads.
pub fn ffmpeg() -> &'static OsString {
    static PATH: OnceLock<OsString> = OnceLock::new();
    PATH.get_or_init(|| chosen().unwrap_or_else(|| find("ffmpeg", "EDIT_FFMPEG")))
}

/// ffprobe on PATH, for tests that check what Edit made against it.
#[cfg(test)]
pub fn ffprobe() -> &'static OsString {
    static PATH: OnceLock<OsString> = OnceLock::new();
    PATH.get_or_init(|| "ffprobe".into())
}

/// FFmpeg as a command to run, with the system's certificates (below). Every
/// FFmpeg the engine starts is made here.
pub fn ffmpeg_command() -> std::process::Command {
    let mut command = tool_command(ffmpeg());
    guard_media_child(&mut command);
    command
}

pub const QUIET: [&str; 3] = ["-hide_banner", "-loglevel", "error"];

/// For media work that reads only failures. Probes needing progress,
/// informational messages or a specific option order set their own level.
pub fn quiet_ffmpeg() -> std::process::Command {
    let mut command = ffmpeg_command();
    command.args(QUIET);
    command
}

/// These options must precede their input, especially for mixed local and
/// remote reads. Never enable network protocols for a local file.
pub fn input_args(path: &Path) -> impl Iterator<Item = &'static str> {
    ["-protocol_whitelist", protocols(path)]
        .into_iter()
        .chain(url_args(path).iter().copied())
}

// On macOS, a separate copy of Edit holds a process group for the host's
// FFmpeg children. The host alone holds the write end of its stdin. EOF on
// normal exit or SIGKILL ends the group, including stopped encoders.
#[cfg(target_os = "macos")]
static MEDIA_GUARD: OnceLock<(u32, std::process::ChildStdin)> = OnceLock::new();
#[cfg(target_os = "macos")]
const MEDIA_GUARD_ARG: &str = "--edit-media-guard";

pub fn media_guard_main() -> Option<std::process::ExitCode> {
    #[cfg(target_os = "macos")]
    {
        let mut args = std::env::args_os().skip(1);
        match args.next().as_deref().and_then(|arg| arg.to_str()) {
            Some(MEDIA_GUARD_ARG) => {
                // Never signal the caller's group if this flag is run directly.
                if unsafe { libc::getpgrp() } == std::process::id() as libc::pid_t {
                    // A group with stopped jobs gets SIGHUP when orphaned.
                    // Stay alive to kill even the codecs that ignore it.
                    unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
                    let mut stdout = std::io::stdout().lock();
                    if stdout
                        .write_all(&[1])
                        .and_then(|()| stdout.flush())
                        .is_err()
                    {
                        return Some(std::process::ExitCode::FAILURE);
                    }
                    drop(stdout);
                    let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
                    // The guardian belongs to this group too, reserving its ID.
                    unsafe { libc::kill(0, libc::SIGKILL) };
                }
                return Some(std::process::ExitCode::FAILURE);
            }
            Some(crate::media::NATIVE_PROXY_ARG) => {
                return Some(crate::media::native_proxy_main(args))
            }
            _ => {}
        }
    }
    None
}

pub fn start_media_guard() -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    if MEDIA_GUARD.get().is_none() {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        let mut child = Command::new(std::env::current_exe()?)
            .arg(MEDIA_GUARD_ARG)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let Some(mut ready) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::other("the media guardian has no stdout"));
        };
        let mut poll = libc::pollfd {
            fd: ready.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // Wait for the guardian to ignore SIGHUP, exit, or take too long to start.
        let mut ack = [0];
        if unsafe { libc::poll(&mut poll, 1, 5_000) } != 1
            || ready.read_exact(&mut ack).is_err()
            || ack != [1]
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::other("the media guardian did not start"));
        }
        let Some(pipe) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::other("the media guardian has no stdin"));
        };
        let _ = MEDIA_GUARD.set((child.id(), pipe));
    }
    Ok(())
}

/// Put a media child in the host's guarded group. Returning true means the caller
/// owns this child only, since the group holds other media jobs too.
pub fn guard_media_child(command: &mut std::process::Command) -> bool {
    #[cfg(target_os = "macos")]
    if let Some((group, _)) = MEDIA_GUARD.get() {
        use std::os::unix::process::CommandExt;
        let is_ffmpeg = |program: &std::ffi::OsStr| {
            program == ffmpeg()
                || matches!(
                    Path::new(program).file_name().and_then(|p| p.to_str()),
                    Some("ffmpeg" | "edit-ffmpeg")
                )
        };
        let program = command.get_program();
        if is_ffmpeg(program)
            || (program == "/usr/bin/nice" && command.get_args().nth(2).is_some_and(is_ffmpeg))
            || (command
                .get_args()
                .next()
                .is_some_and(|arg| arg == crate::media::NATIVE_PROXY_ARG)
                && std::env::current_exe().is_ok_and(|exe| exe.as_os_str() == program))
        {
            command.process_group(*group as libc::pid_t);
            return true;
        }
    }
    let _ = command;
    false
}

/// ffprobe as a command to run, with the system's certificates (tests).
#[cfg(test)]
pub fn ffprobe_command() -> std::process::Command {
    tool_command(ffprobe())
}

fn tool_command(path: &OsString) -> std::process::Command {
    let mut command = std::process::Command::new(path);
    configure_tool(&mut command);
    command
}

/// Shared by FFmpeg and the server's child commands. Configure the new
/// process only, leaving inherited system and user overrides in charge.
pub fn configure_tool(command: &mut std::process::Command) {
    if std::env::var_os("SSL_CERT_FILE").is_none_or(|value| value.is_empty()) {
        if let Some(file) = certificates() {
            command.env("SSL_CERT_FILE", file);
        }
    }
    if std::env::var_os("FONTCONFIG_FILE").is_some_and(|value| !value.is_empty()) {
        return;
    }
    // The static FFmpeg on a Mac without Homebrew still uses fontconfig
    // for drawtext, even when a font file was named explicitly.
    static SYSTEM: OnceLock<bool> = OnceLock::new();
    if *SYSTEM.get_or_init(|| {
        [
            "/etc/fonts/fonts.conf",
            "/opt/homebrew/etc/fonts/fonts.conf",
            "/usr/local/etc/fonts/fonts.conf",
        ]
        .iter()
        .any(|file| Path::new(file).is_file())
    }) {
        return;
    }
    if let (Some(cache), Some(home)) = (cache_dir(), std::env::var_os("HOME")) {
        if let Ok(file) = font_config(cache, Path::new(&home)) {
            command.env("FONTCONFIG_FILE", file);
        }
    }
}

fn font_config(cache: &Path, home: &Path) -> std::io::Result<PathBuf> {
    fn xml(path: &Path) -> String {
        path.to_string_lossy()
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }
    // Keep the fallback beside Edit's other cache files, never under a
    // predictable name in a shared system temporary folder.
    std::fs::create_dir_all(cache)?;
    let cache = cache.canonicalize()?;
    let file = cache.join("edit-fonts.conf");
    let text = format!(
        r#"<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "fonts.dtd">
<fontconfig>
  <dir>/System/Library/Fonts</dir>
  <dir>/Library/Fonts</dir>
  <dir>{}</dir>
  <dir>/usr/share/fonts</dir>
  <cachedir>{}</cachedir>
</fontconfig>
"#,
        xml(&home.join("Library/Fonts")),
        xml(&cache.join("edit-fontconfig-cache"))
    );
    if file.is_symlink() || std::fs::read_to_string(&file).ok().as_deref() != Some(&text) {
        write_atomic(&file, text.as_bytes())?;
    }
    Ok(file)
}

/// The system's certificates: macOS's, then Debian's and Ubuntu's, then Fedora's.
pub fn certificates() -> Option<&'static str> {
    const SYSTEMS: [&str; 3] = [
        "/etc/ssl/cert.pem",
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
    ];
    static FOUND: OnceLock<Option<&'static str>> = OnceLock::new();
    *FOUND.get_or_init(|| SYSTEMS.into_iter().find(|file| Path::new(file).is_file()))
}

/// FFmpeg as the host found it. Only the first call counts, and only
/// before [`ffmpeg`] is first asked.
pub fn use_tools(ffmpeg: OsString) {
    let _ = CHOSEN.set(ffmpeg);
}

static CHOSEN: OnceLock<OsString> = OnceLock::new();

fn chosen() -> Option<OsString> {
    CHOSEN.get().filter(|path| !path.is_empty()).cloned()
}

/// Whether the FFmpeg in use is the one shipped with Edit.
pub fn bundled() -> bool {
    // EDIT_FFMPEG can also name an absolute path to the system binary.
    let path = Path::new(ffmpeg());
    path.is_absolute() && path.file_stem().is_some_and(|name| name == "edit-ffmpeg")
}

/// The `edit` binary as installed: `EDIT_EXE` when this process is the same
/// program run under another name (the desktop app's "Edit"), else this one.
pub fn original_exe() -> std::io::Result<PathBuf> {
    match std::env::var_os("EDIT_EXE") {
        Some(path) => Ok(PathBuf::from(path)),
        None => std::env::current_exe(),
    }
}

fn find(tool: &str, variable: &str) -> OsString {
    if let Some(path) = std::env::var_os(variable).filter(|path| !path.is_empty()) {
        return path;
    }
    let beside = original_exe()
        .and_then(std::fs::canonicalize)
        .ok()
        .and_then(|exe| exe.parent().map(PathBuf::from));
    let shipped = format!("edit-{tool}");
    let candidates = beside
        .iter()
        .flat_map(|dir| [dir.join(&shipped), dir.join("../Resources").join(&shipped)]);
    for candidate in candidates {
        if candidate.is_file() {
            return candidate.into_os_string();
        }
    }
    tool.into()
}

/// Whether `path` is an http(s) URL (a cloud original read through a
/// presigned URL, `cloud_media`) rather than a file.
pub fn is_url(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|text| text.starts_with("https://") || text.starts_with("http://"))
}

/// The object a URL reads, whatever signature or port it's read with: a
/// presigned R2 URL without its query (the signature is new every time), and
/// this server's preview URL (`…/api/cloud/preview?key=<R2 key>`) by its key,
/// as `cloud:<key>`. Every proxy is read through the one preview path, so
/// without the key they were all one object (Nov 3: chunk keys and excerpts
/// of different proxies could be taken for each other's).
pub fn url_object(path: &Path) -> Option<String> {
    if !is_url(path) {
        return None;
    }
    let text = path.to_string_lossy();
    let (base, query) = text.split_once('?').unwrap_or((&text, ""));
    for pair in query.split('&') {
        if let Some(key) = pair.strip_prefix("key=") {
            return Some(format!("cloud:{}", edit_formats::uri::decode_query(key)));
        }
    }
    Some(base.to_owned())
}

/// The protocols FFmpeg may use to read `path`: files and pipes, plus HTTPS
/// for a URL (never for a file, so a crafted playlist can't reach the network).
pub fn protocols(path: &Path) -> &'static str {
    if is_url(path) {
        "file,pipe,http,https,tcp,tls,crypto"
    } else {
        "file,pipe"
    }
}

/// FFmpeg's input options for reading `path` over HTTPS: the system's
/// certificates (the shipped static FFmpeg's OpenSSL doesn't know where macOS
/// keeps them, so without them every HTTPS read fails verification; Linux's
/// are where Debian and Fedora keep them), and picking a long read from R2
/// back up when the connection drops.
pub fn url_args(path: &Path) -> &'static [&'static str] {
    // A read that gets nothing for 30 s fails (and reconnects) rather than
    // waiting forever on a connection that went quiet.
    const RECONNECT: [&str; 8] = [
        "-reconnect",
        "1",
        "-reconnect_on_network_error",
        "1",
        "-reconnect_delay_max",
        "10",
        "-rw_timeout",
        "30000000",
    ];
    static SECURE: OnceLock<Vec<&'static str>> = OnceLock::new();
    if !is_url(path) {
        &[]
    } else if path
        .to_str()
        .is_some_and(|text| text.starts_with("https://"))
    {
        SECURE.get_or_init(|| {
            let mut args = Vec::new();
            if let Some(file) = certificates() {
                args.extend(["-ca_file", file]);
            }
            args.extend(RECONNECT);
            args
        })
    } else {
        &RECONNECT
    }
}

// ---------------------------------------------------------------------------
// The media cache and cache keys

/// Edit's media cache (`Store::cache_dir`), set once the server starts.
static CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn use_cache_dir(dir: PathBuf) {
    let _ = CACHE_DIR.set(dir);
}

/// The media cache, once set.
pub fn cache_dir() -> Option<&'static Path> {
    CACHE_DIR.get().map(PathBuf::as_path)
}

/// A media file's cache folder (where the server keeps its previews and
/// waveform), for work that has no store at hand.
pub fn media_cache(source: &Path) -> Option<PathBuf> {
    Some(CACHE_DIR.get()?.join(crate::media::media_key(source)))
}

// ---------------------------------------------------------------------------
// Files

/// Writes `bytes` to `path` through a temporary file beside it, synced and
/// renamed into place, so a reader sees the old file or the new one.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_with(path, &mut std::fs::File::options(), |file| {
        file.write_all(bytes)?;
        file.sync_all()
    })
}

/// Regenerable cache data is still published whole, but need not survive a power cut.
pub fn write_cache(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_with(path, &mut std::fs::File::options(), |file| {
        file.write_all(bytes)
    })
}

/// A single writer owns its temporary file. A stale name after a restart, or another
/// writer at the same destination, must never be removed or truncated on a failed open.
fn create_sibling(
    path: &Path,
    mut id: u64,
    options: &mut std::fs::OpenOptions,
) -> std::io::Result<(std::fs::File, TempFileGuard)> {
    let mut retries = 31;
    loop {
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(format!(".{}-{id}.tmp", std::process::id()));
        match options.write(true).create_new(true).open(&tmp) {
            Ok(file) => return Ok((file, TempFileGuard::new(tmp.into()))),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && retries > 0 => {
                retries -= 1;
                id = next_file_id();
            }
            Err(error) => return Err(error),
        }
    }
}

/// The destination changes only after the last byte was written successfully.
/// Supply creation permissions here when the file must be private before the first byte.
pub fn write_with(
    path: &Path,
    options: &mut std::fs::OpenOptions,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let (mut file, mut tmp) = create_sibling(path, next_file_id(), options)?;
    write(&mut file)?;
    drop(file);
    std::fs::rename(tmp.path(), path)?;
    tmp.disarm();
    Ok(())
}

/// Removes a temporary file on drop unless `disarm()` is called after a successful rename.
pub(crate) struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    pub(crate) fn path(&self) -> &Path {
        self.path.as_deref().unwrap_or_else(|| Path::new(""))
    }

    pub(crate) fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(p) = self.path.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// The file `path` is written to before it's renamed into place
/// (`preview-light.<pid>-<n>.partial.mp4`), its own for each writer: an FFmpeg
/// left running by a server that died kept writing the same
/// `preview-light.partial.mp4` as the next server's, and the light preview
/// renamed into place had its index pointing at the wrong bytes ("Decoder
/// error." from the start to the end of the 57-minute Sabrina Limon 2nd).
/// Ones left behind (untouched for an hour) are removed.
pub fn partial(path: &Path, extension: &str) -> PathBuf {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let prefix = format!("{stem}.");
    let suffix = format!("partial.{extension}");
    let left = |entry: &std::fs::DirEntry| {
        entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > Duration::from_secs(3600))
    };
    if let Some(entries) = path.parent().and_then(|dir| std::fs::read_dir(dir).ok()) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let ours = name
                .strip_prefix(&prefix)
                .and_then(|rest| rest.strip_suffix(&suffix))
                .is_some_and(|tag| {
                    tag.is_empty()
                        || tag
                            .trim_end_matches('.')
                            .bytes()
                            .all(|b| b.is_ascii_digit() || b == b'-')
                });
            if ours && left(&entry) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    path.with_extension(format!(
        "{}-{}.{suffix}",
        std::process::id(),
        next_file_id()
    ))
}

/// A number no other call in this process gets (temporary files, new ids).
pub fn next_file_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub fn time_ms(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |time| {
        u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
    })
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    time_ms(SystemTime::now())
}

// ---------------------------------------------------------------------------
// Media processes a cancel kills

/// The media processes an export started. FFmpeg can block reading a source,
/// writing a file or flushing an encoder. [`killed_on_cancel`] kills it so each
/// blocked pipe and process wait ends. Reaping and removing a PID from the
/// list share a lock with signalling, so a kill never reaches a reused PID.
#[derive(Default)]
pub struct Decoders {
    cancelled: AtomicBool,
    pids: parking_lot::Mutex<std::collections::HashSet<u32>>,
    /// The first cloud source the host needs to bring here. The picture and
    /// sound have separate cancellation scopes inside one export.
    pub(crate) stalled_cloud: std::sync::Arc<OnceLock<PathBuf>>,
}

impl Decoders {
    fn kill_all(&self) {
        for pid in self.pids.lock().iter() {
            // SAFETY: signalling our own child, listed only until it's reaped.
            unsafe {
                libc::kill(*pid as i32, libc::SIGKILL);
            }
        }
    }
}

std::thread_local! {
    static DECODERS: std::cell::RefCell<Option<std::sync::Arc<Decoders>>> =
        const { std::cell::RefCell::new(None) };
}

/// This thread's export's decoders, to carry into the threads it starts.
pub fn decoders() -> Option<std::sync::Arc<Decoders>> {
    DECODERS.with(|current| current.borrow().clone())
}

/// Remember the source inside this export only. A decoder killed because a
/// different lane failed must never trigger an unrelated download.
pub(crate) fn cloud_read_failed(source: &Path) {
    if is_url(source) && !cancelled() {
        if let Some(run) = decoders() {
            let _ = run.stalled_cloud.set(source.to_owned());
        }
    }
}

/// Whether this thread's export has been told to stop.
pub(crate) fn cancelled() -> bool {
    DECODERS.with(|current| {
        current
            .borrow()
            .as_ref()
            .is_some_and(|run| run.cancelled.load(Ordering::Acquire))
    })
}

pub(crate) fn check_cancel() -> Result<(), String> {
    check_cancelled(cancelled())
}

/// Cleanup jobs may have no stop flag. Exports and mixer workers always have one.
pub(crate) fn check_cancel_flag<'a>(flag: impl Into<Option<&'a AtomicBool>>) -> Result<(), String> {
    check_cancelled(flag.into().is_some_and(|flag| flag.load(Ordering::Acquire)))
}

fn check_cancelled(stopped: bool) -> Result<(), String> {
    edit_formats::reject_if(stopped, "cancelled")?;
    Ok(())
}

/// Runs `work` with the decoders it starts listed in `decoders`.
pub fn with_decoders<T>(decoders: Option<std::sync::Arc<Decoders>>, work: impl FnOnce() -> T) -> T {
    struct Restore(Option<Option<std::sync::Arc<Decoders>>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let before = self.0.take().flatten();
            DECODERS.with(|current| current.replace(before));
        }
    }
    let _restore = Restore(Some(DECODERS.with(|current| current.replace(decoders))));
    work()
}

/// Memory available to this process for sizing export and analysis workers.
/// On Linux sysinfo can describe a much larger host than the worker sees.
pub(crate) fn total_memory_bytes() -> Option<usize> {
    #[cfg(target_os = "macos")]
    {
        let mut bytes: u64 = 0;
        let mut len = std::mem::size_of::<u64>();
        let answer = unsafe {
            libc::sysctlbyname(
                c"hw.memsize".as_ptr(),
                (&mut bytes as *mut u64).cast::<libc::c_void>(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        return (answer == 0).then_some(bytes as usize);
    }
    #[cfg(target_os = "linux")]
    {
        let mut info = std::mem::MaybeUninit::<libc::sysinfo>::uninit();
        let answer = unsafe { libc::sysinfo(info.as_mut_ptr()) };
        if answer != 0 {
            return None;
        }
        let info = unsafe { info.assume_init() };
        let host = info.totalram.saturating_mul(u64::from(info.mem_unit));
        let membership = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
        let capacity = memory_limit(host, Path::new("/sys/fs/cgroup"), &membership, |_, _| {});
        return usize::try_from(capacity).ok();
    }
    #[allow(unreachable_code)]
    None
}

/// The smallest cgroup v2 limit from the worker to its visible root.
/// The server also samples each group's current pressure on this walk.
#[cfg(target_os = "linux")]
pub fn memory_limit(
    host: u64,
    root: &Path,
    membership: &str,
    mut visit: impl FnMut(&Path, Option<u64>),
) -> u64 {
    let Some(path) = membership.lines().find_map(|s| s.strip_prefix("0::/")) else {
        return host;
    };
    if !Path::new(path)
        .components()
        .all(|p| matches!(p, std::path::Component::Normal(_)))
    {
        return host;
    }
    let mut capacity = host;
    let dir = root.join(path);
    for ancestor in dir.ancestors().take_while(|a| a.starts_with(root)) {
        let limit = std::fs::read_to_string(ancestor.join("memory.max"))
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .filter(|&limit| limit > 0);
        visit(ancestor, limit);
        if let Some(limit) = limit {
            capacity = capacity.min(limit);
        }
    }
    capacity
}

/// How the allocator the program chose gives freed memory back (`use_give_back`): Edit's addon sets mimalloc's on
/// Linux (edit-native lib.rs), where `malloc_trim` alone reached none of Rust's memory (Sphe's prod Linux Edit held
/// 9.5 GB after blurring, Nov 22).
static GIVE_BACK: OnceLock<fn()> = OnceLock::new();

/// Sets how freed memory is given back under the program's own allocator (once; a later call changes nothing).
pub fn use_give_back(give_back: fn()) {
    let _ = GIVE_BACK.set(give_back);
}

/// Hands freed memory back to the system: the program's allocator's way
/// (`use_give_back`), and glibc's, whose arenas keep what C libraries (FFmpeg's
/// readers, the GPU driver) freed; a Mac's allocator gives it back by itself.
pub fn give_back_memory() {
    if let Some(give_back) = GIVE_BACK.get() {
        give_back();
    }
    #[cfg(target_os = "linux")]
    // SAFETY: malloc_trim only walks glibc's own heaps.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Keep a sender in each worker. Dropping the last one wakes the waiter even
/// if a worker unwinds, without waiting out the rest of a progress interval.
pub(crate) fn completion() -> (std::sync::mpsc::Sender<()>, impl Fn(Duration) -> bool) {
    let (running, ended) = std::sync::mpsc::channel();
    (running, move |limit| {
        ended.recv_timeout(limit) != Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    })
}

/// Mirror Stop until the owner returns. On panic, stop the workers before
/// the scope joins them, including a decoder blocked in a read.
pub(crate) fn watch_cancel<'a, 'env: 'a>(
    scope: &'a std::thread::Scope<'a, 'env>,
    cancel: &'a AtomicBool,
    interval: Duration,
    stop: impl Fn() + Copy + Send + 'a,
) -> impl Drop + 'a {
    struct Watch<F: Fn()> {
        stop: F,
        _running: std::sync::mpsc::Sender<()>,
    }
    impl<F: Fn()> Drop for Watch<F> {
        fn drop(&mut self) {
            if std::thread::panicking() {
                (self.stop)();
            }
        }
    }
    let (running, ended) = completion();
    scope.spawn(move || loop {
        if cancel.load(Ordering::Acquire) {
            stop();
        }
        if ended(interval) {
            break;
        }
    });
    Watch {
        stop,
        _running: running,
    }
}

/// Runs `work` (an export), killing the decoders it starts once `cancel` is
/// set, or once it panics. The watch ends however `work` does: ended only
/// after it returned, a panic (a GPU validation error, Nov 17) left it watching
/// and the export hung for good instead of failing.
pub fn killed_on_cancel<T>(cancel: &std::sync::atomic::AtomicBool, work: impl FnOnce() -> T) -> T {
    let decoders = std::sync::Arc::new(Decoders {
        stalled_cloud: decoders()
            .map(|parent| parent.stalled_cloud.clone())
            .unwrap_or_default(),
        ..Decoders::default()
    });
    decoders
        .cancelled
        .store(cancel.load(Ordering::Acquire), Ordering::Release);
    std::thread::scope(|scope| {
        let _watch = watch_cancel(scope, cancel, Duration::from_millis(100), || {
            decoders.cancelled.store(true, Ordering::Release);
            decoders.kill_all();
        });
        with_decoders(Some(std::sync::Arc::clone(&decoders)), work)
    })
}

/// Kills this thread's export's decoders if dropped by a panic. Made inside a
/// `std::thread::scope` whose threads read from decoders: the scope joins them
/// before the panic gets out of it, and one blocked on a stalled read would
/// keep it, and the export, there for good (`killed_on_cancel`'s own watch is
/// outside the scope, so it never got the chance).
pub struct KillOnPanic(Option<std::sync::Arc<Decoders>>);

impl KillOnPanic {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self(decoders())
    }
}

impl Drop for KillOnPanic {
    fn drop(&mut self) {
        if let Some(decoders) = &self.0 {
            if std::thread::panicking() {
                decoders.kill_all();
            }
        }
    }
}

/// A decoder child listed with this thread's export (if any) until it's reaped.
/// One started for the agent's looks (`with_below`) goes below a play.
pub struct Watched {
    pub child: std::process::Child,
    decoders: Option<std::sync::Arc<Decoders>>,
    below: bool,
}

impl Watched {
    pub fn new(child: std::process::Child) -> Self {
        let decoders = decoders();
        if let Some(decoders) = &decoders {
            decoders.pids.lock().insert(child.id());
        }
        let below = below_now();
        if below {
            keep_below(child.id());
        }
        Self {
            child,
            decoders,
            below,
        }
    }

    fn unlist(&mut self) {
        if let Some(decoders) = self.decoders.take() {
            decoders.pids.lock().remove(&self.child.id());
        }
        if std::mem::take(&mut self.below) {
            let_go_below(self.child.id());
        }
    }

    /// Reap under the same lock that guards signals so a reused PID is safe.
    pub fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        let status = if let Some(decoders) = &self.decoders {
            let mut pids = decoders.pids.lock();
            let status = self.child.try_wait()?;
            if status.is_some() {
                pids.remove(&self.child.id());
            }
            status
        } else {
            self.child.try_wait()?
        };
        if status.is_some() {
            self.decoders = None;
            self.unlist();
        }
        Ok(status)
    }

    /// Ends on child exit or when cancellation kills it, including after EOF.
    pub fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        if self.decoders.is_none() {
            self.unlist();
            return self.child.wait();
        }
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Read both pipes until the child exits (including on cancellation) and
    /// its buffered output is drained. A concurrent muxer can inherit a probe's
    /// write end and wait for the mix that needs the probe, so EOF may never come.
    pub fn output(&mut self) -> std::io::Result<std::process::Output> {
        use std::io::{self, ErrorKind};
        use std::os::fd::{AsRawFd, OwnedFd};

        drop(self.child.stdin.take());
        let mut streams = [
            self.child.stdout.take().map(OwnedFd::from),
            self.child.stderr.take().map(OwnedFd::from),
        ]
        .map(|fd| fd.map(io::PipeReader::from));
        let mut pipes = streams.each_ref().map(|stream| libc::pollfd {
            fd: stream.as_ref().map_or(-1, AsRawFd::as_raw_fd),
            events: libc::POLLIN,
            revents: 0,
        });
        let mut bytes = [Vec::new(), Vec::new()];
        let mut buf = [0; 16 * 1024];
        let status = loop {
            if pipes.iter().all(|pipe| pipe.fd < 0) {
                break self.wait()?;
            }
            // Check for exit before polling so the final writes are visible.
            let done = self.try_wait()?;
            let ms = if done.is_some() { 0 } else { 100 };
            // The streams own the descriptors throughout the wait. poll ignores -1.
            match unsafe { libc::poll(pipes.as_mut_ptr(), pipes.len() as _, ms) } {
                -1 => {
                    let error = io::Error::last_os_error();
                    if error.kind() == ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(error);
                }
                0 => {
                    if let Some(status) = done {
                        break status;
                    }
                    continue;
                }
                _ => {}
            }
            for ((pipe, stream), out) in pipes.iter_mut().zip(&mut streams).zip(&mut bytes) {
                if pipe.revents == 0 {
                    continue;
                }
                if let Some(stream) = stream {
                    match stream.read(&mut buf) {
                        Ok(0) => pipe.fd = -1,
                        Ok(n) => out.extend_from_slice(buf.get(..n).unwrap_or_default()),
                        Err(error) if error.kind() == ErrorKind::Interrupted => {}
                        Err(error) => return Err(error),
                    }
                }
            }
        };
        let [stdout, stderr] = bytes;
        Ok(std::process::Output {
            status,
            stdout,
            stderr,
        })
    }

    pub fn stop(&mut self) {
        self.unlist();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        self.stop();
    }
}

/// FFmpeg's output, with its input, output and exit waits covered by the
/// current export's cancellation watcher.
pub(crate) fn watched_output(
    command: &mut std::process::Command,
) -> Result<std::process::Output, String> {
    check_cancel()?;
    let child = command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|error| format!("ffmpeg: {error}"))?;
    let result = Watched::new(child).output();
    check_cancel()?;
    result.map_err(|error| format!("ffmpeg: {error}"))
}

// ---------------------------------------------------------------------------
// Panics

thread_local! {
    /// Panic location and backtrace captured on the panicking thread before unwinding, so `crashed`
    /// can log actionable diagnostics instead of just a terse message.
    static LAST_PANIC: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

static PANIC_HOOK_INSTALLED: OnceLock<()> = OnceLock::new();

fn ensure_panic_hook() {
    PANIC_HOOK_INSTALLED.get_or_init(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let loc = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_else(|| "<unknown>".to_owned());
            let bt = std::backtrace::Backtrace::force_capture();
            let detail = format!("at {loc}\n{bt}");
            let _ = LAST_PANIC.try_with(|slot| *slot.borrow_mut() = Some(detail));
            prev(info);
        }));
    });
}

/// What a panic said, for logs and the job's error.
pub fn message(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".to_owned())
}

/// Logs a crash in `what` (with file:line location and backtrace when available) and words it as
/// the error the caller returns.
pub fn crashed(what: &str, payload: &(dyn Any + Send)) -> String {
    let message = message(payload);
    let detail = LAST_PANIC
        .try_with(|slot| slot.borrow_mut().take())
        .ok()
        .flatten();
    match detail {
        Some(extra) => crate::log::error("crash", format!("{what} crashed: {message} ({extra})")),
        None => crate::log::error("crash", format!("{what} crashed: {message}")),
    }
    format!("{what} crashed ({message}); this is a bug in Edit")
}

/// Runs `work`, turning a panic into an error naming `what`: a bug in one
/// job must not take the server down or leave the job "working" forever.
pub fn catch<T>(what: &str, work: impl FnOnce() -> T) -> Result<T, String> {
    ensure_panic_hook();
    let _ = LAST_PANIC.try_with(|slot| *slot.borrow_mut() = None);
    std::panic::catch_unwind(AssertUnwindSafe(work)).map_err(|payload| crashed(what, &*payload))
}

/// Dedicated threads must stay identifiable in crash reports and profiles.
/// Give spawn errors to the owner so it can release a pending job or retry.
#[track_caller]
pub fn spawn_named<T: Send + 'static>(
    name: impl Into<String>,
    work: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<T>> {
    std::thread::Builder::new().name(name.into()).spawn(work)
}

/// Marks this thread as utility work (macOS QoS): the system schedules it
/// behind the threads drawing and playing, so decoding ahead and mixing sound
/// never take the frame's time on a busy Mac. Elsewhere, nothing.
pub fn utility_thread() {
    #[cfg(target_os = "macos")]
    // SAFETY: a plain call on the calling thread, with a constant class and no relative priority.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
}

/// How far below everything else background analysis runs (nice): its own
/// threads on Linux, and the tools it starts everywhere. On a Mac a nice of 10
/// lowers a process's base priority from the default 31 to 21, about where
/// utility QoS sits (20), and it still runs on the performance cores (background
/// QoS would pin it to the efficiency cores, too slow for what an agent waits on).
pub const BACKGROUND_NICE: i32 = 10;

/// Marks this thread as background work (reading words or faces on screen, a
/// censor check, smooth playback's render): utility QoS on a Mac (as [`utility_thread`]), nice
/// [`BACKGROUND_NICE`] on Linux, so the player, the page and the server's own
/// answers go first (kenobi, Nov 17: 73 subtitle reads and 46 censor checks
/// on opening a project, load 16.7 on 8 cores, while a cold play passed over
/// 515 frames in 23 s). Only on a thread of its own: a pool thread would keep it.
pub fn background_thread() {
    utility_thread();
    #[cfg(target_os = "linux")]
    // SAFETY: lowering this thread's own priority by its id; a failure leaves it as it was.
    unsafe {
        libc::setpriority(
            libc::PRIO_PROCESS,
            libc::gettid() as libc::id_t,
            BACKGROUND_NICE,
        );
    }
}

/// Starts `command`'s tool at background priority (nice
/// [`BACKGROUND_NICE`]): an FFmpeg that background analysis runs (a censor
/// check, a waveform). Never for exports, previews or anything a person
/// watches being made.
#[cfg(unix)]
pub fn background_command(command: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::unix::process::CommandExt;
    // Linux children inherit the spawning thread's nice value. On a background
    // reader, leave posix_spawn available: pre_exec forces fork, which can run
    // the GPU driver's atfork handlers as the host is tearing the driver down.
    #[cfg(target_os = "linux")]
    // SAFETY: reads only the calling thread's priority. An error (-1) falls through.
    if unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) } >= BACKGROUND_NICE {
        return command;
    }
    // SAFETY: setpriority is async-signal-safe, and nothing else runs between fork and exec.
    unsafe {
        command.pre_exec(|| {
            libc::setpriority(libc::PRIO_PROCESS, 0, BACKGROUND_NICE);
            Ok(())
        });
    }
    command
}

static PLAYING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The host says whether a person is watching a play on this machine now
/// (the server's playing.ts): background analysis waits while one is.
pub fn set_playing(playing: bool) {
    let was = PLAYING.swap(playing, Ordering::AcqRel);
    if was != playing {
        // The agent's decoders (`below`) go into the background state, or out of it (a Mac).
        for pid in BELOW_PIDS.lock().iter() {
            darwin_background(*pid, playing);
        }
    }
}

// ---------------------------------------------------------------------------
// The agent's looks, below a play
//
// The FFmpegs that decode for the agent's own previews (render_frame, contact
// sheets, look_at_media) give way to a play as its effects' Chromes and the
// looks' FFmpegs do (the server's playing.ts `keepBelow`), and run at full
// speed when nobody watches: on Linux each is started at
// [`BACKGROUND_NICE`], which costs nothing while nothing else wants the
// CPU; on a Mac each is put in macOS's background state only while a play is
// watched and taken out when it stops (a clamp held all the time cost a
// WebGL page 60 frames a second down to 14 on an idle M1, Nov 17).

std::thread_local! {
    static BELOW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The agent's decoders now, by pid: put in the background state while a play is watched (a Mac).
static BELOW_PIDS: parking_lot::Mutex<std::collections::BTreeSet<u32>> =
    parking_lot::Mutex::new(std::collections::BTreeSet::new());

/// Whether the decoders this thread starts are the agent's, below a play.
pub fn below_now() -> bool {
    BELOW.with(std::cell::Cell::get)
}

/// Runs `work` with the decoders it starts below a play (`below`), or as they are.
pub fn with_below<T>(below: bool, work: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            BELOW.with(|current| current.set(self.0));
        }
    }
    let _restore = Restore(BELOW.with(|current| current.replace(below)));
    work()
}

/// A decoder this thread started for the agent: niced at once (Linux), or listed to go in the background state while a play is watched (a Mac).
fn keep_below(pid: u32) {
    #[cfg(target_os = "linux")]
    // SAFETY: lowering our own child's priority by its pid; a failure leaves it as it was.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, pid as libc::id_t, BACKGROUND_NICE);
    }
    #[cfg(target_os = "macos")]
    {
        let mut listed = BELOW_PIDS.lock();
        listed.insert(pid);
        if playing() {
            darwin_background(pid, true);
        }
    }
}

fn let_go_below(pid: u32) {
    BELOW_PIDS.lock().remove(&pid);
}

/// Puts process `pid` in macOS's background state (efficiency cores, its disk and network behind the rest) or takes it out, as `taskpolicy -b/-B -p` does.
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
fn darwin_background(pid: u32, on: bool) {
    #[cfg(target_os = "macos")]
    {
        const PRIO_DARWIN_PROCESS: libc::c_int = 4;
        const PRIO_DARWIN_BG: libc::c_int = 0x1000;
        // SAFETY: a plain call on our own child by its pid, listed only until it's reaped; a failure leaves it as it was.
        unsafe {
            libc::setpriority(
                PRIO_DARWIN_PROCESS,
                pid as libc::id_t,
                if on { PRIO_DARWIN_BG } else { 0 },
            );
        }
    }
}

/// Whether a person is watching a play on this machine now.
pub fn playing() -> bool {
    PLAYING.load(Ordering::Acquire)
}

/// Marks this thread as what's on screen now (macOS QoS user-interactive):
/// the window's player, which draws each frame as it comes due. At the default
/// class it sat idle up to 134 ms between two 1 ms draws while the server
/// beside it was busy (Nov 15, 18 holds over 50 ms in 160 s of play). Elsewhere, nothing.
pub fn interactive_thread() {
    #[cfg(target_os = "macos")]
    // SAFETY: a plain call on the calling thread, with a constant class and no relative priority.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0);
    }
}

/// A full pipe must not block the child while the owner waits for it. Collect
/// on a dedicated thread. As before, keep any output read before an I/O error.
/// The caller joins only after exit. Dropping a reader never waits for a child.
fn drain<R: Read + Send + 'static, T: Default + Send + 'static>(
    pipe: Option<R>,
    read: fn(&mut R, &mut T) -> std::io::Result<usize>,
) -> Option<std::thread::JoinHandle<T>> {
    pipe.map(|mut pipe| {
        std::thread::spawn(move || {
            let mut output = T::default();
            let _ = read(&mut pipe, &mut output);
            output
        })
    })
}

pub fn drain_text(
    pipe: Option<impl Read + Send + 'static>,
) -> Option<std::thread::JoinHandle<String>> {
    drain(pipe, Read::read_to_string)
}

pub fn drain_bytes(
    pipe: Option<impl Read + Send + 'static>,
) -> Option<std::thread::JoinHandle<Vec<u8>>> {
    drain(pipe, Read::read_to_end)
}

pub fn drained<T: Default>(reader: Option<std::thread::JoinHandle<T>>) -> T {
    reader
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default()
}

/// A tool's final non-empty diagnostic, without the surrounding whitespace.
pub fn last_line<'a>(stderr: &'a str, fallback: &'a str) -> &'a str {
    stderr
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or(fallback)
        .trim()
}

/// What FFmpeg said that names why it failed, from its stderr: its first
/// lines that aren't the knock-on ones every failure ends with ("Nothing was
/// written into output file", "Task finished with error code"…), each without
/// its `[name @ 0x…]` prefix (an encoder's name kept), at most two, joined;
/// else its last line. None when it said nothing. Until Nov 22 only the last
/// line was kept, which is always a knock-on: a beneath export NVENC refused
/// ("Invalid Level") read "Nothing was written…" seventeen times on Linux.
pub fn ffmpeg_said(stderr: &str) -> Option<String> {
    const KNOCK_ON: [&str; 9] = [
        "Nothing was written into output file",
        "Task finished with error code",
        "Terminating thread with return code",
        "Error sending frames to consumers",
        "Could not open encoder before EOF",
        "Conversion failed",
        "Error while filtering",
        "Error while processing the decoded data",
        "Error muxing a packet",
    ];
    let plain = |line: &str| -> String {
        let mut rest = line.trim();
        let mut name: Option<&str> = None;
        while let Some((inside, after)) = rest
            .strip_prefix('[')
            .and_then(|after| after.split_once(']'))
        {
            let Some((own, _)) = inside.split_once(" @ ") else {
                break;
            };
            // An encoder's or decoder's own name ("h264_nvenc"), not FFmpeg's plumbing ("vost#0:0/…", "enc:…").
            if name.is_none() && !own.contains(['#', ':', '/']) {
                name = Some(own);
            }
            rest = after.trim_start();
        }
        match name {
            Some(name) => format!("{name}: {rest}"),
            None => rest.to_owned(),
        }
    };
    let lines: Vec<&str> = stderr
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let mut kept: Vec<String> = Vec::new();
    for line in &lines {
        let line = plain(line);
        if KNOCK_ON.iter().any(|knock| line.contains(knock)) || kept.contains(&line) {
            continue;
        }
        kept.push(line);
        if kept.len() == 2 {
            break;
        }
    }
    if kept.is_empty() {
        return lines.last().map(|line| plain(line));
    }
    let mut said = kept.join("; ");
    if said.len() > 400 {
        let mut end = 400;
        while !said.is_char_boundary(end) {
            end -= 1;
        }
        said.truncate(end);
        said.push('…');
    }
    Some(said)
}

#[cfg(test)]
mod tests {

    /// The muxer can inherit the probe's write end and wait for a mix that
    /// cannot start until the probe returns. Hold those ends just as it did.
    #[test]
    fn a_finished_probe_returns_while_another_process_keeps_its_pipes_open() {
        use std::os::fd::OwnedFd;
        use std::process::{Command, Stdio};

        let (stdout, out) = std::io::pipe().unwrap();
        let (stderr, err) = std::io::pipe().unwrap();
        let held = (out.try_clone().unwrap(), err.try_clone().unwrap());
        let mut child = Command::new("sh")
            .args(["-c", "printf aac_at; printf diagnostic >&2; exit 7"])
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .spawn()
            .unwrap();
        child.stdout = Some(OwnedFd::from(stdout).into());
        child.stderr = Some(OwnedFd::from(stderr).into());
        let (sent, received) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let _ = sent.send(Watched::new(child).output());
        });
        let result = received.recv_timeout(Duration::from_secs(5));
        drop(held);
        reader.join().unwrap();
        let output = result.expect("the probe waited for the muxer").unwrap();
        assert_eq!(output.status.code(), Some(7));
        assert_eq!(output.stdout, b"aac_at");
        assert_eq!(output.stderr, b"diagnostic");
    }

    #[test]
    fn a_probe_can_fill_both_pipes_and_still_return_every_byte() {
        let output = watched_output(std::process::Command::new("sh").args([
            "-c",
            "dd if=/dev/zero bs=4096 count=65 2>/dev/null &&
             dd if=/dev/zero bs=4096 count=67 >&2 2>/dev/null",
        ]))
        .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout.len(), 4096 * 65);
        assert_eq!(output.stderr.len(), 4096 * 67);
        assert!(output.stdout.iter().chain(&output.stderr).all(|b| *b == 0));
    }

    #[test]
    fn stop_reaps_a_quiet_probe_with_only_stderr_piped() {
        let cancel = AtomicBool::new(false);
        killed_on_cancel(&cancel, || {
            let child = std::process::Command::new("sleep")
                .arg("10")
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let mut probe = Watched::new(child);
            cancel.store(true, Ordering::Release);
            let output = probe.output().unwrap();
            assert!(!output.status.success());
            assert!(output.stdout.is_empty() && output.stderr.is_empty());
            assert!(decoders().unwrap().pids.lock().is_empty());
        });
    }

    #[test]
    fn readers_preserve_binary_and_partial_output_without_waiting_on_missing_pipes() {
        struct Failed;
        impl std::io::Read for Failed {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("stopped"))
            }
        }
        let bytes = (0..=255u8).cycle().take(256 * 1024).collect::<Vec<_>>();
        let binary = drain_bytes(Some(std::io::Cursor::new(bytes.clone()).chain(Failed)));
        let text = drain_text(Some("before the error".as_bytes().chain(Failed)));
        assert_eq!(drained(binary), bytes);
        assert_eq!(drained(text), "before the error");
        assert_eq!(drained(drain_text(Some(&b"bad\xff"[..]))), "");
        assert!(drain_text(None::<std::io::Empty>).is_none());
        assert_eq!(last_line("one\n two \r\n   \n", "fallback"), "two");
        assert_eq!(last_line("\n   \n", " fallback "), "fallback");
    }

    #[test]
    fn another_writers_file_and_the_last_save_survive_a_failed_write() {
        let home = std::env::temp_dir().join(format!(
            "edit-write-{}-{}",
            std::process::id(),
            next_file_id()
        ));
        std::fs::create_dir(&home).unwrap();
        let dest = home.join("state");
        let other = home.join(format!("state.{}-{}.tmp", std::process::id(), u64::MAX));
        std::fs::write(&other, b"not ours").unwrap();
        write_atomic(&dest, b"previous").unwrap();
        let (file, guard) = create_sibling(&dest, u64::MAX, &mut std::fs::File::options()).unwrap();
        assert_ne!(guard.path(), other);
        drop(file);
        drop(guard);
        let failed = write_with(&dest, &mut std::fs::File::options(), |file| {
            file.write_all(b"incomplete")?;
            Err(std::io::Error::other("out of space"))
        });
        assert!(failed.is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"previous");
        assert_eq!(std::fs::read(&other).unwrap(), b"not ours");
        assert_eq!(std::fs::read_dir(&home).unwrap().count(), 2);
        write_cache(&dest, b"finished").unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"finished");
        std::fs::remove_dir_all(home).unwrap();
    }

    /// Freed memory is given back the program's allocator's way once one is set (the addon's mimalloc on Linux).
    #[test]
    fn freed_memory_goes_back_the_allocators_way() {
        static CALLED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        fn counted() {
            CALLED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        super::use_give_back(counted);
        super::give_back_memory();
        assert!(CALLED.load(std::sync::atomic::Ordering::SeqCst) >= 1);
    }

    #[test]
    fn workers_wake_the_owner_only_when_every_worker_has_ended() {
        let (first, ended) = completion();
        let second = first.clone();
        drop(first);
        assert!(!ended(Duration::ZERO));
        drop(second);
        assert!(ended(Duration::ZERO));
    }

    #[test]
    fn a_pre_cancelled_job_notifies_and_finishes_without_waiting_a_full_interval() {
        let cancel = AtomicBool::new(true);
        let called = AtomicBool::new(false);
        let (sent, received) = std::sync::mpsc::channel();
        let owner = std::thread::spawn(move || {
            std::thread::scope(|scope| {
                let _watch = watch_cancel(scope, &cancel, Duration::from_secs(60), || {
                    called.store(true, Ordering::Release)
                });
            });
            let _ = sent.send(called.load(Ordering::Acquire));
        });
        assert_eq!(received.recv_timeout(Duration::from_secs(5)), Ok(true));
        owner.join().unwrap();
    }

    /// An export that panics fails (the panic comes back to `catch`) rather than hanging.
    #[test]
    fn a_panicking_export_fails_rather_than_hangs() {
        let (sent, came) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let result = catch("the export", || {
                killed_on_cancel(&cancel, || -> u32 { panic!("a validation error") })
            });
            let _ = sent.send(result.is_err());
        });
        let failed = came.recv_timeout(std::time::Duration::from_secs(10));
        assert_eq!(failed, Ok(true), "the export hung");
    }

    /// A panic while a decoder's read is blocked (a stalled file or download)
    /// fails the export too: the decoder is killed before the scope that
    /// started its reader waits for it.
    #[test]
    fn a_panic_beside_a_blocked_decoder_fails_rather_than_hangs() {
        use std::io::Read;
        let (sent, came) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let result = catch("the export", || {
                killed_on_cancel(&cancel, || {
                    std::thread::scope(|scope| {
                        let _kill = KillOnPanic::new();
                        let (started, reading) = std::sync::mpsc::channel();
                        let decoders = decoders();
                        scope.spawn(move || {
                            with_decoders(decoders, || {
                                let child = std::process::Command::new("sleep")
                                    .arg("600")
                                    .stdout(std::process::Stdio::piped())
                                    .spawn()
                                    .unwrap();
                                let mut decoder = Watched::new(child);
                                let mut out = decoder.child.stdout.take().unwrap();
                                started.send(()).unwrap();
                                let _ = out.read_to_end(&mut Vec::new());
                            });
                        });
                        reading.recv().unwrap();
                        std::thread::sleep(std::time::Duration::from_millis(200));
                        panic!("a validation error");
                    })
                })
            });
            let _ = sent.send(result.is_err());
        });
        let failed = came.recv_timeout(std::time::Duration::from_secs(10));
        assert_eq!(failed, Ok(true), "the export hung");
    }

    use super::*;

    #[test]
    fn a_clean_macs_font_config_escapes_paths_and_repairs_an_incomplete_file() {
        let dir = std::env::temp_dir().join(format!(
            "edit-font-test-{}-{}",
            std::process::id(),
            next_file_id()
        ));
        std::fs::create_dir(&dir).unwrap();
        let home = Path::new("/Users/Music & <SFX>");
        let file = font_config(&dir, home).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("/Users/Music &amp; &lt;SFX&gt;/Library/Fonts"));
        assert!(text.contains("/System/Library/Fonts"));
        std::fs::write(&file, "partial").unwrap();
        assert_eq!(font_config(&dir, home).unwrap(), file);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn every_tool_command_carries_the_systems_certificates() {
        // Bun's process.env never reaches this process's environment (Sphe's M4, Nov 17): each command says it itself.
        for command in [ffmpeg_command(), ffprobe_command()] {
            let given = command
                .get_envs()
                .find(|(name, _)| *name == "SSL_CERT_FILE")
                .and_then(|(_, value)| value.map(|value| value.to_os_string()));
            match (
                std::env::var_os("SSL_CERT_FILE").filter(|value| !value.is_empty()),
                certificates(),
            ) {
                // Set already: inherited as it is.
                (Some(_), _) => assert_eq!(given, None),
                (None, Some(file)) => assert_eq!(given, Some(OsString::from(file))),
                (None, None) => assert_eq!(given, None),
            }
        }
    }

    #[test]
    fn each_writer_has_its_own_partial_file() {
        let dir = std::env::temp_dir().join(format!(
            "edit-partial-{}-{}",
            std::process::id(),
            next_file_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let light = dir.join("preview-light.mp4");
        let (first, second) = (partial(&light, "mp4"), partial(&light, "mp4"));
        assert_ne!(first, second);
        let name = first.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with("preview-light.") && name.ends_with(".partial.mp4"),
            "{name}"
        );
        // Left behind an hour ago (the old shared name, another process's), or another file's: only the first two go.
        let old = SystemTime::now() - Duration::from_secs(7200);
        for file in [
            "preview-light.partial.mp4",
            "preview-light.1-0.partial.mp4",
            "preview.1-0.partial.mp4",
            "preview-light.mp4",
        ] {
            let file = std::fs::File::create(dir.join(file)).unwrap();
            file.set_modified(old).unwrap();
        }
        std::fs::write(dir.join("preview-light.2-0.partial.mp4"), b"").unwrap();
        partial(&light, "mp4");
        let mut left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "preview-light.2-0.partial.mp4",
                "preview-light.mp4",
                "preview.1-0.partial.mp4"
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn panics_become_errors() {
        assert_eq!(catch("sum", || 1 + 1), Ok(2));
        let error = catch("job", || -> u8 { panic!("boom") }).unwrap_err();
        assert!(error.contains("job crashed (boom)"), "{error}");
        let error = catch("job", || -> u8 { panic!("{}", String::from("owned")) }).unwrap_err();
        assert!(error.contains("owned"), "{error}");
    }

    /// A shell saying its own niceness (`ps`): what a tool started this way runs at. A Mac's `nice`
    /// won't run without a tool to start, so it can't be asked alone.
    #[test]
    fn background_tools_and_threads_run_below_the_rest() {
        let shell = || {
            let mut command = std::process::Command::new("sh");
            command.args(["-c", "ps -o nice= -p $$"]);
            command
        };
        let niceness = |command: &mut std::process::Command| -> i32 {
            let out = command.output().expect("nice runs");
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse()
                .expect("a niceness")
        };
        let ours = niceness(&mut shell());
        let lowered = niceness(background_command(&mut shell()));
        assert_eq!(lowered, BACKGROUND_NICE.max(ours));
        // A background thread's own work, and what it starts, on Linux (a Mac's QoS isn't a niceness).
        #[cfg(target_os = "linux")]
        {
            let from_thread = std::thread::spawn(move || {
                background_thread();
                let inherited = niceness(&mut shell());
                assert_eq!(niceness(background_command(&mut shell())), inherited);
                inherited
            })
            .join()
            .unwrap();
            assert_eq!(from_thread, BACKGROUND_NICE.max(ours));
            // The thread that asked is left as it was.
            assert_eq!(niceness(&mut shell()), ours);
        }
    }

    /// The agent's looks' decoders (`with_below`): niced as they start on Linux, listed on a Mac to go in the
    /// background state while a play is watched; let go once they're reaped. Any other decoder as it was.
    #[test]
    fn the_agents_decoders_go_below_a_play() {
        let sleeper = || {
            std::process::Command::new("sleep")
                .arg("5")
                .spawn()
                .expect("sleep runs")
        };
        let niceness = |pid: u32| -> i32 {
            let out = std::process::Command::new("ps")
                .args(["-o", "nice=", "-p", &pid.to_string()])
                .output()
                .expect("ps runs");
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse()
                .expect("a niceness")
        };
        let ours = niceness(std::process::id());
        let mut plain = Watched::new(sleeper());
        let mut agents = with_below(true, || Watched::new(sleeper()));
        // Carried into a thread a look starts (decode_all_into's shares), and gone from this one after.
        let mut shared = with_below(true, || {
            let below = below_now();
            std::thread::spawn(move || with_below(below, || Watched::new(sleeper())))
                .join()
                .unwrap()
        });
        assert!(!below_now());
        #[cfg(target_os = "linux")]
        {
            assert_eq!(niceness(plain.child.id()), ours);
            assert_eq!(niceness(agents.child.id()), BACKGROUND_NICE.max(ours));
            assert_eq!(niceness(shared.child.id()), BACKGROUND_NICE.max(ours));
        }
        #[cfg(target_os = "macos")]
        {
            let listed = BELOW_PIDS.lock().clone();
            assert!(listed.contains(&agents.child.id()) && listed.contains(&shared.child.id()));
            assert!(!listed.contains(&plain.child.id()));
        }
        let ids = [agents.child.id(), shared.child.id()];
        plain.stop();
        agents.stop();
        shared.stop();
        assert!(ids.iter().all(|id| !BELOW_PIDS.lock().contains(id)));
        let _ = ours;
    }

    #[test]
    fn playing_is_said_by_the_host() {
        assert!(!playing());
        set_playing(true);
        assert!(playing());
        set_playing(false);
        assert!(!playing());
    }

    /// NVENC refusing a bitrate over H.264's top level (Nov 22): its reason, not the knock-on lines after it.
    #[test]
    fn ffmpegs_reason_is_kept_not_its_last_line() {
        let stderr = "[h264_nvenc @ 0x5ecff358f000] InitializeEncoder failed: invalid param (8): Invalid Level.
[vost#0:0/h264_nvenc @ 0x5ecff358eac0] [enc:h264_nvenc @ 0x5ecff358ef80] Error while opening encoder - maybe incorrect parameters such as bit_rate, rate, width or height.
[vf#0:0 @ 0x5ecff35aa080] Error sending frames to consumers: Invalid argument
[vf#0:0 @ 0x5ecff35aa080] Task finished with error code: -22 (Invalid argument)
[vf#0:0 @ 0x5ecff35aa080] Terminating thread with return code -22 (Invalid argument)
[vost#0:0/h264_nvenc @ 0x5ecff358eac0] [enc:h264_nvenc @ 0x5ecff358ef80] Could not open encoder before EOF
[out#0/mp4 @ 0x5ecff358e5c0] Nothing was written into output file, because at least one of its streams received no packets.
";
        assert_eq!(
            super::ffmpeg_said(stderr).as_deref(),
            Some(
                "h264_nvenc: InitializeEncoder failed: invalid param (8): Invalid Level.; Error while opening encoder - maybe incorrect parameters such as bit_rate, rate, width or height."
            )
        );
        // Only knock-on lines: the last, as before.
        assert_eq!(
            super::ffmpeg_said("[out#0/mp4 @ 0x1] Nothing was written into output file.\n")
                .as_deref(),
            Some("Nothing was written into output file.")
        );
        assert_eq!(super::ffmpeg_said("\n  \n"), None);
        assert_eq!(
            super::ffmpeg_said("pipe:0: Invalid data found when processing input\n").as_deref(),
            Some("pipe:0: Invalid data found when processing input")
        );
    }
}
