//! An opt-in preview on an isolated excerpt. The only context from outside
//! the excerpt is a bounded set of local source keyframes to separate static
//! publisher graphics from signs, people and nearly stationary backgrounds.
//! No other part of the original is rendered or exposed to the reviewer.

use super::{run_with_cancel, stream_samples, watermark, EncoderProfile, Frame, Time};
use crate::util::check_cancel;
pub use edit_clean::overlays::{Guide, Options, Plan, Region};
use std::{
    io::{Read, Write},
    path::Path,
    sync::{atomic::AtomicBool, mpsc},
    thread,
};

fn capacity(w: usize, h: usize) -> Result<usize, String> {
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
    stream_samples(path, size, fps, source, Some(cancel), |_, f, _| {
        out.push(f);
        out.len() < count
    })?;
    check_cancel()?;
    Ok(out)
}

fn reference(path: &Path, cancel: &AtomicBool) -> Result<Vec<Frame>, String> {
    check_cancel()?;
    let info = crate::media::probe(path)?;
    if info.duration < 45. || !info.duration.is_finite() {
        return Ok(vec![]);
    }
    let (w, h) = (
        (info.width as usize).next_multiple_of(2),
        (info.height as usize).next_multiple_of(2),
    );
    let count = capacity(w, h)?;
    // Avoid reading an entire long recording to see just a few keyframes.
    // On short material a single demux is cheaper than many process starts.
    if info.duration / count as f64 > 30. {
        return super::decode_nv12_seek_samples(path, w, h, info.duration, count, Some(cancel));
    }
    samples(path, (w, h), count as f64 / info.duration, true, cancel)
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
    let (shot, refs, duration, count) = thread::scope(|scope| {
        let source_frames =
            scope.spawn(|| run_with_cancel(Some(cancel), || reference(source, cancel)));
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
        let mut shot = run_with_cancel(Some(cancel), || samples(input, size, rate, false, cancel))?;
        if shot.len() < (rate * info.duration).floor() as usize {
            return Err("Overlay analysis stopped before the end of the excerpt".into());
        }
        // The fps filter takes the last source frame that rounds to
        // each tick. Use its time on the constant-rate excerpt timeline,
        // so a sampled view and its full-rate copy never get two votes.
        for (i, frame) in shot.iter_mut().enumerate() {
            let index = (((i as f64 + 0.5) * info.fps / rate).ceil() - 1.)
                .min((info.duration * info.fps).round() - 1.);
            frame.pts = Time {
                value: (1_000_000. * index / info.fps).round() as i64,
                scale: 1_000_000,
            };
        }
        let refs = source_frames
            .join()
            .map_err(|_| "Source sampling failed")??;
        Ok::<_, String>((shot, refs, info.duration, count))
    })?;
    let reference = (refs.len() >= count / 2).then_some(refs.as_slice());
    run_with_cancel(Some(cancel), || {
        check_cancel()?;
        let plan = Plan::fit(reference, &shot, duration, options)?;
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
        process(frames, pipe, plan, fps)
    })
}

// One frame in flight per worker. An ordered ring keeps a slow frame from
// growing an unbounded queue. Dropping the channels also ends every worker
// on cancellation or an encoder error. Geometry is shared across workers.
fn process(
    mut input: impl Read,
    mut output: impl Write,
    plan: &Plan,
    fps: f64,
) -> Result<i64, String> {
    let (w, h) = plan.size();
    let n = thread::available_parallelism()
        .map_or(2, usize::from)
        .div_ceil(2)
        .min(if w * h > 2560 * 1440 { 2 } else { 6 });
    thread::scope(|scope| {
        let mut ring = Vec::new();
        for _ in 0..n {
            let (tx, work) = mpsc::sync_channel::<edit_clean::overlays::Picture>(1);
            let (done, rx) = mpsc::sync_channel(1);
            let mut worker = plan.clone();
            scope.spawn(move || {
                while let Ok(input) = work.recv() {
                    if done.send(worker.repair(input)).is_err() {
                        break;
                    }
                }
            });
            ring.push((tx, rx));
        }
        let mut window = plan.window(fps);
        let (mut read, mut sent, mut written) = (0usize, 0usize, 0usize);
        let mut eof = false;
        while !eof || written < read {
            check_cancel()?;
            // Reading can lead dispatch by the lookahead radius. At EOF,
            // drain that tail before waiting for the last in-flight frames.
            let reuse = if sent - written == n || (eof && sent == read) {
                let (_, rx) = ring.get(written % n).ok_or("Missing overlay worker")?;
                let frame = rx.recv().map_err(|_| "Overlay worker stopped")??;
                output
                    .write_all(&frame.y)
                    .and_then(|_| output.write_all(&frame.uv))
                    .map_err(|e| e.to_string())?;
                written += 1;
                Some(frame)
            } else {
                None
            };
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
                    frame.pts.value = (1_000_000. * read as f64 / fps).round() as i64;
                    window.push(frame)?;
                    read += 1;
                }
            }
            if let Some(job) = window.pop(eof) {
                let (tx, _) = ring.get(sent % n).ok_or("Missing overlay worker")?;
                tx.send(job).map_err(|_| "Overlay worker stopped")?;
                sent += 1;
            }
        }
        Ok(written as i64)
    })
}
