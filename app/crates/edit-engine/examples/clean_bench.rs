//! Times `edit clean` on one video the way a project clean runs it: detection, then removal of
//! every chunk from a cold chunk cache. Prints wall seconds, × realtime and how each overlay fill
//! was made. A measurement, not a test: `cargo run -p edit-engine --release --example clean_bench
//! -- <video> <out dir> [auto|math|texture|smooth] [auto|gpu|cpu] [guides.json]`. Detections are kept in
//! `<out dir>/<video>.detections.json` so later runs time removal alone.

// A measurement run by hand: a bad input should stop it loudly.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::time::Instant;

use edit_clean::{ComputeDevice, Detection, Method, RemoveOptions};
use edit_engine::clean::{clean_prepared, detect_ranges, CleanRequest, CHUNK_VERSION};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let input = PathBuf::from(args.first().expect("video"));
    let out_dir = PathBuf::from(args.get(1).expect("out dir"));
    let method: Method = args.get(2).map_or(Method::Auto, |m| m.parse().unwrap());
    let device: ComputeDevice = args
        .get(3)
        .map_or(ComputeDevice::Auto, |d| d.parse().unwrap());
    std::fs::create_dir_all(&out_dir).unwrap();
    let (input, out_dir) = (
        input.canonicalize().unwrap(),
        out_dir.canonicalize().unwrap(),
    );
    let stem = input.file_stem().unwrap().to_string_lossy().into_owned();

    let det_path = out_dir.join(format!(
        "{stem}.v{CHUNK_VERSION}.{}.detections.json",
        edit_engine::media::media_key(&input)
    ));
    let mut masks = None;
    let detections: Vec<Detection> = if det_path.is_file() {
        serde_json::from_slice(&std::fs::read(&det_path).unwrap()).unwrap()
    } else {
        let t = Instant::now();
        let (d, prepared, _) = detect_ranges(&input, None, None, None, |_| {}).unwrap();
        masks = Some(prepared);
        let secs = t.elapsed().as_secs_f64();
        println!(
            "detect   {:>7.1} s  {:>6.1}× realtime  {} overlays",
            secs,
            d.duration / secs,
            d.detections.len()
        );
        for one in &d.unsure {
            println!("  unsure   {one:?}");
        }
        std::fs::write(&det_path, serde_json::to_vec_pretty(&d.detections).unwrap()).unwrap();
        d.detections
    };
    for d in &detections {
        println!(
            "  {:<8} {:?} bbox {:?} spans {}",
            d.id,
            d.kind,
            d.bbox,
            d.spans.len()
        );
    }

    let work_dir = out_dir.join(format!("{stem}-{method}-{device}-chunks"));
    let _ = std::fs::remove_dir_all(&work_dir);
    let output = out_dir.join(format!("{stem}.{method}.{device}.mp4"));
    let req = CleanRequest {
        input: input.clone(),
        output: output.clone(),
        work_dir,
        detections: Some(detections),
        options: RemoveOptions {
            method,
            device,
            guides: args.get(4).map_or_else(Vec::new, |path| {
                serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
            }),
            ..RemoveOptions::default()
        },
        chunk_seconds: None,
        encoder: None,
        used: None,
        source_id: None,
    };
    let t = Instant::now();
    let out = clean_prepared(&req, masks.as_ref(), None, |_| {}).unwrap();
    let secs = t.elapsed().as_secs_f64();
    println!(
        "remove   {:>7.1} s  {:>6.1}× realtime  {}x{} {:.0} s  method {method}  backend {}  encoder {}",
        secs,
        out.duration / secs,
        out.width,
        out.height,
        out.duration,
        out.backend,
        out.encoder
    );
    println!(
        "  fills: math {} texture {} smooth {} kept {}",
        out.stats.math, out.stats.texture, out.stats.smooth, out.stats.kept
    );
    println!("  {:?}", out.stats.found);
    println!("  {}", output.display());
}
