//! Times model inpainting on #62's layout (Dec 5): a subtitle band at 19–82% × 80–96% of the frame
//! plus two corner logo boxes, ~22% of the picture, on frames already in memory (no decode or
//! encode), against smooth as the no-model baseline. `cargo run -p edit-clean --release --example
//! inpaint_bench -- <video> [frames] [height]`; `height` rescales with the system FFmpeg (480 or
//! 1080). Prints ms/frame and × realtime at 30 fps for smooth, inpaint on CPU, and inpaint on the
//! GPU when there is one.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Instant;

use edit_clean::{
    Detection, Frame, FramePipeline, GpuInpainter, Inpainter, Kind, Method, RemoveOptions, Span,
    Time,
};

fn rect(w: usize, h: usize, x0: f64, y0: f64, x1: f64, y1: f64) -> (usize, usize, usize, usize) {
    let even = |v: f64, n: usize| ((v * n as f64) as usize) & !1;
    (even(x0, w), even(y0, h), even(x1, w), even(y1, h))
}

fn layout(w: usize, h: usize, secs: f64) -> Vec<Detection> {
    let band = rect(w, h, 0.19, 0.80, 0.82, 0.96);
    let mut out = vec![Detection {
        kind: Kind::Subs,
        id: "subs1".into(),
        hash: "band".into(),
        text: String::new(),
        bbox: band,
        frame: (w, h),
        pixels: Vec::new(),
        spans: vec![Span {
            start: 0.0,
            end: secs,
            bbox: band,
        }],
        manual: true,
    }];
    for (i, b) in [
        rect(w, h, 0.03, 0.04, 0.17, 0.12),
        rect(w, h, 0.83, 0.04, 0.97, 0.12),
    ]
    .into_iter()
    .enumerate()
    {
        let pixels = (b.1..b.3)
            .flat_map(|y| (b.0..b.2).map(move |x| y * w + x))
            .collect();
        out.push(Detection {
            kind: Kind::Logo,
            id: format!("logo{}", i + 1),
            hash: format!("l{i}"),
            text: String::new(),
            bbox: b,
            frame: (w, h),
            pixels,
            spans: Vec::new(),
            manual: true,
        });
    }
    out
}

fn read(video: &str, n: usize, height: usize) -> Vec<Frame> {
    let scale = format!("scale=-2:{height}");
    let mut child = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-i",
            video,
            "-vf",
            &scale,
            "-frames:v",
            &n.to_string(),
        ])
        .args(["-f", "rawvideo", "-pix_fmt", "nv12", "pipe:1"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
        .args(["stream=width,height", "-of", "csv=p=0", video])
        .output()
        .unwrap();
    let dims = String::from_utf8(probe.stdout).unwrap();
    let mut it = dims.trim().split(',').map(|s| s.parse::<usize>().unwrap());
    let (sw, sh) = (it.next().unwrap(), it.next().unwrap());
    let w = ((sw * height / sh) + 1) & !1;
    let h = height;
    let mut out = child.stdout.take().unwrap();
    let mut frames = Vec::with_capacity(n);
    for i in 0..n {
        let mut y = vec![0u8; w * h];
        let mut uv = vec![0u8; w * h / 2];
        if out.read_exact(&mut y).is_err() || out.read_exact(&mut uv).is_err() {
            break;
        }
        let pts = Time {
            value: (i as f64 / 30.0 * 1000.0).round() as i64,
            scale: 1000,
        };
        frames.push(Frame { pts, w, h, y, uv });
    }
    let _ = child.wait();
    frames
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let video = &args[0];
    let n: usize = args.get(1).map_or(120, |s| s.parse().unwrap());
    let height: usize = args.get(2).map_or(480, |s| s.parse().unwrap());
    let frames = read(video, n, height);
    let (w, h) = (frames[0].w, frames[0].h);
    let detections = layout(w, h, n as f64 / 30.0 + 1.0);
    let samples: Vec<Frame> = frames.iter().step_by(6).cloned().collect();
    let model = Arc::new(Inpainter::builtin("a1-lumen").unwrap().unwrap());
    let gpu = GpuInpainter::try_standalone(&model).map(Arc::new);

    let runs: Vec<(&str, Method, bool)> = vec![
        ("smooth", Method::Smooth, false),
        ("inpaint cpu", Method::Inpaint, false),
        ("inpaint gpu", Method::Inpaint, true),
    ];
    for (name, method, on_gpu) in runs {
        if on_gpu && gpu.is_none() {
            println!("{name:<12} no hardware GPU");
            continue;
        }
        let opts = RemoveOptions::default().method(method);
        let (selected, plan) = opts.resolve(&detections, (w, h)).unwrap();
        let refs: Vec<&Detection> = selected.iter().collect();
        let p = FramePipeline::new(
            (w, h),
            &samples,
            &refs,
            plan,
            opts.smooth,
            Some(model.clone()),
        )
        .unwrap();
        let mut p = if on_gpu {
            p.with_gpu_inpainter(gpu.clone())
        } else {
            p
        };
        let t = Instant::now();
        let mut out = Vec::new();
        for f in &frames {
            if on_gpu {
                p.push_batched(f.clone(), &mut out);
            } else if let Some(f) = p.push(f.clone()) {
                out.push(f);
            }
        }
        if on_gpu {
            p.flush_batched(&mut out);
        } else {
            out.extend(p.flush());
        }
        let secs = t.elapsed().as_secs_f64();
        let s = p.stats();
        let fps = out.len() as f64 / secs;
        println!(
            "{name:<12} {} frames {w}x{h}: {:>7.1} ms/frame  {:>6.1} fps  {:>5.2}× realtime   (smooth {} inpaint {})",
            out.len(),
            secs * 1000.0 / out.len() as f64,
            fps,
            fps / 30.0,
            s.smooth,
            s.inpaint
        );
    }
}
