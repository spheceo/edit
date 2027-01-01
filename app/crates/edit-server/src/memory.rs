//! Whether this machine is short of memory (memory.ts), as macOS judges it:
//! its own pressure level (normal, warn, critical: what Activity Monitor
//! colours), never the free-pages count. On Linux the kernel's measures stand
//! in for it (MemAvailable, the worker's cgroup v2 limits and PSI stalls). The
//! window shows a quiet "Low memory" chip while it's low, naming the app
//! (other than Edit) using the most.
//!
//! Low once the pressure has been yellow for 30 s, or at once when it's red;
//! over after a minute back at normal. Read as the pages ask, at most every
//! 5 s; unread for 30 s, what was judged is stale and starts again.
//!
//! Also the whole machine's memory as headroom reads it (`read_memory`,
//! `level_of`: ok, low, tight), and what a process of Edit's is (`process_kind`).
//!
//!   GET /api/memory   { low: false } | { low: true, critical, app: { name, bytes } | null }

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::files::now_ms;

/// macOS's `kern.memorystatus_vm_pressure_level`: 1 normal, 2 warn, 4 critical.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pressure {
    Normal,
    Warn,
    Critical,
}

/// The judged pressure (`judge`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryState {
    pub low: bool,
    pub critical: bool,
    /// When the pressure last went above normal (`None` while normal).
    pub raised_at: Option<u64>,
    /// When it came back to normal while low.
    pub calm_at: Option<u64>,
}

pub const WARN_FOR_MS: u64 = 30_000;
pub const CALM_FOR_MS: u64 = 60_000;
const READ_EVERY_MS: u64 = 5_000;
/// The biggest app is looked up again at most this often while low.
const APP_EVERY_MS: u64 = 30_000;

/// The state after reading `pressure` at `now`.
pub fn judge(state: MemoryState, pressure: Pressure, now: u64) -> MemoryState {
    if pressure == Pressure::Normal {
        if !state.low {
            return MemoryState::default();
        }
        let calm_at = state.calm_at.unwrap_or(now);
        if now.saturating_sub(calm_at) >= CALM_FOR_MS {
            return MemoryState::default();
        }
        return MemoryState {
            low: true,
            critical: false,
            raised_at: None,
            calm_at: Some(calm_at),
        };
    }
    let raised_at = state.raised_at.unwrap_or(now);
    let critical = pressure == Pressure::Critical;
    MemoryState {
        low: state.low || critical || now.saturating_sub(raised_at) >= WARN_FOR_MS,
        critical,
        raised_at: Some(raised_at),
        calm_at: None,
    }
}

/// The machine's memory as read once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    pub pressure: Pressure,
    pub available_bytes: u64,
    pub total_bytes: u64,
}

/// A Mac's `sysctl -n kern.memorystatus_level kern.memorystatus_vm_pressure_level`: the available share (0–100), then the level.
pub fn mac_reading(text: &str, total_bytes: u64) -> Option<Reading> {
    let mut words = text.split_whitespace().map(|word| word.parse::<i64>().ok());
    let share = words
        .next()
        .flatten()
        .filter(|share| (0..=100).contains(share))?;
    let level = words.next().flatten();
    let share = u64::try_from(share).ok()?;
    Some(Reading {
        pressure: match level {
            Some(4) => Pressure::Critical,
            Some(2) => Pressure::Warn,
            _ => Pressure::Normal,
        },
        available_bytes: total_bytes / 100 * share + total_bytes % 100 * share / 100,
        total_bytes,
    })
}

/// A `/proc/meminfo` field in kB.
pub(crate) fn meminfo_kb(meminfo: &str, name: &str) -> Option<u64> {
    meminfo.lines().find_map(|line| {
        let rest = line.strip_prefix(name)?.strip_prefix(':')?;
        rest.split_whitespace().next()?.parse().ok()
    })
}

/// PSI's `avg10` of a line (`some` or `full`).
fn stalled(psi: &str, kind: &str) -> f64 {
    psi.lines()
        .find_map(|line| {
            let rest = line.strip_prefix(kind)?.trim_start();
            let value = rest.strip_prefix("avg10=")?;
            value.split_whitespace().next()?.parse::<f64>().ok()
        })
        .unwrap_or(0.0)
}

/// macOS's three levels from Linux's measures: red under 5% available or a
/// tenth of the time fully stalled; yellow under 12% or a fifth partly stalled.
pub fn linux_pressure(meminfo: &str, psi: &str) -> Pressure {
    let available = meminfo_kb(meminfo, "MemAvailable");
    let total = meminfo_kb(meminfo, "MemTotal");
    pressure(available.zip(total), psi)
}

fn pressure(reading: Option<(u64, u64)>, psi: &str) -> Pressure {
    let share = match reading {
        Some((available, total)) if total > 0 => available as f64 / total as f64 * 100.0,
        _ => f64::NAN,
    };
    if share < 5.0 || stalled(psi, "full") >= 10.0 {
        return Pressure::Critical;
    }
    if share < 12.0 || stalled(psi, "some") >= 20.0 {
        return Pressure::Warn;
    }
    Pressure::Normal
}

/// Linux's /proc/meminfo and /proc/pressure/memory as a reading (`None` without MemAvailable).
pub fn linux_reading(meminfo: &str, psi: &str) -> Option<Reading> {
    let available = meminfo_kb(meminfo, "MemAvailable")?.checked_mul(1024)?;
    let total = meminfo_kb(meminfo, "MemTotal")?.checked_mul(1024)?;
    if total == 0 {
        return None;
    }
    Some(Reading {
        pressure: pressure(Some((available, total)), psi),
        available_bytes: available,
        total_bytes: total,
    })
}

// A worker can be the only process in its group and still share a tighter
// parent with other workers. Both the smallest capacity and the least room
// remaining matter. Keep host pressure even if the group's own pages are free.
#[cfg(target_os = "linux")]
mod cgroup {
    use super::{linux_reading, pressure, Reading};
    use std::path::{Component, Path};
    use std::sync::atomic::{AtomicU64, Ordering};

    // App::open sizes the scheduler on the blocking pool. Refresh the capacity
    // on the normal headroom samples so a slot check never needs to poll procfs.
    static CAPACITY: AtomicU64 = AtomicU64::new(0);

    pub(super) fn total() -> Option<u64> {
        match CAPACITY.load(Ordering::Relaxed) {
            0 => read().map(|r| r.total_bytes),
            bytes => Some(bytes),
        }
    }

    fn file(path: impl AsRef<Path>) -> String {
        std::fs::read_to_string(path).unwrap_or_default()
    }

    pub(super) fn read() -> Option<Reading> {
        let host = linux_reading(&file("/proc/meminfo"), &file("/proc/pressure/memory"))?;
        let result = bounded(
            host,
            Path::new("/sys/fs/cgroup"),
            &file("/proc/self/cgroup"),
        );
        CAPACITY.store(result.total_bytes, Ordering::Relaxed);
        Some(result)
    }

    fn apply(r: &mut Reading, dir: &Path) {
        // Groups without a hard cap can still be throttled at memory.high.
        // Trust their measured stalls, not a guessed amount of free memory.
        r.pressure = r
            .pressure
            .max(pressure(None, &file(dir.join("memory.pressure"))));
        let Ok(limit) = file(dir.join("memory.max")).trim().parse::<u64>() else {
            return;
        };
        if limit == 0 {
            return;
        }
        r.total_bytes = r.total_bytes.min(limit);
        r.available_bytes = r.available_bytes.min(limit);
        let Ok(used) = file(dir.join("memory.current")).trim().parse::<u64>() else {
            return;
        };
        // Streaming footage fills the file cache. Only count clean inactive
        // file pages as reclaimable, never active pages or tmpfs.
        let stats = file(dir.join("memory.stat"));
        let bytes = |key: &str| {
            stats
                .lines()
                .find_map(|s| s.strip_prefix(key)?.trim().parse::<u64>().ok())
                .unwrap_or_default()
        };
        let cold = bytes("inactive_file ")
            .saturating_sub(bytes("file_dirty "))
            .saturating_sub(bytes("file_writeback "));
        let room = limit.saturating_sub(used.saturating_sub(cold));
        r.available_bytes = r.available_bytes.min(room);
        r.pressure = r.pressure.max(pressure(Some((room, limit)), ""));
    }

    pub(super) fn bounded(mut r: Reading, root: &Path, membership: &str) -> Reading {
        let Some(path) = membership.lines().find_map(|s| s.strip_prefix("0::/")) else {
            return r;
        };
        if !Path::new(path)
            .components()
            .all(|p| matches!(p, Component::Normal(_)))
        {
            return r;
        }
        let dir = root.join(path);
        for ancestor in dir.ancestors().take_while(|a| a.starts_with(root)) {
            apply(&mut r, ancestor);
        }
        r
    }
}

/// Linux reports resident pages and may include more fields after that.
/// A missing reading is distinct from zero for the host's peak fallback.
pub(crate) fn resident_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
        let pages = statm.split_whitespace().nth(1)?.parse::<u64>().ok()?;
        // SAFETY: sysconf reads a constant of this system.
        let size = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(4096);
        pages.checked_mul(size)
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// All of this machine's memory.
pub fn total_memory() -> u64 {
    #[cfg(target_os = "linux")]
    if let Some(bytes) = cgroup::total() {
        return bytes;
    }
    #[cfg(unix)]
    {
        // SAFETY: sysconf only reads constants of the system.
        let (pages, size) = unsafe {
            (
                libc::sysconf(libc::_SC_PHYS_PAGES),
                libc::sysconf(libc::_SC_PAGESIZE),
            )
        };
        if let (Ok(pages), Ok(size)) = (u64::try_from(pages), u64::try_from(size)) {
            return pages.saturating_mul(size);
        }
    }
    0
}

/// This machine's memory now (blocking: a file or a program); `None` where it can't be read.
pub fn read_memory() -> Option<Reading> {
    #[cfg(target_os = "linux")]
    {
        cgroup::read()
    }
    #[cfg(target_os = "macos")]
    {
        let said = crate::process::output_of(
            &[
                "sysctl",
                "-n",
                "kern.memorystatus_level",
                "kern.memorystatus_vm_pressure_level",
            ],
            Duration::from_secs(5),
        )?;
        mac_reading(&said, total_memory())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    None
}

/// The machine's memory in a word.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    #[default]
    Ok,
    Low,
    Tight,
}

impl Level {
    pub fn word(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Low => "low",
            Self::Tight => "tight",
        }
    }
}

/// Under this much available the machine is nearly out, whatever its share or the system's level.
pub const TIGHT_BYTES: u64 = 1 << 30;
/// Under this much (or under `LOW_SHARE` of it all, when that's more) it's short.
pub const LOW_BYTES: u64 = 2 << 30;
pub const LOW_SHARE: f64 = 0.08;

/// Tight on red or under 1 GB; low while the system says short or under 2 GB (8% of a big machine); else ok.
pub fn level_of(state: MemoryState, reading: &Reading) -> Level {
    if state.critical || reading.available_bytes < TIGHT_BYTES {
        return Level::Tight;
    }
    let low_line = (LOW_BYTES as f64).max(LOW_SHARE * reading.total_bytes as f64);
    if state.low || (reading.available_bytes as f64) < low_line {
        return Level::Low;
    }
    Level::Ok
}

/// What a process of Edit's is, by its command line: what the memory record and a report count it as.
pub fn process_kind(command: &str) -> String {
    let program = command.split_whitespace().next().unwrap_or("");
    let name = program.rsplit('/').next().unwrap_or(program);
    let lower = command.to_lowercase();
    if name == "ffmpeg" || name == "ffprobe" {
        return "FFmpeg".to_owned();
    }
    if name.to_lowercase().contains("claude")
        || lower.contains("claude-code")
        || lower.contains("claude-agent-sdk")
    {
        return "Claude Code".to_owned();
    }
    if lower.contains("chrom") || lower.contains("google chrome") || lower.contains("msedge") {
        return "Chrome".to_owned();
    }
    if name.to_lowercase().contains("webkit") {
        return "WebKit".to_owned();
    }
    if name == "Edit" || name == "edit-window" {
        return "window".to_owned();
    }
    if name.to_lowercase().starts_with("python") {
        return "Python".to_owned();
    }
    let shell = name.strip_prefix('-').unwrap_or(name);
    if ["sh", "bash", "zsh", "dash", "fish"].contains(&shell) {
        return "shell".to_owned();
    }
    let own: String = name
        .trim_start_matches(['-', '[', '('])
        .trim_end_matches([']', ')'])
        .chars()
        .take(32)
        .collect();
    if own.is_empty() {
        "other".to_owned()
    } else {
        own
    }
}

/// The app using the most memory, other than Edit.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct BigApp {
    pub name: String,
    pub bytes: u64,
}

/// One process as `ps` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub pid: u32,
    pub ppid: u32,
    pub bytes: u64,
    pub command: String,
}

/// `ps`'s rows: pid, ppid, RSS in KB, then the command.
pub fn parse_processes(text: &str) -> Vec<Row> {
    text.lines()
        .filter_map(|line| {
            let mut rest = line.trim_start();
            let mut number = || -> Option<u64> {
                let end = rest.find(char::is_whitespace)?;
                let value = rest.get(..end)?.parse().ok()?;
                rest = rest.get(end..)?.trim_start();
                Some(value)
            };
            let pid = u32::try_from(number()?).ok()?;
            let ppid = u32::try_from(number()?).ok()?;
            let kb = number()?;
            let command = rest.trim();
            (!command.is_empty()).then(|| Row {
                pid,
                ppid,
                bytes: kb * 1024,
                command: command.to_owned(),
            })
        })
        .collect()
}

/// The pids of `root` and everything it started.
pub fn tree_pids(rows: &[Row], root: u32) -> HashSet<u32> {
    let mut mine = HashSet::from([root]);
    let mut grew = true;
    while grew {
        grew = false;
        for row in rows {
            if !mine.contains(&row.pid) && mine.contains(&row.ppid) {
                mine.insert(row.pid);
                grew = true;
            }
        }
    }
    mine
}

/// Linux's biggest app other than Edit (`ps -eo pid=,ppid=,rss=,comm=`): the command using the most, its processes added up.
pub fn biggest_linux_app(ps: &str, server: u32) -> Option<BigApp> {
    let rows = parse_processes(ps);
    let edits = tree_pids(&rows, server);
    let mut by_name: HashMap<&str, u64> = HashMap::new();
    for row in rows.iter().filter(|row| !edits.contains(&row.pid)) {
        *by_name.entry(row.command.as_str()).or_default() += row.bytes;
    }
    let (name, bytes) = by_name
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))?;
    Some(BigApp {
        name: if name == "chrome" {
            "Google Chrome".to_owned()
        } else {
            name.to_owned()
        },
        bytes,
    })
}

/// Each process's footprint (`top -l 1 -stats pid,mem`) by pid.
pub fn footprints(top: &str) -> HashMap<u32, u64> {
    let mut used = HashMap::new();
    for line in top.lines() {
        let mut words = line.split_whitespace();
        let (Some(pid), Some(mem), None) = (words.next(), words.next(), words.next()) else {
            continue;
        };
        let Ok(pid) = pid.parse::<u32>() else {
            continue;
        };
        let mem = mem.trim_end_matches(['+', '-']);
        let Some(unit) = mem.chars().last() else {
            continue;
        };
        let scale: f64 = match unit {
            'B' => 1.0,
            'K' => 1024.0,
            'M' => 1024.0 * 1024.0,
            'G' => 1024.0 * 1024.0 * 1024.0,
            _ => continue,
        };
        let Some(Ok(number)) = mem.get(..mem.len() - 1).map(str::parse::<f64>) else {
            continue;
        };
        used.insert(pid, (number * scale) as u64);
    }
    used
}

/// The app using the most memory other than Edit on a Mac: footprints summed by the outermost `.app` (`ps -axo pid=,comm=`).
pub fn biggest_mac_app(top: &str, paths: &str, edit: Option<&str>) -> Option<BigApp> {
    let used = footprints(top);
    let mut apps: HashMap<String, u64> = HashMap::new();
    for line in paths.lines() {
        let line = line.trim_start();
        let Some((pid, path)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let Ok(pid) = pid.parse::<u32>() else {
            continue;
        };
        let path = path.trim();
        let Some(at) = path.find(".app") else {
            continue;
        };
        let end = at + ".app".len();
        if !matches!(path.get(end..end + 1), None | Some("/")) {
            continue;
        }
        let Some(bundle) = path.get(..end) else {
            continue;
        };
        if Some(bundle) == edit {
            continue;
        }
        *apps.entry(bundle.to_owned()).or_default() += used.get(&pid).copied().unwrap_or(0);
    }
    let (bundle, bytes) = apps
        .into_iter()
        .filter(|(_, bytes)| *bytes > 0)
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))?;
    let name = bundle.rsplit('/').next().unwrap_or(&bundle);
    Some(BigApp {
        name: name.strip_suffix(".app").unwrap_or(name).to_owned(),
        bytes,
    })
}

/// The Edit.app this server runs from, if it does.
fn edit_bundle() -> Option<String> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let text = exe.to_str()?;
    let at = text.find(".app/")?;
    text.get(..at + ".app".len()).map(str::to_owned)
}

/// The biggest app other than Edit now (blocking: `ps`, and `top` on a Mac).
pub fn read_biggest_app() -> Option<BigApp> {
    let time = Duration::from_secs(5);
    if cfg!(target_os = "linux") {
        let ps = crate::process::output_of(&["ps", "-eo", "pid=,ppid=,rss=,comm="], time)?;
        return biggest_linux_app(&ps, std::process::id());
    }
    let top = crate::process::output_of(&["top", "-l", "1", "-stats", "pid,mem"], time)?;
    let paths = crate::process::output_of(&["ps", "-axo", "pid=,comm="], time)?;
    biggest_mac_app(&top, &paths, edit_bundle().as_deref())
}

#[derive(Default)]
struct Guard {
    state: MemoryState,
    app: Option<BigApp>,
    app_at: u64,
    read_at: u64,
}

/// `/api/memory`'s side: the judged pressure, read as the pages ask.
#[derive(Default)]
pub struct Memory {
    questions: Questions,
    guard: Mutex<Guard>,
    reading: tokio::sync::Mutex<()>,
}

// Standalone questions share one limit while the system is short of memory.
// Interactive edit-agent turns have their own schedule and never wait here.
#[derive(Default)]
struct Questions {
    running: Mutex<usize>,
    changed: tokio::sync::Notify,
}

pub(crate) struct QuestionSlot<'a>(&'a Questions);
impl Drop for QuestionSlot<'_> {
    fn drop(&mut self) {
        *self.0.running.lock() -= 1;
        self.0.changed.notify_waiters();
    }
}
impl Questions {
    fn take(&self, normal: bool) -> Option<QuestionSlot<'_>> {
        let mut active = self.running.lock();
        if !normal && *active >= 3 {
            return None;
        }
        *active += 1;
        Some(QuestionSlot(self))
    }
    async fn acquire<F: std::future::Future<Output = Pressure>>(
        &self,
        label: &str,
        read: impl Fn() -> F,
    ) -> QuestionSlot<'_> {
        let mut told = false;
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(place) = self.take(false) {
                return place;
            }
            if let Some(place) = self.take(read().await == Pressure::Normal) {
                return place;
            }
            if !told {
                crate::diag::info!(
                    "memory",
                    "{label}: waiting for memory while other Claude questions finish"
                );
                told = true;
            }
            tokio::select! {
                ()=notified=>{},
                ()=tokio::time::sleep(std::time::Duration::from_secs(5))=>{},
            }
        }
    }
}

impl Memory {
    pub(crate) async fn claude_turn(&self, label: &str) -> QuestionSlot<'_> {
        self.questions
            .acquire(label, || async {
                crate::blocking_default(read_memory)
                    .await
                    .map_or(Pressure::Normal, |r| r.pressure)
            })
            .await
    }
}

impl Memory {
    /// What `/api/memory` answers (reads at most every 5 s however many ask; blocking reads on the blocking pool).
    pub async fn answer(&self) -> serde_json::Value {
        if !cfg!(any(target_os = "macos", target_os = "linux")) {
            return serde_json::json!({ "low": false });
        }
        let _one = self.reading.lock().await;
        let now = now_ms();
        let due = {
            let mut guard = self.guard.lock();
            let due = now.saturating_sub(guard.read_at) >= READ_EVERY_MS;
            if due {
                // Unread a while (no page asking): what was judged then is stale.
                if guard.read_at != 0 && now.saturating_sub(guard.read_at) > 6 * READ_EVERY_MS {
                    guard.state = MemoryState::default();
                }
                guard.read_at = now;
            }
            due
        };
        if due {
            let pressure = crate::blocking_default(read_memory)
                .await
                .map_or(Pressure::Normal, |reading| reading.pressure);
            let wants_app = {
                let mut guard = self.guard.lock();
                guard.state = judge(guard.state, pressure, now);
                if !guard.state.low {
                    guard.app = None;
                    guard.app_at = 0;
                    false
                } else if now.saturating_sub(guard.app_at) >= APP_EVERY_MS {
                    guard.app_at = now;
                    true
                } else {
                    false
                }
            };
            if wants_app {
                let app = crate::blocking_default(read_biggest_app).await;
                self.guard.lock().app = app;
            }
        }
        let guard = self.guard.lock();
        if guard.state.low {
            serde_json::json!({ "low": true, "critical": guard.state.critical, "app": guard.app })
        } else {
            serde_json::json!({ "low": false })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_worker_sees_tight_ancestors_and_recovers_after_their_work_finishes() {
        const GIB: u64 = 1 << 30;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let parent = root.join("pool");
        let worker = parent.join("editor");
        std::fs::create_dir_all(&worker).unwrap();
        let host = Reading {
            pressure: Pressure::Normal,
            available_bytes: 28 * GIB,
            total_bytes: 32 * GIB,
        };
        let read = |host| cgroup::bounded(host, root, "2:cpu:/pool\n0::/pool/editor\n");
        std::fs::write(root.join("memory.max"), "max\n").unwrap();
        assert_eq!(read(host), host);
        let parent_load = parent.join("memory.current");
        std::fs::write(parent.join("memory.max"), (8 * GIB).to_string()).unwrap();
        std::fs::write(&parent_load, (8 * GIB - 1).to_string()).unwrap();
        std::fs::write(worker.join("memory.max"), (4 * GIB).to_string()).unwrap();
        std::fs::write(worker.join("memory.current"), GIB.to_string()).unwrap();
        let tight = read(host);
        assert_eq!(tight.total_bytes, 4 * GIB);
        assert_eq!(tight.available_bytes, 1);
        assert_eq!(tight.pressure, Pressure::Critical);
        assert_eq!(level_of(MemoryState::default(), &tight), Level::Tight);
        std::fs::write(parent_load, (3 * GIB).to_string()).unwrap();
        let good = read(host);
        assert_eq!(good.available_bytes, 3 * GIB);
        assert_eq!(good.pressure, Pressure::Normal);
        assert_eq!(crate::agent::slots::agent_cap(good.total_bytes), 1);
        assert_eq!(crate::browser::slots::budget_for(32, good.total_bytes), 2);
        assert_eq!(crate::scheduler::heavy_budget(32, good.total_bytes), 1);
        let busy = Reading {
            pressure: Pressure::Warn,
            available_bytes: GIB,
            ..host
        };
        assert_eq!(read(busy).available_bytes, GIB);
        assert_eq!(read(busy).pressure, Pressure::Warn);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_worker_counts_clean_inactive_pages_and_stalls_at_the_container_root() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let host = Reading {
            pressure: Pressure::Normal,
            available_bytes: 8000,
            total_bytes: 16000,
        };
        let read = || cgroup::bounded(host, root, "0::/\n");
        std::fs::write(root.join("memory.max"), "4000\n").unwrap();
        std::fs::write(root.join("memory.current"), "4100\n").unwrap();
        assert_eq!(read().available_bytes, 0);
        std::fs::write(
            root.join("memory.stat"),
            "active_file 900\nshmem 100\ninactive_file 2100\nfile_dirty 300\nfile_writeback 100\n",
        )
        .unwrap();
        assert_eq!(read().available_bytes, 1600);
        assert_eq!(read().pressure, Pressure::Normal);
        std::fs::write(root.join("memory.pressure"), "full avg10=12.0 avg60=1.0\n").unwrap();
        assert_eq!(read().pressure, Pressure::Critical);
        assert_eq!(cgroup::bounded(host, root, "0::/../elsewhere"), host);
        assert_eq!(cgroup::bounded(host, root, "1:memory:/"), host);
        std::fs::write(root.join("memory.max"), "max").unwrap();
        assert_eq!(read().total_bytes, host.total_bytes);
        assert_eq!(read().pressure, Pressure::Critical);
        std::fs::write(root.join("memory.pressure"), "full avg10=0\n").unwrap();
        assert_eq!(read(), host);
    }

    #[test]
    fn pressure_is_judged_with_holds() {
        let calm = MemoryState::default();
        let warned = judge(calm, Pressure::Warn, 1000);
        assert!(!warned.low);
        assert!(judge(warned, Pressure::Warn, 1000 + WARN_FOR_MS).low);
        let red = judge(calm, Pressure::Critical, 5);
        assert!(red.low && red.critical);
        let calming = judge(red, Pressure::Normal, 10);
        assert!(calming.low && !calming.critical);
        assert_eq!(
            judge(calming, Pressure::Normal, 10 + CALM_FOR_MS),
            MemoryState::default()
        );
    }

    #[test]
    fn linux_readings_and_levels() {
        let meminfo =
            "MemTotal:       16000000 kB\nMemFree:  100 kB\nMemAvailable:    1500000 kB\n";
        let reading =
            linux_reading(meminfo, "some avg10=0.00 avg60=0.00\nfull avg10=0.00\n").unwrap();
        assert_eq!(reading.pressure, Pressure::Warn);
        assert_eq!(reading.available_bytes, 1_536_000_000);
        assert_eq!(level_of(MemoryState::default(), &reading), Level::Low);
        assert_eq!(
            linux_pressure(
                "MemTotal: 100 kB\nMemAvailable: 50 kB\n",
                "full avg10=12.5 avg60=1"
            ),
            Pressure::Critical
        );
        assert_eq!(linux_reading("MemTotal: 5 kB\n", ""), None);
        let mac = mac_reading("40 2\n", 1000).unwrap();
        assert_eq!((mac.available_bytes, mac.pressure), (400, Pressure::Warn));
    }

    #[test]
    fn kinds_and_biggest_apps() {
        assert_eq!(process_kind("/usr/bin/ffmpeg -i x"), "FFmpeg");
        assert_eq!(
            process_kind("/opt/google/chrome/chrome --type=renderer"),
            "Chrome"
        );
        assert_eq!(process_kind("-bash"), "shell");
        assert_eq!(process_kind("[kthreadd]"), "kthreadd");
        // As memory.ts reads it: the name after the last slash.
        assert_eq!(process_kind("[kworker/0:1]"), "0:1");
        assert_eq!(process_kind("node /x/claude-code/cli.js"), "Claude Code");
        let ps = "  1     0  1000 systemd\n 10     1  5000 edit-server\n 11    10  9000 ffmpeg\n 20     1  3000 chrome\n 21    20  4000 chrome\n";
        assert_eq!(
            biggest_linux_app(ps, 10),
            Some(BigApp {
                name: "Google Chrome".into(),
                bytes: 7000 * 1024
            })
        );
        let top = "PID MEM\n5 1.5G\n6 200M+\n";
        let paths = "5 /Applications/Slack.app/Contents/MacOS/Slack\n6 /Applications/Edit.app/Contents/MacOS/edit\n";
        assert_eq!(
            biggest_mac_app(top, paths, Some("/Applications/Edit.app")).map(|app| app.name),
            Some("Slack".into())
        );
    }
}

#[cfg(test)]
mod question_tests {
    use super::*;

    #[tokio::test]
    async fn a_waiter_can_stop_or_take_one_released_place_while_memory_is_short() {
        let gate = Questions::default();
        let short = || async { Pressure::Critical };
        let a = gate.acquire("a", short).await;
        let b = gate.acquire("b", short).await;
        let c = gate.acquire("c", short).await;
        let wide = gate.acquire("d", || async { Pressure::Normal }).await;
        drop(wide);
        assert!(tokio::time::timeout(
            std::time::Duration::from_millis(10),
            gate.acquire("cancelled", short)
        )
        .await
        .is_err());
        assert_eq!(*gate.running.lock(), 3);
        let waiter = gate.acquire("next", short);
        tokio::pin!(waiter);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(10), &mut waiter)
                .await
                .is_err()
        );
        drop(a);
        let next = tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .unwrap();
        assert_eq!(*gate.running.lock(), 3);
        drop((b, c, next));
        assert_eq!(*gate.running.lock(), 0);
    }
}
