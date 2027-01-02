//! Several chunks of an export drawn at once (Dec 25). An export drew them one after another through one pipeline
//! (`render::render_frames`), so it went at the pace of its slowest stage, one FFmpeg reading one clip, whatever the
//! computer: 126 frames a second at the median on 32 cores and a card whose encoder takes 570. A chunk is a file of
//! its own, with its own encoder from its own keyframe (`chunks`), so drawing several at once changes none of them:
//! not their pictures, their names or where they join.
//!
//! Each lane is that whole pipeline and takes the next chunk not taken yet, in order, so the file being joined beside
//! them (`growing`) still grows from its start. One lane is what every export had before, and what's left where more
//! wouldn't help or would get in the way:
//! - a Mac: one lane already keeps its media engine full. An M4 Air exported four minutes of 1080p in 32.4, 32.5 and
//!   32.6 s with one, two and three lanes, 222 frames a second, and FFmpeg alone, only decoding and encoding, gets 226;
//! - hardware encoding under 16 cores or 12 GB. Software encoding uses two
//!   encoder threads per lane and budgets three GiB per pipeline instead.
//! - smooth playback's render, which stays behind the person's work;
//! - a card with a small window to the computer (`gpu::small_window`): mandalorian's RTX 4060 has 256 MiB of it, and its
//!   driver ran out of room there with a single lane beside other work (Dec 25), which can hang the card;
//! - the card's budget (`gpu::cap`), of which each lane past the first needs a free place.
//!
//! While somebody watches a play here the lanes past the first take no new chunk. A failure with several (the card
//! refusing one more encoder) draws what's left one at a time before it's the export's.

use std::sync::atomic::{AtomicUsize, Ordering};

/// The most GPU lanes at once: past it the hardware encoder is what they wait on.
const MOST: usize = 4;
/// Software libx264 lanes cap on high-core CPU-only Linux machines (2 x264 threads/lane).
const MOST_SW: usize = 8;
const GB: usize = 1 << 30;

std::thread_local! {
    static FORCED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Exports made by `work` on this thread draw this many at once, whatever the computer
/// (`examples/export_bench.rs`, the tests).
#[doc(hidden)]
pub fn forced<T>(lanes: usize, work: impl FnOnce() -> T) -> T {
    struct Reset(usize);
    impl Drop for Reset {
        fn drop(&mut self) {
            FORCED.with(|forced| forced.set(self.0));
        }
    }
    let _reset = Reset(FORCED.with(|forced| forced.replace(lanes)));
    work()
}

/// What decides how many.
#[derive(Clone, Copy, Debug)]
struct Computer {
    mac: bool,
    cores: usize,
    memory: Option<usize>,
    /// Free places on the card, when it encodes.
    card: Option<usize>,
}

fn wanted(on: Computer) -> usize {
    if on.mac {
        return 1;
    }
    if let Some(card) = on.card {
        let memory = on.memory.map_or(1, |bytes| bytes / (6 * GB));
        return MOST.min(on.cores / 8).min(memory).min(card).max(1);
    }
    // Software chunks use 2 libx264 threads each and ~500 MB–1 GB RAM: let a 4-core / 16 GB
    // Linux box run 2 lanes side by side, and let 16+ core workstations scale up to 8 lanes.
    let memory = on.memory.map_or(1, |bytes| bytes / (3 * GB));
    MOST_SW.min(on.cores / 2).min(memory).max(1)
}

/// How many of `chunks` chunks are drawn at once, encoded on the card or not.
pub(crate) fn of(chunks: usize, on_card: bool) -> usize {
    let forced = FORCED.with(std::cell::Cell::get);
    let many = if forced > 0 {
        forced
    } else if crate::media::is_background() {
        1
    } else {
        wanted(Computer {
            mac: cfg!(target_os = "macos"),
            cores: std::thread::available_parallelism().map_or(1, usize::from),
            memory: crate::util::total_memory_bytes(),
            card: on_card.then(|| {
                if crate::gpu::small_window() {
                    1
                } else {
                    crate::gpu::free()
                }
            }),
        })
    };
    many.min(chunks).max(1)
}

/// The ranges of timeline frames a render draws, in order. An export's lanes share one, each taking the next.
pub(crate) struct Ranges<'a> {
    all: &'a [(i64, i64)],
    next: AtomicUsize,
}

impl<'a> Ranges<'a> {
    pub fn new(all: &'a [(i64, i64)]) -> Self {
        Self {
            all,
            next: AtomicUsize::new(0),
        }
    }

    /// The next range nobody has taken, and which it is.
    pub fn take(&self) -> Option<(usize, (i64, i64))> {
        let at = self.next.fetch_add(1, Ordering::Relaxed);
        Some((at, *self.all.get(at)?))
    }

    pub fn left(&self) -> bool {
        self.next.load(Ordering::Relaxed) < self.all.len()
    }

    /// All their frames, whoever draws them.
    pub fn frames(&self) -> i64 {
        self.all.iter().map(|(from, to)| to - from).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The team's computers: one lane on each Mac, more where a card and the cores are there for it.
    #[test]
    fn a_computer_draws_as_many_chunks_as_it_has_room_for() {
        let on = |mac, cores, gb: usize, card| {
            wanted(Computer {
                mac,
                cores,
                memory: Some(gb * GB),
                card,
            })
        };
        // The M1 Air, the M4 Airs, an M3 Max.
        assert_eq!(on(true, 8, 8, None), 1);
        assert_eq!(on(true, 10, 16, None), 1);
        assert_eq!(on(true, 16, 64, None), 1);
        // mandalorian: 32 threads, 30 GB, an RTX 4060 whose window is small.
        assert_eq!(on(false, 32, 30, Some(1)), 1);
        // The same with a card that has places free.
        assert_eq!(on(false, 32, 30, Some(3)), 3);
        assert_eq!(on(false, 32, 30, Some(0)), 1);
        assert_eq!(on(false, 32, 30, None), 8);
        // A small 4-core / 16 GB Linux box runs 2 software lanes (4 x264 threads total).
        assert_eq!(on(false, 4, 16, None), 2);
        assert_eq!(on(false, 8, 16, None), 4);
        assert_eq!(on(false, 16, 32, None), 8);
        assert_eq!(on(false, 32, 8, None), 2);
    }

    #[test]
    fn lanes_take_every_range_once_in_order() {
        let all: Vec<(i64, i64)> = (0..50).map(|at| (at * 10, at * 10 + 10)).collect();
        let ranges = Ranges::new(&all);
        let taken = parking_lot::Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let mut last = None;
                    while let Some((at, range)) = ranges.take() {
                        assert!(last.is_none_or(|last| at > last));
                        last = Some(at);
                        taken.lock().push(range);
                    }
                });
            }
        });
        let mut taken = taken.into_inner();
        taken.sort_unstable();
        assert_eq!(taken, all);
        assert!(!ranges.left());
        assert_eq!(ranges.frames(), 500);
    }
}
