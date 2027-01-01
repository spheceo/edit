// A window is the only intermediate. Use the same Edit detector, temporal
// neighbours, repair options and 10 second clock as the lossless audit path.
// The caller can only read the frames it requested in advance. A window owns
// its allocation until the last reader lets it go.
#![allow(dead_code)]
mod read420;
use edit_clean::{
    detect,
    overlays::{Plan, Reference, Scan},
    Detection, Frame, Kind, RemoveOptions, Repair, Searches,
};
use read420::{timestamp, Reader};
use std::{
    collections::BTreeMap,
    ffi::{c_char, CStr},
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

// Measure work, excluding waits for the other workers and descheduling.
extern "C" {
    fn ed_thread_clock() -> f64;
}
fn cpu() -> f64 {
    // SAFETY: the function has no arguments or ownership transfer.
    unsafe { ed_thread_clock() }
}

pub struct Clip {
    file: PathBuf,
    w: usize,
    h: usize,
    fps: f64,
    total: usize,
    reference: Option<Reference<'static>>,
    seen: BTreeMap<usize, OnceLock<Vec<Detection>>>,
    again: std::sync::Mutex<std::collections::VecDeque<(usize, Plan)>>,
    ahead: std::sync::Mutex<std::collections::VecDeque<(usize, Plan)>>,
}
#[repr(C)]
#[derive(Default)]
pub struct Profile {
    decode: f64,
    scan: f64,
    fit: f64,
    repair: f64,
    frames: u64,
    deliver: u64,
    operations: u64,
    regions: u64,
    linked: u64,
    reclaimed: u64,
    skipped: u64,
    prefetched: u64,
    rescued: u64,
    hits: u64,
    saved: u64,
    buffers: u64,
    miss: u64,
    next: u64,
}
pub struct Segment {
    frames: Vec<Option<Frame>>,
}

fn count_frames(f: &Path) -> usize {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=nb_frames",
            "-of",
            "csv=p=0",
        ])
        .arg(f)
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}
struct Fit {
    lo: usize,
    hi: usize,
    original: Vec<(usize, Frame)>,
    plan: Plan,
    zones: Vec<Detection>,
}

// A contiguous 10-second section starts on the previous section's padded
// tail. Reuse both the decoded samples and the live decoder only on an exact
// match. The reader stays on the operating-system thread that owns it.
struct Carry {
    path: PathBuf,
    next_start: usize,
    next_index: usize,
    reader: Reader,
    tail: std::collections::VecDeque<Frame>,
}
thread_local! {
    static CARRY: std::cell::RefCell<Option<Carry>>=const {std::cell::RefCell::new(None)};
}
impl Clip {
    fn load(file: PathBuf, w: usize, h: usize, fps: f64, active: &[usize]) -> Self {
        assert!(file.is_absolute() && file.is_file() && (23.9..=30.).contains(&fps));
        assert!((2..=1280).contains(&w) && (2..=720).contains(&h) && w % 2 == 0 && h % 2 == 0);
        let total = count_frames(&file);
        let frames = read420::reference(&file, w, h, total as f64 / fps);
        let reference = (frames.len() >= 32).then(|| Reference::new(frames));
        Self {
            file,
            w,
            h,
            fps,
            total,
            reference,
            ahead: Default::default(),
            again: Default::default(),
            seen: active
                .iter()
                .copied()
                .map(|i| (i, OnceLock::new()))
                .collect(),
        }
    }
    fn fit(
        &self,
        start: usize,
        keep: std::ops::Range<usize>,
        wants: &[u8],
        stats: &mut Profile,
    ) -> Fit {
        let Self {
            w, h, fps, total, ..
        } = *self;
        let step = (fps * 10.).round() as usize;
        assert_eq!(start % step, 0);
        assert!(start < total);
        let end = (start + step).min(total);

        let pad = (0.35_f64 * fps).ceil() as usize;
        let lo = start
            .saturating_sub(pad)
            .min(total.saturating_sub((2. * fps).ceil() as usize));
        let hi = (end + pad).min(total);
        let offset = lo as f64 / fps;
        let finish = hi as f64 / fps;
        let duration = finish - offset;
        // The motion window needs at most 7 unmodified neighbours on either
        // side. Scan every frame and keep every detection sample. Between
        // distinct edits the unused middle of a longer gap can go immediately.
        let mut useful = vec![false; keep.len()];
        if !keep.is_empty() {
            for (k, &wanted) in wants.iter().enumerate() {
                if wanted == 0 {
                    continue;
                }
                let i = start + k;
                let a = i.saturating_sub(7).max(keep.start) - keep.start;
                let b = (i + 8).min(keep.end) - keep.start;
                useful[a..b].fill(true);
            }
            assert!(useful[0] && useful[useful.len() - 1]);
        }
        let need = |i: usize| keep.contains(&i) && useful[i - keep.start];
        if !keep.is_empty() && self.seen[&start].get().is_some() {
            let old = {
                let mut pending = self.ahead.lock().unwrap();
                pending
                    .iter()
                    .position(|(a, _)| *a == start)
                    .map(|n| pending.remove(n).unwrap().1)
            };
            let old = old.or_else(|| {
                let mut prior = self.again.lock().unwrap();
                let i = prior.iter().position(|(a, _)| *a == start)?;
                stats.hits += 1;
                Some(prior.remove(i).unwrap().1)
            });
            if let Some(plan) = old {
                let t = cpu();
                let mut reader = Reader::open(&self.file, w, h, fps);
                let original = keep
                    .clone()
                    .filter(|&i| need(i))
                    .map(|i| (i, reader.get(i)))
                    .collect::<Vec<_>>();
                stats.decode += cpu() - t;
                stats.frames += original.len() as u64;
                stats.rescued += 1;
                return Fit {
                    lo,
                    hi,
                    original,
                    plan,
                    zones: self.seen[&start].get().unwrap().clone(),
                };
            }
        }
        let rate = (64. / duration).min(6_f64.max(4. / duration)).min(fps);
        let count = ((duration * rate).round() as usize).min(64);
        let index =
            |i: usize| ((((i as f64 + 0.5) * fps / rate).ceil() - 1.) as usize).min(hi - lo - 1);
        let started = cpu();

        let old = CARRY.with(|last| last.take());
        let (mut reader, mut tail) = match old {
            Some(v)
                if v.path == self.file
                    && v.next_start == start
                    && v.next_index == lo
                    && lo + v.tail.len() <= hi =>
            {
                stats.linked += 1;
                (v.reader, v.tail)
            }
            _ => (Reader::open(&self.file, w, h, fps), Default::default()),
        };
        let mut original = Vec::with_capacity(keep.len());
        let mut scanner = Scan::new((w, h), fps);
        let mut shot = Vec::with_capacity(count);
        let next_lo = end
            .saturating_sub(pad)
            .min(total.saturating_sub((2. * fps).ceil() as usize));
        let save_tail = self.seen.contains_key(&end)
            && next_lo >= lo
            && hi - next_lo <= pad * 2
            && std::env::var_os("ED_NO_CARRY").is_none();
        let mut after = std::collections::VecDeque::new();
        let mut handoff = lo;
        let mut sampled = Vec::with_capacity(count);
        let mut release = |mut f: Frame, reader: &mut Reader| {
            let i = handoff;
            handoff += 1;
            assert_eq!(f.pts, timestamp(i - lo, fps));
            let test = shot.len() < count && i - lo == index(shot.len());
            let use_frame = need(i);
            if save_tail && i >= next_lo {
                if !test && !use_frame {
                    f.pts = timestamp(i, fps);
                    after.push_back(f);
                    return;
                }
                let mut retained = f.clone();
                retained.pts = timestamp(i, fps);
                after.push_back(retained);
            }
            // The scanner has now released the original picture. Let the
            // detector borrow its two buffers first, then hand them on to
            // the repair window on the global clock. No full-picture clone.
            if test {
                if use_frame {
                    sampled.push((shot.len(), original.len()));
                    original.push((
                        i,
                        Frame {
                            w,
                            h,
                            y: Vec::new(),
                            uv: Vec::new(),
                            pts: timestamp(i, fps),
                        },
                    ));
                }
                shot.push(f);
            } else if use_frame {
                f.pts = timestamp(i, fps);
                original.push((i, f));
            } else {
                reader.put(f);
            }
        };
        stats.decode += cpu() - started;
        for i in lo..hi {
            let t = cpu();
            let mut f = tail.pop_front().unwrap_or_else(|| reader.get(i));
            assert_eq!(f.pts, timestamp(i, fps));
            stats.decode += cpu() - t;
            let t = cpu();
            f.pts = timestamp(i - lo, fps);
            if let Some(old) = scanner.release_after(f) {
                release(old, &mut reader);
            }
            stats.scan += cpu() - t;
        }
        let t = cpu();
        assert!(tail.is_empty());
        let (flashes, pending) = scanner.finish_with_frames();
        for f in pending {
            release(f, &mut reader);
        }
        assert_eq!(handoff, hi);
        assert_eq!(shot.len(), count);
        if save_tail {
            assert_eq!(next_lo + after.len(), hi);
            reader.trim(4);
            CARRY.with(|last| {
                last.replace(Some(Carry {
                    path: self.file.clone(),
                    next_start: end,
                    next_index: next_lo,
                    reader,
                    tail: after,
                }))
            });
        } else {
            drop(reader);
        }
        stats.reclaimed += original.len() as u64;
        stats.scan += cpu() - t;
        stats.frames += (hi - lo) as u64;
        let t = cpu();
        let plan = Plan::fit_window(
            self.reference.as_ref(),
            &shot,
            duration,
            &Default::default(),
            &flashes,
        )
        .unwrap();
        for (sample, dest) in sampled {
            let from = &mut shot[sample];
            let (at, to) = &mut original[dest];
            assert_eq!(*at, lo + index(sample));
            std::mem::swap(&mut from.y, &mut to.y);
            std::mem::swap(&mut from.uv, &mut to.uv);
        }
        drop((shot, flashes));
        let interval = [start as f64 / fps, end as f64 / fps];
        let mut zones = Vec::new();
        detect::record(&mut zones, &plan, offset, interval);
        stats.fit += cpu() - t;
        Fit {
            lo,
            hi,
            original,
            plan,
            zones,
        }
    }

    // In Edit, ownership of a mark can come from the window across a cut.
    // Ask that neighbour only for regions with no owner in this section.
    // The immutable detections can be shared across output workers. Do not
    // recurse while initializing a missing neighbour.
    fn make(&self, start: usize, wants: &[u8], stats: &mut Profile) -> Segment {
        let Self {
            w, h, fps, total, ..
        } = *self;
        let step = (fps * 10.).round() as usize;
        assert!(start < total && wants.len() == step);
        let end = (start + step).min(total);
        assert!(wants[end - start..].iter().all(|&v| v == 0));
        // Scan the whole padded window exactly as before. Only retain the span
        // from the first to last used picture and the motion context on either
        // side. This path only accepts automatic repairs with no history fills.
        let first_used = start + wants.iter().position(|&b| b != 0).unwrap();
        let past_used = start + wants.iter().rposition(|&b| b != 0).unwrap() + 1;
        let first = first_used.saturating_sub(7);
        let last = (past_used + 7).min(total);
        let own = self
            .seen
            .get(&start)
            .expect("timeline outside saved cleanup coverage");
        let Fit {
            lo,
            hi,
            original,
            mut plan,
            mut zones,
        } = self.fit(start, first..last, wants, stats);
        // A repair may update private model state. Keep only the pristine
        // fit, exactly as it was before applying the first repair.
        if stats.next != 0 && std::env::var_os("ED_SAVE_PLAN").is_some() {
            let area = plan
                .regions
                .iter()
                .map(|r| {
                    let (x, y, r, b) = r.bounds;
                    (r - x) * (b - y)
                })
                .sum::<usize>();
            if area < 800_000 {
                let t = cpu();
                let mut cache = self.again.lock().unwrap();
                cache.retain(|(k, _)| *k != start);
                if cache.len() >= 8 {
                    cache.pop_front();
                }
                cache.push_back((start, plan.clone()));
                stats.saved += 1;
                stats.fit += cpu() - t;
            }
        }
        let _ = own.set(zones.clone());
        stats.regions = zones.len() as u64;
        let offset = lo as f64 / fps;
        let finish = hi as f64 / fps;
        let interval = [start as f64 / fps, end as f64 / fps];
        let mut left = false;
        let mut right = false;
        for (index, r) in plan.regions.iter().enumerate() {
            let kind = match r.kind {
                "logo" => Kind::Logo,
                "moving_logo" => Kind::MovingLogo,
                _ => Kind::Subs,
            };
            let (begin, stop) = (offset + r.span[0], offset + r.span[1]);
            let a = r.bounds;
            if zones.iter().any(|d| {
                d.kind == kind
                    && d.spans.iter().any(|s| {
                        let b = s.bbox;
                        s.start < stop
                            && s.end > begin
                            && a.0 < b.2
                            && b.0 < a.2
                            && a.1 < b.3
                            && b.1 < a.3
                    })
            }) {
                continue;
            }
            if r.kind == "timestamp"
                || !plan.uses_in(
                    index,
                    timestamp(first_used, fps),
                    timestamp(past_used - 1, fps),
                    offset,
                )
            {
                stats.skipped += 1;
                continue;
            }
            left |= begin < interval[0];
            right |= stop > interval[1];
        }
        for pos in [
            start.checked_sub(step).filter(|_| left),
            Some(end).filter(|_| right),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(cell) = self.seen.get(&pos) {
                let around = cell.get_or_init(|| {
                    let Fit { zones, plan, .. } = self.fit(pos, 0..0, &[], stats);
                    stats.prefetched += 1;
                    let area: usize = plan
                        .regions
                        .iter()
                        .map(|r| {
                            let (x, y, r, b) = r.bounds;
                            (r - x) * (b - y)
                        })
                        .sum();
                    if area < 800_000 && std::env::var_os("ED_NO_PENDING").is_none() {
                        let mut pending = self.ahead.lock().unwrap();
                        if pending.len() >= 3 {
                            pending.pop_front();
                        }
                        pending.push_back((pos, plan));
                    }
                    zones
                });
                zones.extend(around.iter().cloned());
            }
        }
        let t = cpu();
        let opts = RemoveOptions::default();
        let (selected, methods) = opts.resolve(&zones, (w, h)).unwrap();
        // Default RemoveOptions has no overrides. Never bypass a history fill.
        assert!(selected.iter().enumerate().all(|(i, d)| !d.manual
            && matches!(
                methods.base_method(i),
                edit_clean::Method::Math | edit_clean::Method::Auto | edit_clean::Method::Keep
            )));
        assert!(original.len() <= last - first && !original.is_empty());
        let search = Searches::new(&opts, &selected, offset, finish);
        let tracked = vec![None; selected.len()];
        let mut policy = Repair::new(
            offset,
            finish,
            &plan.regions,
            &search,
            &selected,
            &methods,
            &tracked,
            opts.smooth,
        );
        let mut window = plan.window(fps, offset);
        let mut frames: Vec<Option<Frame>> = (start..end).map(|_| None).collect();
        stats.fit += cpu() - t;
        let t = cpu();
        let mut save = |i: usize, f: Frame| {
            let at = i - start;
            assert!(at < frames.len() && frames[at].is_none());
            assert_eq!(f.pts.value, timestamp(i, fps).value);
            if wants[at] != 0 {
                frames[at] = Some(f);
                stats.deliver += 1;
            }
        };
        if methods.chunk_has_work(&selected, interval[0], interval[1]) {
            assert!(lo <= first && hi >= last);
            let mut indexes = std::collections::VecDeque::with_capacity(8);
            for (at, f) in original {
                assert_eq!(f.pts, timestamp(at, fps));
                indexes.push_back(at);
                window.push(f).unwrap();
                while let Some(job) = window.pop(at + 1 == last) {
                    let n = indexes.pop_front().unwrap();
                    if (start..end).contains(&n) && wants[n - start] != 0 {
                        save(n, plan.repair_selected(job, &mut policy).unwrap());
                        stats.operations += 1;
                    }
                }
            }
            assert!(indexes.is_empty());
        } else {
            for (n, f) in original {
                if (start..end).contains(&n) {
                    save(n, f);
                }
            }
        }
        assert!(frames
            .iter()
            .zip(wants)
            .all(|(f, v)| f.is_some() == (*v != 0)));
        stats.repair = cpu() - t;
        (stats.buffers, stats.miss) = read420::counters();
        Segment { frames }
    }
}
// The ABI is only for this single-process experiment. Each pointer provided by
// the C++ owner has its documented Rust type, and the owning handle is released
// exactly once. Trap Rust failures before returning across the ABI.
#[no_mangle]
pub unsafe extern "C" fn ed_clip(
    file: *const c_char,
    w: u32,
    h: u32,
    fps: f64,
    active: *const usize,
    n: usize,
) -> *mut Clip {
    std::panic::catch_unwind(|| {
        let path = PathBuf::from(CStr::from_ptr(file).to_str().unwrap());
        Box::into_raw(Box::new(Clip::load(
            path,
            w as usize,
            h as usize,
            fps,
            std::slice::from_raw_parts(active, n),
        )))
    })
    .unwrap_or(std::ptr::null_mut())
}
#[no_mangle]
pub unsafe extern "C" fn ed_clip_free(p: *mut Clip) {
    if !p.is_null() {
        drop(Box::from_raw(p))
    }
}
#[no_mangle]
pub unsafe extern "C" fn ed_window(
    p: *const Clip,
    start: usize,
    wants: *const u8,
    n: usize,
    stat: *mut Profile,
) -> *mut Segment {
    std::panic::catch_unwind(|| {
        let result = (&*p).make(start, std::slice::from_raw_parts(wants, n), &mut *stat);
        Box::into_raw(Box::new(result))
    })
    .unwrap_or(std::ptr::null_mut())
}
#[no_mangle]
pub unsafe extern "C" fn ed_window_free(p: *mut Segment) {
    if !p.is_null() {
        drop(Box::from_raw(p))
    }
}
#[no_mangle]
pub unsafe extern "C" fn ed_planes(
    p: *const Segment,
    i: usize,
    y: *mut *const u8,
    uv: *mut *const u8,
) -> i32 {
    let Some(Some(f)) = (&*p).frames.get(i) else {
        return 0;
    };
    *y = f.y.as_ptr();
    *uv = f.uv.as_ptr();
    1
}

// Section::pixels excludes all other views during this call. Return the
// allocation to the optional local pool or the allocator on its last use.
#[no_mangle]
pub unsafe extern "C" fn ed_discard(p: *mut Segment, i: usize) -> i32 {
    match (&mut *p).frames.get_mut(i).and_then(Option::take) {
        Some(f) => {
            read420::put(f);
            1
        }
        None => 0,
    }
}
