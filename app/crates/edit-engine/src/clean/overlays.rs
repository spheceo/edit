//! Shared NV12 sampling and ordered repair. A preview supplies a trim and
//! optional independent source. Production uses the same renderer on bounded
//! windows, with explicit source-time selections and a frame budget.

use super::{run_with_cancel, stream_samples, watermark, EncoderProfile, Frame, Time};
use crate::util::check_cancel;
pub use edit_clean::overlays::{Guide, Options, Plan, Region};
use edit_clean::{
    overlays::{Flashes, Scan},
    PipelineStats, Repair,
};
use std::ops::Range;
use std::{
    io::{Read, Write},
    path::Path,
    sync::{atomic::AtomicBool, mpsc},
    thread,
};

pub(super) fn capacity(w: usize, h: usize) -> Result<usize, String> {
    if w < 96
        || h < 96
        || w > 4096
        || h > 4096
        || w * h > 4096 * 2160
        || !w.is_multiple_of(2)
        || !h.is_multiple_of(2)
    {
        return Err("Use an even-sized video excerpt of up to 4K".into());
    }
    // The two sets together take at most ~400 MiB, including at 4K.
    Ok((200 * 1024 * 1024 / (w * h * 3 / 2)).min(64))
}

fn samples(
    path: &Path,
    size: (usize, usize),
    fps: f64,
    source: bool,
    cancel: &AtomicBool,
) -> Result<Vec<Frame>, String> {
    let count = capacity(size.0, size.1)?;
    let mut out = Vec::with_capacity(count);
    stream_samples(path, size, fps, source, None, Some(cancel), |_, f| {
        out.push(f);
        out.len() < count
    })?;
    check_cancel()?;
    Ok(out)
}

/// The samples a stretch is measured on and, when `dense`, what every one of its frames showed.
/// Reading them all costs little more: the decoder makes them either way.
#[allow(clippy::too_many_arguments)]
pub(super) fn look(
    path: &Path,
    size: (usize, usize),
    fps: f64,
    rate: f64,
    from: Option<f64>,
    duration: f64,
    capacity: usize,
    dense: bool,
    cancel: Option<&AtomicBool>,
) -> Result<(Vec<Frame>, Flashes), String> {
    let frames = (duration * fps).round() as usize;
    let count = ((duration * rate).round() as usize).min(capacity);
    // The fps filter takes the last source frame that rounds to each tick. Use its time on the
    // constant-rate timeline, so a sampled view and its full-rate copy never get two votes.
    let index = |i: usize| {
        ((((i as f64 + 0.5) * fps / rate).ceil() - 1.) as usize).min(frames.saturating_sub(1))
    };
    let mut shot = Vec::with_capacity(count);
    // The decoder doesn't wait for the look at each frame.
    let found = thread::scope(|scope| {
        let (frame, looks) = mpsc::sync_channel::<Frame>(4);
        let looking = scope.spawn(move || {
            let mut scan = Scan::new(size, fps);
            for frame in looks {
                scan.push(frame);
            }
            scan.finish()
        });
        let every = if dense { fps } else { rate };
        let read = stream_samples(path, size, every, false, from, cancel, |i, mut f| {
            let n = if dense { i } else { index(i) };
            f.pts = Time {
                value: (1_000_000. * n as f64 / fps).round() as i64,
                scale: 1_000_000,
            };
            if !dense {
                shot.push(f);
                return shot.len() < count;
            }
            if shot.len() < count && index(shot.len()) == n {
                shot.push(f.clone());
            }
            frame.send(f).is_ok() && i + 1 < frames
        });
        drop(frame);
        let found = looking
            .join()
            .map_err(|_| "The look at every frame stopped");
        read?;
        Ok::<_, String>(found?)
    })?;
    Ok((shot, found))
}

pub(super) fn reference(
    path: &Path,
    (w, h): (usize, usize),
    duration: f64,
    cancel: &AtomicBool,
) -> Result<Vec<Frame>, String> {
    check_cancel()?;
    if duration < 45. || !duration.is_finite() {
        return Ok(vec![]);
    }
    let count = capacity(w, h)?;
    if duration / count as f64 > 30. {
        return super::decode_nv12_seek_samples(path, w, h, duration, count, Some(cancel));
    }
    samples(path, (w, h), count as f64 / duration, true, cancel)
}

pub fn fit(
    source: &Path,
    input: &Path,
    options: &Options,
    cancel: &AtomicBool,
) -> Result<Plan, String> {
    fit_while_preparing(source, input, options, cancel, || Ok(()))
}

/// Original keyframes are independent of both the trim and its analysis.
/// Start them together. Never sample the trim until its encoder has closed.
pub fn fit_while_preparing(
    source: &Path,
    input: &Path,
    options: &Options,
    cancel: &AtomicBool,
    prepare: impl FnOnce() -> Result<(), String>,
) -> Result<Plan, String> {
    let (shot, flashes, refs, duration, count) = thread::scope(|scope| {
        let source_frames = scope.spawn(|| {
            run_with_cancel(Some(cancel), || {
                let info = crate::media::probe(source)?;
                let size = (
                    (info.width as usize).next_multiple_of(2),
                    (info.height as usize).next_multiple_of(2),
                );
                reference(source, size, info.duration, cancel)
            })
        });
        prepare()?;
        let info = crate::media::probe(input)?;
        let size = (info.width as usize, info.height as usize);
        let count = capacity(size.0, size.1)?;
        if !info.fps.is_finite()
            || info.fps <= 0.
            || !(0.0..=30.2).contains(&info.duration)
            || info.duration == 0.
        {
            return Err("Use a readable video excerpt of up to 30 seconds".into());
        }
        let rate = (count as f64 / info.duration).min(6.).min(info.fps);
        let (shot, flashes) = run_with_cancel(Some(cancel), || {
            let (fps, all) = (info.fps, info.duration);
            look(input, size, fps, rate, None, all, count, true, Some(cancel))
        })?;
        check_cancel()?;
        // One rounding tick at the end is possible.
        if shot.len() + 1 < (rate * info.duration).floor() as usize {
            return Err("Overlay analysis stopped before the end of the excerpt".into());
        }
        let refs = source_frames
            .join()
            .map_err(|_| "Source sampling failed")??;
        Ok::<_, String>((shot, flashes, refs, info.duration, count))
    })?;
    let reference = (refs.len() >= count / 2).then_some(refs.as_slice());
    run_with_cancel(Some(cancel), || {
        check_cancel()?;
        let plan = Plan::fit(reference, &shot, duration, options, &flashes)?;
        check_cancel()?;
        Ok(plan)
    })
}

pub fn render(
    input: &Path,
    output: &Path,
    plan: &Plan,
    cancel: &AtomicBool,
) -> Result<EncoderProfile, String> {
    let info = watermark::picture(input)?;
    let fps = info
        .avg_frame_rate
        .value()
        .ok_or("Missing excerpt frame rate")?;
    let w = info.width.ok_or("Missing excerpt width")? as usize;
    let h = info.height.ok_or("Missing excerpt height")? as usize;
    if plan.size() != (w, h) {
        return Err("Overlay analysis belongs to a different picture size".into());
    }
    watermark::render_pipe(input, output, &info, None, cancel, |frames, pipe| {
        let n = thread::available_parallelism()
            .map_or(2, usize::from)
            .div_ceil(2)
            .min(if w * h > 2560 * 1440 { 2 } else { 6 });
        process(
            frames,
            pipe,
            plan,
            fps,
            None,
            n,
            0..usize::MAX,
            0..usize::MAX,
        )
        .map(|(n, _)| n as i64)
    })
}

// One frame in flight per worker. An ordered ring keeps a slow frame from
// growing an unbounded queue. Dropping the channels also ends every worker
// on cancellation or an encoder error. Geometry is shared across workers, and
// the fills steadied over time pass their history on in frame order, so any
// number of workers gives the same picture.
#[allow(clippy::too_many_arguments)]
pub(super) fn process(
    mut input: impl Read,
    mut output: impl Write,
    plan: &Plan,
    fps: f64,
    policy: Option<Repair<'_>>,
    n: usize,
    decoded: Range<usize>,
    emit: Range<usize>,
) -> Result<(usize, PipelineStats), String> {
    let (w, h) = plan.size();
    thread::scope(|scope| {
        let mut joins = vec![];
        let mut ring = Vec::new();
        // Padding ahead of the first emitted frame never reaches a repair.
        let first = emit.start.saturating_sub(decoded.start);
        let start = policy.as_ref().map_or(0., Repair::start);
        let mut policies = policy
            .map_or_else(Vec::new, |p| p.split(n, first))
            .into_iter();
        for _ in 0..n {
            let (tx, work) = mpsc::sync_channel::<(edit_clean::overlays::Picture, bool)>(1);
            let (done, rx) = mpsc::sync_channel(1);
            let mut worker = plan.clone();
            let mut policy = policies.next();
            joins.push(scope.spawn(move || {
                while let Ok((input, use_frame)) = work.recv() {
                    let result = match (use_frame, policy.as_mut()) {
                        (false, _) => Ok(input.original()),
                        (true, Some(p)) => worker.repair_selected(input, p),
                        (true, None) => worker.repair(input),
                    };
                    if done.send(result).is_err() {
                        break;
                    }
                }
                policy.map_or_else(PipelineStats::default, |p| p.stats)
            }));
            ring.push((tx, rx));
        }
        let mut window = plan.window(fps, start);
        let (mut read, mut sent, mut written) = (0usize, 0usize, 0usize);
        let mut eof = false;
        while !eof || written < read {
            check_cancel()?;
            // Reading can lead dispatch by the lookahead radius. At EOF,
            // drain that tail before waiting for the last in-flight frames.
            let reuse = if sent - written == n || (eof && sent == read) {
                let (_, rx) = ring.get(written % n).ok_or("Missing overlay worker")?;
                let frame = rx.recv().map_err(|_| "Overlay worker stopped")??;
                if emit.contains(&(decoded.start + written)) {
                    output
                        .write_all(&frame.y)
                        .and_then(|_| output.write_all(&frame.uv))
                        .map_err(|e| e.to_string())?;
                }
                written += 1;
                Some(frame)
            } else {
                None
            };
            if decoded.start + read >= decoded.end {
                eof = true;
            }
            if !eof {
                let mut frame = reuse.unwrap_or_else(|| Frame {
                    w,
                    h,
                    y: vec![0; w * h],
                    uv: vec![0; w * h / 2],
                    pts: Time {
                        value: 0,
                        scale: 1_000_000,
                    },
                });
                let (first, tail) = frame.y.split_at_mut(1);
                if input.read(first).map_err(|e| e.to_string())? == 0 {
                    eof = true;
                } else {
                    input
                        .read_exact(tail)
                        .and_then(|_| input.read_exact(&mut frame.uv))
                        .map_err(|_| "Incomplete overlay frame")?;
                    frame.pts.value =
                        (1_000_000. * (decoded.start + read) as f64 / fps).round() as i64;
                    window.push(frame)?;
                    read += 1;
                }
            }
            if let Some(job) = window.pop(eof) {
                let (tx, _) = ring.get(sent % n).ok_or("Missing overlay worker")?;
                tx.send((job, emit.contains(&(decoded.start + sent))))
                    .map_err(|_| "Overlay worker stopped")?;
                sent += 1;
            }
        }
        drop(ring);
        let mut stats = PipelineStats::default();
        for join in joins {
            stats.add(&join.join().map_err(|_| "Overlay worker stopped")?);
        }
        let sent = (decoded.start + written)
            .min(emit.end)
            .saturating_sub(decoded.start.max(emit.start));
        Ok((sent, stats))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use edit_clean::{CustomRegion, Method, RemoveOptions, Searches};

    #[test]
    fn a_steadied_fill_is_the_same_however_many_workers_share_the_frames() {
        let (w, h, count) = (160, 96, 24);
        // Brightness jumps from frame to frame, so a fill steadied by the wrong frame shows.
        let source: Vec<u8> = (0..count)
            .flat_map(|i| {
                let light = 60 + (i * 53) % 120;
                (0..w * h * 3 / 2).map(move |p| (light + (p % w) / 4 + p / w / 8) as u8)
            })
            .collect();
        let region = |x: f64, method, start: Option<f64>| CustomRegion {
            bbox: [x, 40., x + 36., 70.],
            start,
            end: start.map(|s| s + 0.35),
            method: Some(method),
            id: None,
            subs: false,
            track: false,
        };
        let ask = RemoveOptions {
            custom_regions: vec![
                region(10., Method::Smooth, None),
                region(90., Method::Texture, Some(0.2)),
            ],
            ..RemoveOptions::default()
        };
        let (selected, methods) = ask.resolve(&[], (w, h)).unwrap();
        let searches = Searches::new(&ask, &selected, 0., 2.4);
        let plan = Plan::empty((w, h));
        let run = |workers: usize| {
            let policy = Repair::new(
                0.,
                2.4,
                &[],
                &searches,
                &selected,
                &methods,
                &[],
                ask.smooth,
            );
            let mut out = vec![];
            // Two frames of padding on each side, as a chunk in the middle of a recording has.
            let (sent, stats) = process(
                source.as_slice(),
                &mut out,
                &plan,
                10.,
                Some(policy),
                workers,
                0..count,
                2..count - 2,
            )
            .unwrap();
            assert_eq!(sent, count - 4);
            (out, stats)
        };
        let (alone, stats) = run(1);
        let frame = w * h * 3 / 2;
        assert!(alone != source[2 * frame..(count - 2) * frame]);
        assert_eq!((stats.smooth, stats.texture), (20, 4));
        for workers in [2, 3, 6] {
            let (shared, counted) = run(workers);
            assert!(shared == alone, "{workers} workers");
            assert_eq!(counted, stats);
        }
    }
}
