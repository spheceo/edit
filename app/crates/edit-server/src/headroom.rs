//! How much this machine has to give right now, and whether a piece of work
//! may take it (headroom.ts; Sphe, Nov 30: heavy work waits for ~15 minutes
//! of nobody at the machine, small work may run beside the person while the
//! load is flat and memory allows, laptops on battery take nothing).
//!
//! Read every 5 s while anything has asked in the last two minutes, else
//! every minute (the memory record's pace), each read a few cheap programs
//! or files on the blocking pool:
//! - idle: a Mac's IOHIDSystem `HIDIdleTime`; Linux's logind (`loginctl
//!   show-user`: IdleHint, IdleSinceHint, Display). A Linux machine with no
//!   graphical session is a server nobody sits at: idle since it started.
//!   Under WSL only Edit's own window counts. Edit's window used
//!   (`/api/presence`) counts as the person everywhere.
//! - load: the minute's load average, kept five minutes; its trend is the
//!   last third against the first.
//! - memory: `memory::read_memory`, judged into ok, low and tight.
//! - power: `pmset -g ps` on a Mac; /sys/class/power_supply on Linux (no
//!   battery at all is a desktop or a server: mains). Every 30 s.
//! - GPU: a Mac's IOAccelerator "Device Utilization %"; Linux's `nvidia-smi`
//!   (one at a time, 3 s at most, never while the engine has the card marked
//!   down) or a card's `gpu_busy_percent`. Every 30 s. How many GPU contexts
//!   the card takes (`edit_engine::gpu::cap`: 3 when its PCI BAR1, read from
//!   sysfs, is 256 MiB or less) is said once at the start.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Serialize;

use crate::files::now_ms;
use crate::memory::{self, Level, MemoryState, Pressure};

/// Heavy work (exports, renders) waits for this much of nobody at the machine.
pub const HEAVY_IDLE_SECONDS: u64 = 15 * 60;
/// Input within this long is the person at the machine now.
pub const ACTIVE_SECONDS: u64 = 60;
/// Memory kept free beside any work that says what it needs.
pub const RESERVE_BYTES: u64 = 1 << 30;
/// How long the load's trend looks back.
pub const TREND_MS: u64 = 5 * 60_000;
/// Read this often while something asks, else every `SLOW_EVERY`.
const EVERY: Duration = Duration::from_secs(5);
const SLOW_EVERY: Duration = Duration::from_secs(60);
const ASKED_WITHIN_MS: u64 = 2 * 60_000;
/// Power and the GPU change slowly and cost a program each: read this often at most.
const SLOW_PARTS_MS: u64 = 30_000;
/// A program asked about the machine gets this long.
const PROGRAM_TIME: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Trend {
    #[default]
    Flat,
    Rising,
    Falling,
}

#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Power {
    Mains,
    Battery,
    #[default]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq)]
pub struct Load {
    pub now: f64,
    pub trend: Trend,
    pub cores: usize,
}

#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MemoryNow {
    pub available_bytes: u64,
    pub total_bytes: u64,
    pub level: Level,
}

/// The machine as last read.
#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Headroom {
    /// How long nobody has used this computer, for Edit's own waits alone: never written, sent or said.
    #[serde(skip_serializing)]
    pub idle_seconds: u64,
    #[serde(skip_serializing)]
    pub user_active: bool,
    pub load: Load,
    pub memory: MemoryNow,
    pub power: Power,
    /// 0..1 where measurable.
    pub gpu_busy: Option<f64>,
}

// ── Reading the machine (pure) ──

/// A Mac's `ioreg -c IOHIDSystem -r -d 1 -k HIDIdleTime`: seconds since the last input.
pub fn mac_idle_seconds(ioreg: &str) -> Option<f64> {
    let at = ioreg.find("\"HIDIdleTime\"")?;
    let rest = ioreg.get(at + "\"HIDIdleTime\"".len()..)?.trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let nanos: f64 = digits.parse().ok()?;
    Some(nanos / 1e9)
}

/// Idle as logind says it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Idle {
    pub idle_seconds: f64,
    pub headless: bool,
}

/// Linux's `loginctl show-user <uid> -p Display -p IdleHint -p IdleSinceHint`; `None` when it says nothing.
pub fn logind_idle(text: &str, now_ms: u64, uptime_seconds: f64) -> Option<Idle> {
    let said: std::collections::HashMap<&str, &str> = text
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(name, value)| (name.trim(), value.trim()))
        .collect();
    if !said.contains_key("IdleHint") && !said.contains_key("Display") {
        return None;
    }
    if said.get("Display").copied().unwrap_or("").is_empty() {
        return Some(Idle {
            idle_seconds: uptime_seconds,
            headless: true,
        });
    }
    if said.get("IdleHint").copied() != Some("yes") {
        return Some(Idle {
            idle_seconds: 0.0,
            headless: false,
        });
    }
    let since = said
        .get("IdleSinceHint")
        .and_then(|text| text.parse::<f64>().ok())
        .unwrap_or(0.0)
        / 1000.0;
    Some(Idle {
        idle_seconds: if since > 0.0 {
            ((now_ms as f64 - since) / 1000.0).max(0.0)
        } else {
            0.0
        },
        headless: false,
    })
}

/// A Mac's `pmset -g ps`.
pub fn mac_power(pmset: &str) -> Power {
    let Some(at) = pmset.find("Now drawing from '") else {
        return Power::Unknown;
    };
    let rest = pmset.get(at + "Now drawing from '".len()..).unwrap_or("");
    let from = rest.split('\'').next().unwrap_or("").to_lowercase();
    if from.contains("ac power") {
        Power::Mains
    } else if from.contains("battery") {
        Power::Battery
    } else {
        Power::Unknown
    }
}

/// One of /sys/class/power_supply's entries.
#[derive(Clone, Debug, Default)]
pub struct Supply {
    pub kind: String,
    pub online: String,
    pub status: String,
}

/// Linux's power: on mains when a mains supply is online, or when there's no battery at all.
pub fn linux_power(supplies: &[Supply]) -> Power {
    let starts = |text: &str, with: &str| text.to_lowercase().starts_with(with);
    if supplies.iter().any(|one| {
        (starts(&one.kind, "mains") || starts(&one.kind, "usb")) && one.online.trim() == "1"
    }) {
        return Power::Mains;
    }
    let batteries: Vec<&Supply> = supplies
        .iter()
        .filter(|one| one.kind.eq_ignore_ascii_case("battery"))
        .collect();
    if batteries.is_empty() {
        return Power::Mains;
    }
    let status = |one: &Supply| one.status.to_lowercase();
    if batteries
        .iter()
        .any(|one| status(one).contains("discharging"))
    {
        return Power::Battery;
    }
    if batteries.iter().any(|one| {
        let status = status(one);
        status.contains("charging") || status.contains("full") || status.contains("not charging")
    }) {
        Power::Mains
    } else {
        Power::Unknown
    }
}

/// The busiest of a Mac's GPUs (`"Device Utilization %" = N`), 0..1.
pub fn mac_gpu(ioreg: &str) -> Option<f64> {
    let key = "\"Device Utilization %\"";
    let mut most: Option<f64> = None;
    let mut rest = ioreg;
    while let Some(at) = rest.find(key) {
        rest = rest.get(at + key.len()..).unwrap_or("");
        let value = rest.trim_start().strip_prefix('=').map(str::trim_start);
        if let Some(value) = value {
            let digits: String = value.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(number) = digits.parse::<f64>() {
                most = Some(most.map_or(number, |most: f64| most.max(number)));
            }
        }
    }
    most.map(|most| (most / 100.0).min(1.0))
}

/// The busiest of the percentages `nvidia-smi … utilization.gpu` or `gpu_busy_percent` give, 0..1.
pub fn percent_gpu(text: &str) -> Option<f64> {
    text.lines()
        .filter_map(|line| {
            let number: String = line
                .trim()
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            number.parse::<f64>().ok()
        })
        .fold(None, |most: Option<f64>, one| {
            Some(most.map_or(one, |most| most.max(one)))
        })
        .map(|most| (most / 100.0).min(1.0))
}

/// The trend of the loads read lately: the last third's average against the first's.
pub fn trend_of(loads: &[(u64, f64)], cores: usize) -> Trend {
    let (Some(first), Some(last)) = (loads.first(), loads.last()) else {
        return Trend::Flat;
    };
    if loads.len() < 3 || last.0.saturating_sub(first.0) < 60_000 {
        return Trend::Flat;
    }
    let third = (loads.len() / 3).max(1);
    let mean = |some: &[(u64, f64)]| some.iter().map(|one| one.1).sum::<f64>() / some.len() as f64;
    let change = mean(loads.get(loads.len() - third..).unwrap_or(&[]))
        - mean(loads.get(..third).unwrap_or(&[]));
    let worth = (0.1 * cores as f64).max(0.5);
    if change > worth {
        Trend::Rising
    } else if change < -worth {
        Trend::Falling
    } else {
        Trend::Flat
    }
}

fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / f64::from(1u32 << 30))
}

/// How big a piece of work is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    Small,
    Heavy,
}

/// Whether work of `size` may start on a machine standing as `room` (`memory_bytes`: what it's known to take); why not.
pub fn decide(room: &Headroom, size: Size, memory_bytes: Option<u64>) -> Result<(), String> {
    if room.power == Power::Battery {
        return Err("on battery".to_owned());
    }
    let available = room.memory.available_bytes;
    match room.memory.level {
        Level::Tight => {
            return Err(format!(
                "memory is nearly out ({} available)",
                gb(available)
            ))
        }
        Level::Low => return Err(format!("memory is short ({} available)", gb(available))),
        Level::Ok => {}
    }
    if let Some(bytes) = memory_bytes.filter(|bytes| *bytes > 0) {
        if bytes + RESERVE_BYTES > available {
            return Err(format!(
                "needs about {} of memory, {} available",
                gb(bytes),
                gb(available)
            ));
        }
    }
    if size == Size::Heavy {
        if room.idle_seconds < HEAVY_IDLE_SECONDS {
            return Err("Edit is in use".to_owned());
        }
        return Ok(());
    }
    if room.load.trend == Trend::Rising {
        return Err(format!(
            "the load is rising ({:.1} on {} cores)",
            room.load.now, room.load.cores
        ));
    }
    if room.load.now >= 0.9 * room.load.cores as f64 {
        return Err(format!(
            "busy (load {:.1} on {} cores)",
            room.load.now, room.load.cores
        ));
    }
    Ok(())
}

// ── The readers (blocking) ──

/// The system's one-minute load.
pub fn load_now() -> f64 {
    #[cfg(unix)]
    {
        let mut loads = [0.0_f64; 3];
        // SAFETY: getloadavg writes at most `nelem` doubles into the array we own.
        let got = unsafe { libc::getloadavg(loads.as_mut_ptr(), 1) };
        if got >= 1 {
            return loads.first().copied().unwrap_or(0.0);
        }
    }
    0.0
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, std::num::NonZero::get)
}

/// Seconds since the machine started.
fn uptime() -> f64 {
    std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|text| text.split_whitespace().next()?.parse().ok())
        .unwrap_or(0.0)
}

fn wsl() -> bool {
    cfg!(target_os = "linux")
        && (std::env::var_os("WSL_DISTRO_NAME").is_some()
            || std::path::Path::new("/dev/dxg").exists())
}

fn output(argv: &[&str]) -> String {
    crate::process::output_of(argv, PROGRAM_TIME).unwrap_or_default()
}

fn read_idle() -> Option<Idle> {
    if cfg!(target_os = "macos") {
        let seconds = mac_idle_seconds(&output(&[
            "ioreg",
            "-c",
            "IOHIDSystem",
            "-r",
            "-d",
            "1",
            "-k",
            "HIDIdleTime",
        ]))?;
        return Some(Idle {
            idle_seconds: seconds,
            headless: false,
        });
    }
    if !cfg!(target_os = "linux") || wsl() {
        return None;
    }
    #[cfg(unix)]
    // SAFETY: getuid has no preconditions and can't fail.
    let uid = unsafe { libc::getuid() };
    #[cfg(not(unix))]
    let uid = 0;
    let uid = uid.to_string();
    let said = output(&[
        "loginctl",
        "show-user",
        &uid,
        "-p",
        "Display",
        "-p",
        "IdleHint",
        "-p",
        "IdleSinceHint",
    ]);
    // No logind at all (a container, a minimal server): nobody sits at it.
    Some(logind_idle(&said, now_ms(), uptime()).unwrap_or(Idle {
        idle_seconds: uptime(),
        headless: true,
    }))
}

fn read_power() -> Power {
    if cfg!(target_os = "macos") {
        return mac_power(&output(&["pmset", "-g", "ps"]));
    }
    if !cfg!(target_os = "linux") {
        return Power::Unknown;
    }
    let root = std::path::Path::new("/sys/class/power_supply");
    let Ok(entries) = std::fs::read_dir(root) else {
        return linux_power(&[]);
    };
    let read = |dir: &std::path::Path, part: &str| {
        std::fs::read_to_string(dir.join(part))
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    let supplies: Vec<Supply> = entries
        .flatten()
        .map(|entry| {
            let dir = entry.path();
            Supply {
                kind: read(&dir, "type"),
                online: read(&dir, "online"),
                status: read(&dir, "status"),
            }
        })
        .collect();
    linux_power(&supplies)
}

/// A single driver probe across all running copies of Edit. The child
/// inherits the advisory lock, so a process stuck in the driver still owns
/// it after a server restart. A separate reaper handles a late exit.
fn driver_load(
    program: &std::path::Path,
    folder: &std::path::Path,
    limit: Duration,
) -> Option<Result<String, &'static str>> {
    use std::io::{Read, Seek};
    use std::process::{Command, Stdio};
    std::fs::create_dir_all(folder).ok()?;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(folder.join("driver.lock"))
        .ok()?;
    lock.try_lock().ok()?;
    let mut output = tempfile::tempfile().ok()?;
    let mut child = Command::new(program)
        .args([
            "--query-gpu=utilization.gpu",
            "--format=csv,noheader,nounits",
        ])
        .stdin(lock.try_clone().ok()?)
        .stdout(output.try_clone().ok()?)
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                let mut text = String::new();
                output.rewind().ok()?;
                output.take(4096).read_to_string(&mut text).ok()?;
                return Some(Ok(text));
            }
            Ok(Some(_)) => return Some(Err("nvidia-smi failed")),
            Ok(None) if started.elapsed() < limit => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = std::thread::Builder::new()
                    .name("GPU probe reaper".to_owned())
                    .spawn(move || {
                        let _ = child.wait();
                        drop(lock);
                    });
                return Some(Err("nvidia-smi did not answer in time"));
            }
        }
    }
}

fn read_gpu() -> Option<f64> {
    if cfg!(target_os = "macos") {
        return mac_gpu(&output(&["ioreg", "-r", "-d", "1", "-c", "IOAccelerator"]));
    }
    if !cfg!(target_os = "linux") {
        return None;
    }
    if edit_engine::gpu::may_probe() {
        if let Some(program) = crate::process::which("nvidia-smi") {
            let since = now_ms();
            if let Some(reply) =
                driver_load(&program, &edit_engine::gpu::dir(), Duration::from_secs(10))
            {
                edit_engine::gpu::driver_answer(
                    since,
                    match &reply {
                        Ok(_) => Ok(()),
                        Err(error) => Err(*error),
                    },
                );
                if let Some(busy) = reply.ok().and_then(|text| percent_gpu(&text)) {
                    return Some(busy);
                }
            }
        }
    }
    let cards = std::fs::read_dir("/sys/class/drm").ok()?;
    let read: Vec<String> = cards
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.strip_prefix("card").is_some_and(|rest| {
                !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit())
            })
        })
        .filter_map(|entry| {
            std::fs::read_to_string(entry.path().join("device/gpu_busy_percent")).ok()
        })
        .collect();
    percent_gpu(&read.join("\n"))
}

// ── The sample ──

#[derive(Default)]
struct Inner {
    sample: Option<Headroom>,
    headless: bool,
    loads: Vec<(u64, f64)>,
    judged: MemoryState,
    power: Power,
    gpu: Option<f64>,
    slow_at: u64,
}

/// The machine's headroom, read on a loop (`run`) and asked of anywhere.
pub struct Watch {
    inner: Mutex<Inner>,
    asked_at: AtomicU64,
    started: Instant,
    /// Wakes the loop from the slow pace when something asks again.
    woken: tokio::sync::Notify,
}

impl Default for Watch {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            asked_at: AtomicU64::new(0),
            started: Instant::now(),
            woken: tokio::sync::Notify::new(),
        }
    }
}

impl Watch {
    /// Reads the machine once (blocking). `window_used_at`: when Edit's window was last used (ms), if ever.
    pub fn read(&self, window_used_at: Option<u64>) -> Headroom {
        let now = now_ms();
        let slow = now.saturating_sub(self.inner.lock().slow_at) >= SLOW_PARTS_MS;
        let idle = read_idle();
        let measured = memory::read_memory();
        let (power, gpu) = if slow {
            (Some(read_power()), Some(read_gpu()))
        } else {
            (None, None)
        };
        let cores = cores();
        let load = load_now();
        let mut inner = self.inner.lock();
        if slow {
            inner.slow_at = now;
        }
        if let Some(power) = power {
            inner.power = power;
        }
        if let Some(gpu) = gpu {
            inner.gpu = gpu;
        }
        inner.loads.push((now, load));
        inner
            .loads
            .retain(|one| now.saturating_sub(one.0) <= TREND_MS);
        // Memory that can't be read holds nothing back.
        let total = memory::total_memory();
        let reading = measured.unwrap_or(memory::Reading {
            pressure: Pressure::Normal,
            available_bytes: total,
            total_bytes: total,
        });
        inner.judged = memory::judge(inner.judged, reading.pressure, now);
        let level = memory::level_of(inner.judged, &reading);
        inner.headless = idle.is_some_and(|idle| idle.headless);
        let since_window =
            window_used_at.map_or(f64::INFINITY, |at| now.saturating_sub(at) as f64 / 1000.0);
        let machine_idle = idle.map_or(
            if cfg!(target_os = "linux") && wsl() {
                f64::INFINITY
            } else {
                0.0
            },
            |idle| idle.idle_seconds,
        );
        let mut idle_seconds = machine_idle.min(since_window);
        if !idle_seconds.is_finite() {
            idle_seconds = self.started.elapsed().as_secs_f64();
        }
        let before = inner.sample;
        let sample = Headroom {
            idle_seconds: idle_seconds.round() as u64,
            user_active: idle_seconds < ACTIVE_SECONDS as f64,
            load: Load {
                now: load,
                trend: trend_of(&inner.loads, cores),
                cores,
            },
            memory: MemoryNow {
                available_bytes: reading.available_bytes,
                total_bytes: reading.total_bytes,
                level,
            },
            power: inner.power,
            gpu_busy: inner.gpu,
        };
        inner.sample = Some(sample);
        drop(inner);
        if before.is_some_and(|before| before.memory.level != level) {
            crate::diag::info(
                "headroom",
                &format!(
                    "memory {} ({} available of {})",
                    level.word(),
                    gb(reading.available_bytes),
                    gb(reading.total_bytes)
                ),
            );
        }
        sample
    }

    /// The machine as last read; before the first read, nothing known and the machine in use.
    pub fn headroom(&self) -> Headroom {
        self.asked();
        self.inner.lock().sample.unwrap_or_else(|| {
            let total = memory::total_memory();
            Headroom {
                idle_seconds: 0,
                user_active: true,
                load: Load {
                    now: load_now(),
                    trend: Trend::Flat,
                    cores: cores(),
                },
                memory: MemoryNow {
                    available_bytes: total,
                    total_bytes: total,
                    level: Level::Ok,
                },
                power: Power::Unknown,
                gpu_busy: None,
            }
        })
    }

    /// Whether work of `size` may run here now, and if not, why.
    pub fn may_run(&self, size: Size, memory_bytes: Option<u64>) -> Result<(), String> {
        self.asked();
        let sample = self.inner.lock().sample;
        match sample {
            None => Err("still reading this machine's headroom".to_owned()),
            Some(sample) => decide(&sample, size, memory_bytes),
        }
    }

    /// Whether this machine has nobody at it (a Linux server with no graphical session).
    pub fn headless(&self) -> bool {
        self.inner.lock().headless
    }

    fn asked(&self) {
        let now = now_ms();
        let was = self.asked_at.swap(now, Ordering::Relaxed);
        if now.saturating_sub(was) > ASKED_WITHIN_MS {
            self.woken.notify_one();
        }
    }

    /// How long until the next read.
    fn pace(&self) -> Duration {
        if now_ms().saturating_sub(self.asked_at.load(Ordering::Relaxed)) <= ASKED_WITHIN_MS {
            EVERY
        } else {
            SLOW_EVERY
        }
    }

    /// Reads the machine until the server stops: each sample handed to `sampled` (the memory record).
    pub async fn run(
        self: std::sync::Arc<Self>,
        window_used_at: impl Fn() -> Option<u64> + Send + Sync + 'static,
        sampled: impl Fn(&Headroom) + Send + Sync + 'static,
    ) {
        let sampled = std::sync::Arc::new(sampled);
        crate::diag::info(
            "headroom",
            &format!(
                "GPU contexts at most {}{}",
                edit_engine::gpu::cap(),
                edit_engine::gpu::bar1_mib()
                    .map(|mib| format!(" (PCI BAR1 {mib} MiB)"))
                    .unwrap_or_default()
            ),
        );
        loop {
            let watch = std::sync::Arc::clone(&self);
            let used = window_used_at();
            let sampled = std::sync::Arc::clone(&sampled);
            let read = tokio::task::spawn_blocking(move || {
                let sample = watch.read(used);
                sampled(&sample);
            })
            .await;
            if read.is_err() {
                crate::diag::warn("headroom", "reading the machine crashed; trying again");
            }
            let pace = self.pace();
            tokio::select! {
                () = tokio::time::sleep(pace) => {}
                () = self.woken.notified() => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn driver_reads_are_exclusive_and_bounded() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("gpu");
        let install = |source: &str| {
            std::fs::write(&program, source).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        };
        install("#!/bin/sh\necho 75\n");
        let lock = std::fs::File::create(dir.path().join("driver.lock")).unwrap();
        lock.try_lock().unwrap();
        let limit = Duration::from_secs(2);
        assert!(driver_load(&program, dir.path(), limit).is_none());
        drop(lock);
        assert_eq!(
            driver_load(&program, dir.path(), limit),
            Some(Ok("75\n".into()))
        );
        install("#!/bin/sh\nexec sleep 5\n");
        assert_eq!(
            driver_load(&program, dir.path(), Duration::from_millis(75)),
            Some(Err("nvidia-smi did not answer in time"))
        );
    }

    fn room() -> Headroom {
        Headroom {
            idle_seconds: 0,
            user_active: true,
            load: Load {
                now: 1.0,
                trend: Trend::Flat,
                cores: 8,
            },
            memory: MemoryNow {
                available_bytes: 8 << 30,
                total_bytes: 16 << 30,
                level: Level::Ok,
            },
            power: Power::Mains,
            gpu_busy: None,
        }
    }

    #[test]
    fn work_waits_as_headroom_ts_says() {
        let mut room = room();
        assert_eq!(decide(&room, Size::Small, None), Ok(()));
        assert_eq!(
            decide(&room, Size::Heavy, None),
            Err("Edit is in use".into())
        );
        assert_eq!(
            decide(&room, Size::Small, Some(8 << 30)),
            Err("needs about 8.0 GB of memory, 8.0 GB available".into())
        );
        room.idle_seconds = HEAVY_IDLE_SECONDS;
        assert_eq!(decide(&room, Size::Heavy, None), Ok(()));
        room.load.trend = Trend::Rising;
        assert_eq!(
            decide(&room, Size::Small, None),
            Err("the load is rising (1.0 on 8 cores)".into())
        );
        room.power = Power::Battery;
        assert_eq!(decide(&room, Size::Small, None), Err("on battery".into()));
    }

    #[test]
    fn the_machine_is_read_from_its_programs_words() {
        assert_eq!(
            mac_idle_seconds(r#"  |   "HIDIdleTime" = 2500000000"#),
            Some(2.5)
        );
        let idle = logind_idle(
            "Display=c2\nIdleHint=yes\nIdleSinceHint=1000000\n",
            61_000,
            5.0,
        )
        .unwrap();
        assert_eq!(idle.idle_seconds, 60.0);
        assert!(
            logind_idle("Display=\nIdleHint=no\n", 0, 9.0)
                .unwrap()
                .headless
        );
        assert_eq!(logind_idle("", 0, 1.0), None);
        assert_eq!(
            mac_power("Now drawing from 'Battery Power'\n -InternalBattery"),
            Power::Battery
        );
        assert_eq!(linux_power(&[]), Power::Mains);
        let battery = Supply {
            kind: "Battery".into(),
            online: String::new(),
            status: "Discharging".into(),
        };
        assert_eq!(linux_power(&[battery]), Power::Battery);
        assert_eq!(
            mac_gpu(r#""Device Utilization %"=12, "Device Utilization %" = 40"#),
            Some(0.4)
        );
        assert_eq!(percent_gpu("12\n 87 \n"), Some(0.87));
        assert_eq!(percent_gpu("[N/A]"), None);
        let rising: Vec<(u64, f64)> = (0..9).map(|at| (at * 20_000, at as f64)).collect();
        assert_eq!(trend_of(&rising, 8), Trend::Rising);
        assert_eq!(trend_of(&rising[..2], 8), Trend::Flat);
    }
}
