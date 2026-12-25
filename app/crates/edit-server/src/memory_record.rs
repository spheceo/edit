//! What Edit held, minute by minute, so the next time a machine runs out of
//! memory it says what of Edit's had grown (memory_record.ts; Nov 30:
//! systemd-oomd killed a Linux Edit and nothing said what had). Other
//! programs are one total: which ones run here is nobody's to record. In
//! `<home>/memory/`:
//!
//! - `record.jsonl`: every minute the server's own memory and its children's
//!   by kind (`memory::process_kind`), with the machine's level and what was
//!   available, turned over at 256 KB into `record.1.jsonl`. The last hour is
//!   kept here too for `edit status`.
//! - `tight-<time>.json`: a snapshot when memory gets tight (at most every 10
//!   minutes, the last five kept): every process of Edit's with its command
//!   line, and how many others there were and what they held together.
//! - `estimates.json`: what each kind of work takes, learned from its runs
//!   (`track` around a run, `estimate` before one): the biggest it took,
//!   eased down 30% a run when it takes less.
//!
//! Freed memory is given back from here too: on Linux the allocator keeps what a
//! burst of work freed, so a server held 2.8 GB on an ordinary minute and up to
//! 6.1 GB (1,750 minutes, Dec 23-24). Once it holds `GIVE_BACK_AFTER` more than
//! the least it has come down to, and nobody is at the computer or memory is
//! short, it's handed back (`edit_engine::util::give_back_memory`). What a job
//! still running holds can't be, so it's tried again every `GIVE_BACK_AGAIN_MS`.
//!
//! Resident memory (`ps`'s RSS) throughout. The server has no JavaScript heap:
//! `heap` is 0.
//!
//!   GET /api/memory/record   { now, peak, snapshot, isolation, estimates }

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::headroom::Headroom;
use crate::memory::{self, Level, Row};

const MB: u64 = 1 << 20;
const GB: f64 = (1u64 << 30) as f64;

/// What a kind of work takes before a run here says.
pub const DEFAULT_ESTIMATES: [(&str, u64); 7] = [
    ("export", 3072 * MB),
    ("export-chunk", 2048 * MB),
    ("review", 2048 * MB),
    ("agent", 1024 * MB),
    ("command", 300 * MB),
    ("playback", 1536 * MB),
    ("chrome", 800 * MB),
];
/// Any other kind, until a run says.
const DEFAULT_ESTIMATE: u64 = 1024 * MB;

pub const MINUTE_MS: u64 = 60_000;
const KEPT_MINUTES: usize = 60;
pub const RECORD_BYTES: u64 = 256 * 1024;
pub const SNAPSHOT_EVERY_MS: u64 = 10 * 60_000;
pub const SNAPSHOTS_KEPT: usize = 5;
/// Children of under this much a kind are said together at the end of the line.
const SMALL_PART: u64 = 50 * MB;
/// How much the server grows before what it freed is given back again.
const GIVE_BACK_AFTER: u64 = 256 * MB;
/// How long after a try the next comes, when the server hasn't grown again meanwhile.
const GIVE_BACK_AGAIN_MS: u64 = 10 * 60_000;

/// Edit's processes of one kind.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Part {
    pub kind: String,
    pub count: u64,
    pub bytes: u64,
}

/// A minute of the record.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Minute {
    pub at: u64,
    pub level: Level,
    pub available_bytes: u64,
    pub total_bytes: u64,
    pub server: u64,
    pub heap: u64,
    pub parts: Vec<Part>,
    pub total: u64,
}

/// `root` and everything it started (`root` first).
pub fn tree_of(rows: &[Row], root: u32) -> Vec<Row> {
    let mine = memory::tree_pids(rows, root);
    let mut tree: Vec<Row> = rows
        .iter()
        .filter(|row| mine.contains(&row.pid))
        .cloned()
        .collect();
    tree.sort_by_key(|row| row.pid != root);
    tree
}

/// The server's children summed by kind, most first.
pub fn parts_of(children: &[Row]) -> Vec<Part> {
    let mut kinds: Vec<Part> = Vec::new();
    for row in children {
        let kind = memory::process_kind(&row.command);
        match kinds.iter_mut().find(|part| part.kind == kind) {
            Some(part) => {
                part.count += 1;
                part.bytes += row.bytes;
            }
            None => kinds.push(Part {
                kind,
                count: 1,
                bytes: row.bytes,
            }),
        }
    }
    kinds.sort_by_key(|one| std::cmp::Reverse(one.bytes));
    kinds
}

/// The children's part of the "nearly out" line: ", Chrome ×12 4.1 GB, and 9 more 0.1 GB" ("" for none).
pub fn parts_line(parts: &[Part]) -> String {
    let (big, small): (Vec<&Part>, Vec<&Part>) =
        parts.iter().partition(|one| one.bytes >= SMALL_PART);
    let mut said: Vec<String> = big
        .iter()
        .map(|one| {
            let count = if one.count > 1 {
                format!(" ×{}", one.count)
            } else {
                String::new()
            };
            format!("{}{count} {:.1} GB", one.kind, one.bytes as f64 / GB)
        })
        .collect();
    let count: u64 = small.iter().map(|one| one.count).sum();
    if count > 0 {
        let bytes: u64 = small.iter().map(|one| one.bytes).sum();
        said.push(format!(
            "{}{count} more {:.1} GB",
            if big.is_empty() { "" } else { "and " },
            bytes as f64 / GB
        ));
    }
    if said.is_empty() {
        String::new()
    } else {
        format!(", {}", said.join(", "))
    }
}

/// An estimate after a run that took `peak` at most: up to it at once, down 30% of the way a run.
pub fn learned(before: Option<u64>, peak: u64) -> u64 {
    match before {
        None => peak,
        Some(before) if peak >= before => peak,
        Some(before) => (0.7 * before as f64 + 0.3 * peak as f64).round() as u64,
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
struct Learned {
    bytes: u64,
    runs: u64,
}

struct Tracker {
    id: u64,
    kind: String,
    pid: Option<u32>,
    base: u64,
    peak: u64,
}

#[derive(Default)]
struct State {
    minutes: Vec<Minute>,
    minute_at: u64,
    snapshot_at: u64,
    snapshot: Option<String>,
    estimates: BTreeMap<String, Learned>,
    trackers: Vec<Tracker>,
    next_tracker: u64,
    given_back: GivenBack,
}

/// The last time freed memory was given back.
#[derive(Default)]
struct GivenBack {
    at: u64,
    /// What the server held after it.
    left: u64,
    /// The least it has held since the first time.
    least: u64,
}

impl GivenBack {
    /// Whether to give freed memory back now, the server holding `rss`: not while someone is at the computer with
    /// memory to spare (it holds each allocation up for a moment).
    fn due(&self, room: &Headroom, rss: u64, now: u64) -> bool {
        cfg!(target_os = "linux")
            && (!room.user_active || room.memory.level != Level::Ok)
            && rss >= self.least.saturating_add(GIVE_BACK_AFTER)
            && (rss >= self.left.saturating_add(GIVE_BACK_AFTER)
                || now.saturating_sub(self.at) >= GIVE_BACK_AGAIN_MS)
    }

    fn done(&mut self, left: u64, now: u64) {
        self.least = if self.at == 0 {
            left
        } else {
            self.least.min(left)
        };
        self.left = left;
        self.at = now;
    }
}

/// The record, kept in `<home>/memory/`.
pub struct Record {
    dir: PathBuf,
    state: Mutex<State>,
}

/// This process's resident memory now, in bytes.
pub fn server_rss() -> u64 {
    #[cfg(target_os = "linux")]
    {
        let pages = std::fs::read_to_string("/proc/self/statm")
            .ok()
            .and_then(|text| {
                text.split_whitespace()
                    .nth(1)
                    .and_then(|pages| pages.parse::<u64>().ok())
            });
        // SAFETY: sysconf only reads a constant of the system.
        let size = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(4096);
        if let Some(pages) = pages {
            return pages * size;
        }
    }
    0
}

/// Snapshots from before Dec 23 named the machine's biggest programs, with their command lines: gone, not kept.
fn forget_other_programs(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("tight-")
            && name.ends_with(".json")
            && std::fs::read_to_string(entry.path()).is_ok_and(|text| text.contains("\"biggest\""))
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Every process: pid, parent, resident KB, command line (blocking).
fn processes() -> String {
    let argv: &[&str] = if cfg!(target_os = "macos") {
        &["ps", "-axo", "pid=,ppid=,rss=,command="]
    } else {
        &["ps", "-eo", "pid=,ppid=,rss=,args="]
    };
    crate::process::output_of(argv, Duration::from_secs(5)).unwrap_or_default()
}

impl Record {
    /// The record of `home`, its learned estimates read back.
    pub fn open(home: &Path) -> Self {
        let dir = home.join("memory");
        forget_other_programs(&dir);
        let estimates = std::fs::read_to_string(dir.join("estimates.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<BTreeMap<String, Learned>>(&text).ok())
            .unwrap_or_default();
        Self {
            dir,
            state: Mutex::new(State {
                estimates,
                ..State::default()
            }),
        }
    }

    /// A reading of the machine (blocking): a minute written when one is due, a snapshot when memory is tight.
    pub fn on_sample(&self, room: &Headroom, now: u64) {
        let (minute_due, snapshot_due, tracking) = {
            let state = self.state.lock();
            (
                now.saturating_sub(state.minute_at) >= MINUTE_MS,
                room.memory.level == Level::Tight
                    && now.saturating_sub(state.snapshot_at) >= SNAPSHOT_EVERY_MS,
                !state.trackers.is_empty(),
            )
        };
        if !minute_due && !snapshot_due && !tracking {
            return;
        }
        let rows: Vec<Row> = memory::parse_processes(&processes())
            .into_iter()
            .filter(|row| {
                !(row.command.starts_with("ps -") || row.command.starts_with("/bin/ps -"))
            })
            .collect();
        let server = std::process::id();
        let tree = tree_of(&rows, server);
        let rss = match tree.first() {
            Some(row) if row.pid == server => row.bytes,
            _ => server_rss(),
        };
        let mut state = self.state.lock();
        for tracker in &mut state.trackers {
            let used = match tracker.pid {
                None => rss.saturating_sub(tracker.base),
                Some(pid) => tree_of(&rows, pid).iter().map(|row| row.bytes).sum(),
            };
            tracker.peak = tracker.peak.max(used);
        }
        if minute_due {
            state.minute_at = now;
            let parts = parts_of(tree.get(1..).unwrap_or(&[]));
            let minute = Minute {
                at: now,
                level: room.memory.level,
                available_bytes: room.memory.available_bytes,
                total_bytes: room.memory.total_bytes,
                server: rss,
                heap: 0,
                total: rss + parts.iter().map(|part| part.bytes).sum::<u64>(),
                parts,
            };
            state.minutes.push(minute.clone());
            if state.minutes.len() > KEPT_MINUTES {
                state.minutes.remove(0);
            }
            drop(state);
            if let Err(error) = self.append(&minute) {
                crate::diag::warn("memory", &format!("the memory record: {error}"));
            }
            state = self.state.lock();
            // Fallen by itself since: growth counts from there.
            state.given_back.left = state.given_back.left.min(rss);
            state.given_back.least = state.given_back.least.min(rss);
            if state.given_back.due(room, rss, now) {
                drop(state);
                edit_engine::util::give_back_memory();
                let left = server_rss();
                if left.saturating_add(SMALL_PART) < rss {
                    crate::diag::info(
                        "memory",
                        &format!(
                            "gave back what was freed: {} MB, {} MB before",
                            left / MB,
                            rss / MB
                        ),
                    );
                }
                state = self.state.lock();
                state.given_back.done(left, now);
            }
        }
        if snapshot_due {
            state.snapshot_at = now;
            drop(state);
            match self.write_snapshot(room, &rows, &tree, rss, now) {
                Ok(file) => self.state.lock().snapshot = Some(file),
                Err(error) => crate::diag::warn("memory", &format!("the memory record: {error}")),
            }
        }
    }

    fn append(&self, minute: &Minute) -> std::io::Result<()> {
        use std::io::Write;
        std::fs::create_dir_all(&self.dir)?;
        let file = self.dir.join("record.jsonl");
        let size = std::fs::metadata(&file).map_or(0, |meta| meta.len());
        if size >= RECORD_BYTES {
            let _ = std::fs::rename(&file, self.dir.join("record.1.jsonl"));
        }
        let mut out = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file)?;
        let line = serde_json::to_string(minute).map_err(std::io::Error::other)?;
        writeln!(out, "{line}")
    }

    fn write_snapshot(
        &self,
        room: &Headroom,
        rows: &[Row],
        tree: &[Row],
        rss: u64,
        now: u64,
    ) -> std::io::Result<String> {
        std::fs::create_dir_all(&self.dir)?;
        let mine: std::collections::HashSet<u32> = tree.iter().map(|row| row.pid).collect();
        let at = crate::http::files::iso_time(now);
        let clip = |text: &str, most: usize| text.chars().take(most).collect::<String>();
        let (others, other_bytes) = rows
            .iter()
            .filter(|row| !mine.contains(&row.pid))
            .fold((0_u64, 0_u64), |(count, bytes), row| {
                (count + 1, bytes + row.bytes)
            });
        let open_files = if cfg!(target_os = "linux") {
            std::fs::read_dir("/proc/self/fd").ok().map(Iterator::count)
        } else {
            None
        };
        let taken = json!({
            "at": at,
            "headroom": room,
            "isolation": crate::process::isolation(),
            "server": { "pid": std::process::id(), "rss": rss, "heap": 0, "external": 0, "open_files": open_files },
            "edit": tree.iter().map(|row| json!({
                "pid": row.pid,
                "kind": memory::process_kind(&row.command),
                "bytes": row.bytes,
                "command": clip(&row.command, 300),
            })).collect::<Vec<_>>(),
            "others": { "count": others, "bytes": other_bytes },
        });
        let name = format!("tight-{}.json", at.replace([':', '.'], "-"));
        let file = self.dir.join(&name);
        let text = serde_json::to_string_pretty(&taken).map_err(std::io::Error::other)?;
        std::fs::write(&file, text)?;
        let mut kept: Vec<String> = std::fs::read_dir(&self.dir)?
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.starts_with("tight-") && name.ends_with(".json"))
            .collect();
        kept.sort();
        for old in kept.iter().take(kept.len().saturating_sub(SNAPSHOTS_KEPT)) {
            let _ = std::fs::remove_file(self.dir.join(old));
        }
        crate::diag::warn(
            "memory",
            &format!(
                "memory is nearly out ({:.1} GB available): Edit holds {:.1} GB in its server{}; other apps hold {:.1} GB",
                room.memory.available_bytes as f64 / GB,
                rss as f64 / GB,
                parts_line(&parts_of(tree.get(1..).unwrap_or(&[]))),
                other_bytes as f64 / GB
            ),
        );
        Ok(file.to_string_lossy().into_owned())
    }

    /// What `kind` of work is expected to take here.
    pub fn estimate(&self, kind: &str) -> u64 {
        let state = self.state.lock();
        estimate_in(&state, kind)
    }

    /// Measures a run of `kind` for its estimate: `pid`'s tree when it's a child of its own, else what the server grows by.
    /// Ended (and learned from) when the returned guard drops.
    pub fn track(self: &std::sync::Arc<Self>, kind: &str, pid: Option<u32>) -> Tracking {
        let mut state = self.state.lock();
        state.next_tracker += 1;
        let id = state.next_tracker;
        state.trackers.push(Tracker {
            id,
            kind: kind.to_owned(),
            pid,
            base: server_rss(),
            peak: 0,
        });
        Tracking {
            record: std::sync::Arc::clone(self),
            id,
        }
    }

    fn end(&self, id: u64) {
        let mut state = self.state.lock();
        let Some(at) = state.trackers.iter().position(|one| one.id == id) else {
            return;
        };
        let mut tracker = state.trackers.remove(at);
        if tracker.pid.is_none() {
            tracker.peak = tracker.peak.max(server_rss().saturating_sub(tracker.base));
        }
        // A run too short to be read teaches nothing.
        if tracker.peak == 0 {
            return;
        }
        let before = state.estimates.get(&tracker.kind).copied();
        state.estimates.insert(
            tracker.kind.clone(),
            Learned {
                bytes: learned(before.map(|one| one.bytes), tracker.peak),
                runs: before.map_or(0, |one| one.runs) + 1,
            },
        );
        let estimates = state.estimates.clone();
        drop(state);
        let saved = std::fs::create_dir_all(&self.dir).and_then(|()| {
            let text = serde_json::to_string_pretty(&estimates).map_err(std::io::Error::other)?;
            crate::files::write_atomic(&self.dir.join("estimates.json"), text.as_bytes())
        });
        if let Err(error) = saved {
            crate::diag::warn("memory", &format!("keeping what work takes: {error}"));
        }
    }

    /// What `edit status` shows of memory (`GET /api/memory/record`).
    pub fn view(&self) -> Value {
        let state = self.state.lock();
        let peak = state
            .minutes
            .iter()
            .fold(None::<&Minute>, |most, one| match most {
                Some(most) if most.total >= one.total => Some(most),
                _ => Some(one),
            });
        let mut kinds: Vec<String> = DEFAULT_ESTIMATES
            .iter()
            .map(|(kind, _)| (*kind).to_owned())
            .chain(state.estimates.keys().cloned())
            .collect();
        kinds.sort();
        kinds.dedup();
        let estimates: serde_json::Map<String, Value> = kinds
            .into_iter()
            .map(|kind| {
                let bytes = estimate_in(&state, &kind);
                (kind, json!(bytes))
            })
            .collect();
        json!({
            "now": state.minutes.last(),
            "peak": peak,
            "snapshot": state.snapshot,
            "isolation": crate::process::isolation(),
            "estimates": estimates,
        })
    }
}

fn estimate_in(state: &State, kind: &str) -> u64 {
    state
        .estimates
        .get(kind)
        .map(|one| one.bytes)
        .or_else(|| {
            DEFAULT_ESTIMATES
                .iter()
                .find(|(name, _)| *name == kind)
                .map(|(_, bytes)| *bytes)
        })
        .unwrap_or(DEFAULT_ESTIMATE)
}

/// A run being measured; learned from when dropped.
pub struct Tracking {
    record: std::sync::Arc<Record>,
    id: u64,
}

impl Drop for Tracking {
    fn drop(&mut self) {
        self.record.end(self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_ease_down_and_jump_up() {
        assert_eq!(learned(None, 500), 500);
        assert_eq!(learned(Some(1000), 2000), 2000);
        assert_eq!(learned(Some(1000), 0), 700);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn freed_memory_is_given_back_once_grown_and_nobody_is_there() {
        let mut room = Headroom::default();
        let mut given = GivenBack::default();
        assert!(given.due(&room, 500 * MB, 1));
        given.done(500 * MB, 1);
        let grown = 500 * MB + GIVE_BACK_AFTER;
        assert!(!given.due(&room, grown - 1, u64::MAX));
        assert!(given.due(&room, grown, 2));
        room.user_active = true;
        assert!(!given.due(&room, grown, 2));
        room.memory.level = Level::Low;
        assert!(given.due(&room, grown, 2));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn what_a_running_job_held_is_given_back_after_it() {
        let room = Headroom::default();
        let mut given = GivenBack::default();
        given.done(500 * MB, 1);
        // Mid-job nothing could be: it holds 3 GB, freed later with no growth to show for it.
        given.done(3000 * MB, 2);
        assert!(!given.due(&room, 3000 * MB, 3));
        assert!(given.due(&room, 3000 * MB, 2 + GIVE_BACK_AGAIN_MS));
        given.done(600 * MB, 2 + GIVE_BACK_AGAIN_MS);
        assert!(!given.due(&room, 600 * MB, u64::MAX));
    }

    #[test]
    fn parts_are_summed_by_kind_and_said() {
        let rows = memory::parse_processes(
            " 10 1 1000 edit-server serve\n 11 10 204800 /usr/bin/ffmpeg -i a\n 12 10 204800 ffmpeg -i b\n 13 10 10 sleep 5\n 14 1 99 other\n",
        );
        let tree = tree_of(&rows, 10);
        assert_eq!(tree.first().map(|row| row.pid), Some(10));
        assert_eq!(tree.len(), 4);
        let parts = parts_of(tree.get(1..).unwrap());
        assert_eq!(
            parts.first().map(|part| (part.kind.as_str(), part.count)),
            Some(("FFmpeg", 2))
        );
        assert_eq!(parts_line(&parts), ", FFmpeg ×2 0.4 GB, and 1 more 0.0 GB");
        assert_eq!(parts_line(&[]), "");
    }

    #[test]
    fn a_snapshot_names_no_program_but_edits() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("memory");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("tight-2026-12-01.json"),
            r#"{"biggest":[{"command":"Chat"}]}"#,
        )
        .unwrap();
        let record = Record::open(home.path());
        assert!(!dir.join("tight-2026-12-01.json").exists());

        let rows = memory::parse_processes(
            " 10 1 1048576 edit-server serve\n 11 10 204800 ffmpeg -i a\n 20 1 1048576 /opt/PrivateChat/chat --user jo\n 21 1 1048576 bank-app\n",
        );
        let tree = tree_of(&rows, 10);
        let room = Headroom {
            idle_seconds: 4321,
            ..Headroom::default()
        };
        let file = record
            .write_snapshot(&room, &rows, &tree, 1 << 30, 1_766_000_000_000)
            .unwrap();
        let kept = std::fs::read_to_string(&file).unwrap();
        let read: Value = serde_json::from_str(&kept).unwrap();
        assert_eq!(read["others"], json!({ "count": 2, "bytes": 2_u64 << 30 }));
        assert_eq!(read["edit"].as_array().unwrap().len(), 2);
        let said = crate::diag::lines(50)
            .into_iter()
            .rev()
            .find(|line| line.message.starts_with("memory is nearly out"))
            .unwrap()
            .message;
        assert!(said.ends_with("other apps hold 2.0 GB"), "{said}");
        for text in [&kept, &said] {
            for gone in ["Chat", "chat", "bank", "4321", "idleSeconds", "userActive"] {
                assert!(!text.contains(gone), "{gone}: {text}");
            }
        }
        assert!(!said.contains(&file), "{said}");
    }

    #[test]
    fn the_view_lists_every_kind_sorted() {
        let home = tempfile::tempdir().unwrap();
        let record = Record::open(home.path());
        let view = record.view();
        let kinds: Vec<&String> = view["estimates"].as_object().unwrap().keys().collect();
        assert_eq!(kinds.first().map(|kind| kind.as_str()), Some("agent"));
        assert_eq!(view["estimates"]["export"], 3072 * MB);
        assert!(view["now"].is_null());
    }
}
