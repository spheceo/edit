//! How many exports this computer renders at once (export_capacity.ts; Sphe,
//! Nov 2: "setup a system where if theres enough capacity, we export on the mac
//! many if not we que"). An Apple chip has one video encode engine (M1–M4 and
//! their Pros), two on a Max, four on an Ultra, and two exports on one engine
//! share it, each going half as fast: one export per encode engine
//! (`encode_engines`, from the chip's name), and another starts beside the ones
//! running only while the machine has room for it too:
//!
//!   - memory the system calls available at least 35%, and at least 6 GB of it;
//!   - the CPU not already busy (the minute's load under three quarters of the cores).
//!
//! Otherwise it waits in line, saying what for ("waiting for the encoder"), and
//! is looked at again as the room changes (exports.rs `drain`). Smooth
//! playback's render takes a place as an export does (exports.rs `take_turn`),
//! ahead of the ones in line.
//!
//! Memory is headroom.rs's reading, a few seconds old (macOS's own available
//! share; Linux's MemAvailable), never a program run on an async worker. While
//! it's nearly out (headroom's `tight`) even the first export waits, for at
//! most `TIGHT_WAIT_MS`: someone asked for it, and a wait for ever is worse.
//!
//! The Bun server's `EDIT_LOCAL_EXPORTS` override isn't carried over (one less
//! knob); `Exports::use_most` sets it for tests.

use std::sync::OnceLock;

use crate::headroom::Headroom;
use crate::memory::Level;

const GB: f64 = 1_073_741_824.0;
/// The longest the first export waits for memory that's nearly out; then it goes anyway.
pub const TIGHT_WAIT_MS: u64 = 10 * 60_000;

/// What `no_room` reads of the machine: its chip, and headroom.rs's last reading.
#[derive(Clone, Debug, Default)]
pub struct Machine {
    /// The chip's name: "Apple M4 Pro".
    pub chip: String,
    pub headroom: Headroom,
}

impl Machine {
    /// The share of memory the system calls available, 0–100; `None` when it can't be read.
    pub fn available_percent(&self) -> Option<f64> {
        let memory = self.headroom.memory;
        (memory.total_bytes > 0)
            .then(|| (memory.available_bytes as f64 / memory.total_bytes as f64 * 100.0).round())
    }

    fn total_bytes(&self) -> f64 {
        self.headroom.memory.total_bytes as f64
    }

    fn load(&self) -> f64 {
        self.headroom.load.now
    }

    fn cores(&self) -> usize {
        self.headroom.load.cores.max(1)
    }
}

/// This computer's chip, read once: a Mac's `machdep.cpu.brand_string`, Linux's `/proc/cpuinfo` model name.
/// Blocking the first time (a program on a Mac): asked first off the async workers (`exports::attach`).
pub fn chip() -> &'static str {
    static CHIP: OnceLock<String> = OnceLock::new();
    CHIP.get_or_init(|| {
        if cfg!(target_os = "macos") {
            let argv = ["sysctl", "-n", "machdep.cpu.brand_string"].map(str::to_owned);
            return crate::process::run(&argv, std::time::Duration::from_secs(3))
                .ok()
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
                .unwrap_or_default();
        }
        std::fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|text| {
                text.lines()
                    .find(|line| line.starts_with("model name"))
                    .and_then(|line| line.split_once(':'))
                    .map(|(_, name)| name.trim().to_owned())
            })
            .unwrap_or_default()
    })
}

/// The video encode engines of a chip by its name: an Ultra four, a Max two, any other one.
pub fn encode_engines(chip: &str) -> usize {
    let words: Vec<String> = chip
        .split(|char: char| !char.is_ascii_alphanumeric() && char != '_')
        .map(str::to_lowercase)
        .collect();
    if words.iter().any(|word| word == "ultra") {
        4
    } else if words.iter().any(|word| word == "max") {
        2
    } else {
        1
    }
}

/// The most exports this computer renders at once: one per encode engine, unless set (`set`, at most 6).
pub fn most_at_once(machine: &Machine, set: Option<usize>) -> usize {
    match set {
        Some(set) if set >= 1 => set.min(6),
        _ => encode_engines(&machine.chip),
    }
}

/// Why another export can't start beside the `running` ones now (`None`: it can). `tight_since` is when memory was
/// first seen nearly out with the first export waiting on it, kept by the caller.
pub fn no_room(
    running: usize,
    machine: &Machine,
    set: Option<usize>,
    tight_since: &mut Option<u64>,
    now: u64,
    this_machine: &str,
) -> Option<String> {
    if running == 0 {
        if machine.headroom.memory.level != Level::Tight {
            *tight_since = None;
            return None;
        }
        let since = *tight_since.get_or_insert(now);
        if now.saturating_sub(since) >= TIGHT_WAIT_MS {
            return None;
        }
        return Some(format!("waiting for memory ({this_machine} is nearly out)"));
    }
    let most = most_at_once(machine, set);
    if running >= most {
        return Some(if most == 1 {
            format!("waiting for the encoder ({this_machine} has one)")
        } else {
            format!("waiting for an encoder ({this_machine} has {most})")
        });
    }
    let Some(percent) = machine.available_percent() else {
        return Some(format!("{this_machine}'s free memory can't be read"));
    };
    let available = percent / 100.0 * machine.total_bytes();
    if percent < 35.0 || available < 6.0 * GB {
        return Some(format!(
            "waiting for memory ({}% free, {:.1} GB)",
            percent.round(),
            available / GB
        ));
    }
    let busy = machine.load() / machine.cores() as f64;
    if busy > 0.75 {
        return Some(format!(
            "waiting for {} to be less busy (load {:.1} on {} cores)",
            the_machine(this_machine),
            machine.load(),
            machine.cores()
        ));
    }
    None
}

/// "the Mac" / "the PC", as a sentence's middle names the machine.
fn the_machine(this_machine: &str) -> &'static str {
    if this_machine.contains("Mac") {
        "the Mac"
    } else {
        "the PC"
    }
}

/// How the machine stood when an export started beside others, for the log.
pub fn standing(machine: &Machine) -> String {
    format!(
        "{}% memory free, load {:.1} on {} cores",
        machine
            .available_percent()
            .map_or_else(|| "?".to_owned(), |percent| percent.round().to_string()),
        machine.load(),
        machine.cores()
    )
}

/// This computer, as people call it: a Mac's a Mac, anything else a PC (the page's words: web platform.ts).
pub const THIS_MACHINE: &str = if cfg!(target_os = "macos") {
    "this Mac"
} else {
    "this PC"
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headroom::{Load, MemoryNow};

    fn machine(chip: &str, available_gb: f64, total_gb: f64, load: f64, cores: usize) -> Machine {
        Machine {
            chip: chip.to_owned(),
            headroom: Headroom {
                load: Load {
                    now: load,
                    cores,
                    ..Load::default()
                },
                memory: MemoryNow {
                    available_bytes: (available_gb * GB) as u64,
                    total_bytes: (total_gb * GB) as u64,
                    level: Level::Ok,
                },
                ..Headroom::default()
            },
        }
    }

    #[test]
    fn encode_engines_follow_the_chip() {
        assert_eq!(encode_engines("Apple M2 Ultra"), 4);
        assert_eq!(encode_engines("Apple M4 Max"), 2);
        assert_eq!(encode_engines("Apple M4 Pro"), 1);
        assert_eq!(encode_engines("AMD Ryzen 9 7950X"), 1);
        // "Maximus" isn't a Max.
        assert_eq!(encode_engines("Maximus 3000"), 1);
    }

    #[test]
    fn another_export_waits_for_an_encoder_memory_and_the_cpu() {
        let mut tight = None;
        let pro = machine("Apple M4 Pro", 20.0, 48.0, 2.0, 12);
        assert_eq!(no_room(0, &pro, None, &mut tight, 0, "this Mac"), None);
        assert_eq!(
            no_room(1, &pro, None, &mut tight, 0, "this Mac").as_deref(),
            Some("waiting for the encoder (this Mac has one)")
        );
        let max = machine("Apple M4 Max", 20.0, 48.0, 2.0, 12);
        assert_eq!(no_room(1, &max, None, &mut tight, 0, "this Mac"), None);
        assert_eq!(
            no_room(2, &max, None, &mut tight, 0, "this Mac").as_deref(),
            Some("waiting for an encoder (this Mac has 2)")
        );
        let short = machine("Apple M4 Max", 5.0, 48.0, 2.0, 12);
        assert_eq!(
            no_room(1, &short, None, &mut tight, 0, "this Mac").as_deref(),
            Some("waiting for memory (10% free, 4.8 GB)")
        );
        let busy = machine("Apple M4 Max", 30.0, 48.0, 11.0, 12);
        assert_eq!(
            no_room(1, &busy, None, &mut tight, 0, "this Mac").as_deref(),
            Some("waiting for the Mac to be less busy (load 11.0 on 12 cores)")
        );
        assert_eq!(no_room(1, &pro, Some(2), &mut tight, 0, "this Mac"), None);
    }

    #[test]
    fn the_first_export_waits_on_tight_memory_for_ten_minutes_at_most() {
        let mut tight = None;
        let mut nearly_out = machine("Apple M4", 0.5, 16.0, 1.0, 8);
        nearly_out.headroom.memory.level = Level::Tight;
        assert!(no_room(0, &nearly_out, None, &mut tight, 1_000, "this Mac").is_some());
        assert!(no_room(
            0,
            &nearly_out,
            None,
            &mut tight,
            1_000 + TIGHT_WAIT_MS - 1,
            "this Mac"
        )
        .is_some());
        assert_eq!(
            no_room(
                0,
                &nearly_out,
                None,
                &mut tight,
                1_000 + TIGHT_WAIT_MS,
                "this Mac"
            ),
            None
        );
    }
}
