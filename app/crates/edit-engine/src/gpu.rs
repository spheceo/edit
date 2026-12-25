//! The NVIDIA card, shared by every Edit on the machine (#113, Dec 6): the
//! engine's half of apps/server/src/gpu.ts, which says why. The same
//! machine-wide folder (`dir`, never the temp folder: tests move that):
//!
//! - `slots/<ms>-<pid>-<tag>`, one per GPU context held (an FFmpeg's CUDA
//!   decode or NVENC encode, a Chrome on the card), holding what it's for; one
//!   whose process is gone is removed by whoever looks next. At most `CAP`
//!   are taken for work that can go either way (`take`: a proxy, a light
//!   preview); work whose encoder can't change part-way is counted beyond it
//!   (`hold`: an export, a chunked export's chunks, a clean).
//! - `down.json`: the card stopped answering (since when, why, this boot).
//!   Nothing new goes on it meanwhile (`nvenc`); the server's `nvidia-smi`
//!   marks it up again once it answers.
//!
//! Whether NVENC answers at all is asked once a process, with a hard end
//! (`CHECK`): a check that outlives it marks the card down and is left,
//! never waited on (it was `status()`, which a wedged driver held for good).
//! Off in tests (`allow`, the server's test/setup.ts through the addon): no
//! check, nothing on the card. Nothing here on a Mac.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;

/// GPU contexts at once on the machine for work that can go to the CPU instead (gpu.ts `CAP`, which says why six).
pub const CAP: usize = 6;
/// Safer cap when NVIDIA PCI BAR1 is <= 256 MiB (Resizable BAR off): prevents BAR1 address-space exhaustion
/// (`CUDA_ERROR_OUT_OF_MEMORY`) and NVIDIA driver hangs when the desktop + wgpu share the 256 MiB window.
pub const SMALL_BAR1_CAP: usize = 3;
/// How long an NVENC check gets before the card counts as not responding.
const CHECK: Duration = Duration::from_secs(15);

/// Reads the NVIDIA GPU's PCI BAR1 aperture size in MiB from Linux sysfs (`resource` line 2),
/// without spawning `nvidia-smi`. Returns `None` on non-Linux or non-PCI (e.g. WSL).
pub fn bar1_mib() -> Option<u64> {
    static BAR1: OnceLock<Option<u64>> = OnceLock::new();
    *BAR1.get_or_init(|| {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let entries = std::fs::read_dir("/sys/bus/pci/devices").ok()?;
        for entry in entries.flatten() {
            let p = entry.path();
            let vendor = std::fs::read_to_string(p.join("vendor")).ok()?;
            if vendor.trim() != "0x10de" {
                continue;
            }
            let class = std::fs::read_to_string(p.join("class")).unwrap_or_default();
            let class = class.trim();
            if !class.starts_with("0x0300") && !class.starts_with("0x0302") {
                continue;
            }
            if let Ok(resource) = std::fs::read_to_string(p.join("resource")) {
                if let Some(mib) = parse_bar1_mib(&resource) {
                    return Some(mib);
                }
            }
        }
        None
    })
}

/// Parses PCI BAR1 size (MiB) from `/sys/bus/pci/devices/<bdf>/resource` (2nd line = BAR1).
fn parse_bar1_mib(resource: &str) -> Option<u64> {
    let line = resource.lines().nth(1)?;
    let mut parts = line.split_whitespace();
    let start = u64::from_str_radix(parts.next()?.strip_prefix("0x")?, 16).ok()?;
    let end = u64::from_str_radix(parts.next()?.strip_prefix("0x")?, 16).ok()?;
    if end <= start {
        return None;
    }
    Some((end - start + 1) / (1024 * 1024))
}

/// Whether the card's window to the computer (NVIDIA's BAR1) is a small one, 256 MiB or less.
pub fn small_window() -> bool {
    bar1_mib().is_some_and(|mib| mib <= 256)
}

/// Effective GPU context cap on this machine (3 when NVIDIA BAR1 <= 256 MiB, else `CAP`).
pub fn cap() -> usize {
    if small_window() {
        SMALL_BAR1_CAP
    } else {
        CAP
    }
}

/// Whether this process may put work on the card: off in the engine's own tests and the server's (`allow`).
static ALLOWED: AtomicBool = AtomicBool::new(!cfg!(test));

/// Turns the card on or off for this process (the server's tests turn it off through the addon).
pub fn allow(on: bool) {
    ALLOWED.store(on, Ordering::Relaxed);
}

/// The machine-wide folder (per user: another's files can't be removed).
pub fn dir() -> PathBuf {
    // SAFETY: getuid has no preconditions and can't fail.
    #[cfg(unix)]
    let uid = unsafe { libc::getuid() };
    #[cfg(not(unix))]
    let uid = 0;
    PathBuf::from(format!("/tmp/edit-gpu-{uid}"))
}

/// NVIDIA's driver here: Linux's, or WSL's device.
fn nvidia_here() -> bool {
    cfg!(target_os = "linux")
        && (Path::new("/dev/nvidiactl").exists() || Path::new("/dev/dxg").exists())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

fn boot_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .map(|text| text.trim().to_owned())
            .unwrap_or_default()
    })
}

fn alive(pid: i32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: signal 0 only asks whether the process is there.
        let there = unsafe { libc::kill(pid, 0) } == 0;
        there || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

// ── The card down ──

static READ: Mutex<Option<(Instant, Option<u64>)>> = Mutex::new(None);
static KNOWN: Mutex<Option<bool>> = Mutex::new(None);

/// When the card was last known down (`down.json`, read at most every two seconds): its `since`, or None.
pub fn down() -> Option<u64> {
    let mut read = READ.lock();
    if let Some((at, said)) = *read {
        if at.elapsed() < Duration::from_secs(2) {
            return said;
        }
    }
    let said = std::fs::read_to_string(dir().join("down.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .filter(|value| value.get("boot").and_then(|boot| boot.as_str()) == Some(boot_id()))
        .and_then(|value| value.get("since").and_then(serde_json::Value::as_f64))
        .map(|since| since as u64);
    *read = Some((Instant::now(), said));
    said
}

fn mark_down(since: u64, why: &str) {
    if down().is_some_and(|was| was <= since) {
        return;
    }
    let _ = std::fs::create_dir_all(dir());
    let text = serde_json::json!({ "since": since, "why": why, "boot": boot_id() }).to_string();
    if std::fs::write(dir().join("down.json"), text).is_ok() {
        *READ.lock() = Some((Instant::now(), Some(since)));
        crate::log::warn(
            "gpu",
            format!("the card isn't responding ({why}): new work runs on the CPU"),
        );
    }
}

/// Result of the server's bounded driver check. A newer NVENC timeout
/// takes precedence over a probe that was already running.
pub fn driver_answer(started: u64, result: Result<(), &str>) {
    if !may_probe() {
        return;
    }
    if let Err(why) = result {
        mark_down(started, why);
        return;
    }
    *READ.lock() = None;
    if down().is_some_and(|since| since <= started)
        && std::fs::remove_file(dir().join("down.json")).is_ok()
    {
        *READ.lock() = None;
        *KNOWN.lock() = None;
        crate::log::info("gpu", "GPU responding again".to_owned());
    }
}

/// The server checks periodically even if the card was marked down.
pub fn may_probe() -> bool {
    ALLOWED.load(Ordering::Relaxed) && nvidia_here()
}

// ── NVENC ──

/// Whether NVENC answers here: asked once a process (its answer kept when it's
/// one), never while the card is off or down, `CHECK` at most.
fn nvenc_answers() -> bool {
    let mut known = KNOWN.lock();
    if let Some(answer) = *known {
        return answer;
    }
    if !ALLOWED.load(Ordering::Relaxed) || down().is_some() {
        return false;
    }
    // A session on the card while it's asked, counted.
    let _slot = claim("NVENC check", true);
    let mut answered = true;
    for codec in ["h264_nvenc", "hevc_nvenc"] {
        match check(codec) {
            Some(true) => {}
            Some(false) => {
                answered = false;
                break;
            }
            None => return false,
        }
    }
    *known = Some(answered);
    answered
}

/// One frame through `codec`: whether it encoded, None when it didn't answer in time (the card marked down, the
/// FFmpeg killed and left: one in D state can't be waited for).
fn check(codec: &str) -> Option<bool> {
    let began = now_ms();
    let mut child = crate::util::ffmpeg_command()
        .args([
            "-hide_banner",
            "-v",
            "error",
            "-nostdin",
            "-f",
            "lavfi",
            "-i",
            "color=black:s=256x144:r=30:d=0.1",
            "-frames:v",
            "1",
            "-c:v",
            codec,
            "-f",
            "null",
            "/dev/null",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let until = Instant::now() + CHECK;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status.success()),
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(25)),
            _ => break,
        }
    }
    let _ = child.kill();
    mark_down(
        began,
        &format!("{codec} didn't answer in {} s", CHECK.as_secs()),
    );
    // Not waited on: a process stuck in the driver never ends.
    std::mem::forget(child);
    None
}

/// Whether work may go on NVENC now: allowed, NVIDIA's driver here, the card answering and NVENC with it.
/// `export::encoders().nvenc` is this, beside FFmpeg having the encoders.
pub fn nvenc() -> bool {
    ALLOWED.load(Ordering::Relaxed) && nvidia_here() && down().is_none() && nvenc_answers()
}

// ── The budget ──

/// A place in the machine's budget: given back when dropped.
#[derive(Debug)]
pub struct Slot {
    path: PathBuf,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The slots held on the machine now, oldest first; those whose process is gone are removed on the way.
fn held() -> Vec<String> {
    let slots = dir().join("slots");
    let Ok(entries) = std::fs::read_dir(&slots) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect();
    names.sort();
    names.retain(|name| {
        let pid = name
            .split('-')
            .nth(1)
            .and_then(|pid| pid.parse::<i32>().ok());
        let live = pid.is_some_and(|pid| pid > 0 && alive(pid));
        if !live {
            let _ = std::fs::remove_file(slots.join(name));
        }
        live
    });
    names
}

/// A full session budget is temporary. A disabled or unavailable encoder
/// should go directly to software instead of waiting on a slot.
pub(crate) fn budget_full() -> bool {
    nvenc() && held().len() >= cap()
}

/// Places left in the budget now, for work that can use several.
pub(crate) fn free() -> usize {
    cap().saturating_sub(held().len())
}

fn claim(label: &str, over: bool) -> Option<Slot> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let limit = cap();
    if !over && held().len() >= limit {
        return None;
    }
    let slots = dir().join("slots");
    std::fs::create_dir_all(&slots).ok()?;
    let name = format!(
        "{:013}-{}-r{}",
        now_ms(),
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let path = slots.join(&name);
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .and_then(|mut file| std::io::Write::write_all(&mut file, label.as_bytes()))
        .ok()?;
    let slot = Slot { path };
    // Two that looked at once: the older names keep theirs.
    if !over
        && held()
            .iter()
            .position(|one| *one == name)
            .is_none_or(|at| at >= limit)
    {
        return None;
    }
    Some(slot)
}

/// A slot of the card for work that can run on the CPU instead (a proxy): None when NVENC can't be used now or the
/// machine's budget is full, and the work takes the CPU path.
pub fn take(label: &str) -> Option<Slot> {
    if !nvenc() {
        return None;
    }
    claim(label, false)
}

/// A slot of the card for work already set on it (an export's encoder, a chunk of one): counted beyond `CAP` when it
/// must be; None only when NVENC can't be used now.
pub fn hold(label: &str) -> Option<Slot> {
    if !nvenc() {
        return None;
    }
    claim(label, true)
}

#[cfg(test)]
mod tests {
    #[test]
    fn nothing_goes_on_the_card_in_tests() {
        assert!(!super::nvenc());
        assert!(super::take("test").is_none());
        assert!(super::hold("test").is_none());
    }

    #[test]
    fn parses_pci_bar1_aperture_size() {
        let small = "\
0x00000000fb000000 0x00000000fbffffff 0x0000000000040200
0x00000000d0000000 0x00000000dfffffff 0x000000000014220c
";
        assert_eq!(super::parse_bar1_mib(small), Some(256));
        let rebar = "\
0x00000000fb000000 0x00000000fbffffff 0x0000000000040200
0x0000007c00000000 0x0000007dffffffff 0x000000000014220c
";
        assert_eq!(super::parse_bar1_mib(rebar), Some(8192));
    }
}
