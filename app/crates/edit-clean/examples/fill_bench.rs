//! Times `FramePipeline` alone (no decode, no encode) on frames already in memory: how fast each
//! removal method cleans one frame. `cargo run -p edit-clean --release --example fill_bench --
//! <video> <detections.json> [frames] [method…]`. Frames are read with the system FFmpeg.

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

use edit_clean::{Detection, Frame, FramePipeline, Inpainter, Method, RemoveOptions, Time};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let video = &args[0];
    let detections: Vec<Detection> =
        serde_json::from_slice(&std::fs::read(&args[1]).unwrap()).unwrap();
    let n: usize = args.get(2).map_or(300, |s| s.parse().unwrap());
    let methods: Vec<Method> = if args.len() > 3 {
        args[3..].iter().map(|m| m.parse().unwrap()).collect()
    } else {
        vec![Method::Smooth, Method::Texture, Method::Math, Method::Auto]
    };

    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
        .args(["stream=width,height", "-of", "csv=p=0", video])
        .output()
        .unwrap();
    let dims = String::from_utf8(probe.stdout).unwrap();
    let mut it = dims.trim().split(',').map(|s| s.parse::<usize>().unwrap());
    let (w, h) = (it.next().unwrap(), it.next().unwrap());

    let mut child = Command::new("ffmpeg")
        .args(["-v", "error", "-i", video, "-frames:v", &n.to_string()])
        .args(["-f", "rawvideo", "-pix_fmt", "nv12", "pipe:1"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = child.stdout.take().unwrap();
    let mut frames = Vec::with_capacity(n);
    for i in 0..n {
        let mut y = vec![0u8; w * h];
        let mut uv = vec![0u8; w * h / 2];
        if out.read_exact(&mut y).is_err() || out.read_exact(&mut uv).is_err() {
            break;
        }
        frames.push(Frame {
            pts: Time {
                value: (i as f64 / 30.0 * 1000.0).round() as i64,
                scale: 1000,
            },
            w,
            h,
            y,
            uv,
        });
    }
    let _ = child.wait();
    let samples: Vec<Frame> = frames.iter().step_by(6).cloned().collect();
    let model = Arc::new(Inpainter::builtin("a1-lumen").unwrap().unwrap());

    for method in methods {
        let opts = RemoveOptions::default().method(method);
        let (selected, plan) = opts.resolve(&detections, (w, h)).unwrap();
        let refs: Vec<&Detection> = selected.iter().collect();
        let mut p = FramePipeline::new(
            (w, h),
            &samples,
            &refs,
            plan,
            opts.smooth,
            Some(model.clone()),
        )
        .unwrap();
        let t = Instant::now();
        let mut done = 0usize;
        for f in &frames {
            if p.push(f.clone()).is_some() {
                done += 1;
            }
        }
        done += p.flush().len();
        let secs = t.elapsed().as_secs_f64();
        let s = p.stats();
        println!(
            "{method:<8} {done} frames {w}x{h}: {:>7.2} ms/frame  {:>6.1} fps one thread   (math {} texture {} smooth {} inpaint {})",
            secs * 1000.0 / done as f64,
            done as f64 / secs,
            s.math,
            s.texture,
            s.smooth,
            s.inpaint
        );
    }
}
