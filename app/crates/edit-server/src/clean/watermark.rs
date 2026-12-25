//! A bounded watermark preview reads one local original and leaves the project's media, timeline,
//! detections and clean settings alone. Optional logo calibration samples local keyframes.
//! The two playable copies live in the preview cache, outside project sync.

mod astra;

use crate::App;
use edit_engine::clean::{overlays, watermark};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

// Keep working paths and coordinates typed until the preview has been published.
// Astra never supplies a file name or authorizes timestamp removal.
#[derive(Clone)]
struct Repair {
    file: PathBuf,
    bbox: [u32; 4],
    corner: &'static str,
    pixels: usize,
    info: edit_engine::media::Probe,
    encoder: &'static str,
    detect_ms: u128,
    render_ms: u128,
    astra: Option<Value>,
    regions: Option<Vec<overlays::Region>>,
    guides: Vec<overlays::Guide>,
}

/// What `compare` reads of a repaired region.
#[derive(serde::Deserialize)]
struct Spanned {
    span: [f64; 2],
}

struct Scan {
    source: PathBuf,
    options: overlays::Options,
    plan: overlays::Plan,
    elapsed: u128,
}

fn range(start: f64, end: f64, duration: f64) -> Result<(), String> {
    if !duration.is_finite()
        || start < 0.0
        || !(0.0..=30.0 + 1e-8).contains(&(end - start))
        || end <= start
        || end > duration + 1e-6
    {
        return Err("Give a range within this footage, up to 30 seconds long.".into());
    }
    Ok(())
}

pub(crate) async fn preview(
    app: Arc<App>,
    id: String,
    media: String,
    span: [f64; 2],
    with_astra: bool,
    options: Option<overlays::Options>,
) -> Result<Value, String> {
    let cancel = Arc::new(AtomicBool::new(false));
    let _held = super::CancelOnDrop(Some(cancel.clone()));
    let started = Instant::now();
    let [start, end] = span;
    if let Some(opts) = &options {
        opts.validate(end - start)?;
    }
    let (scratch, dir, scan, prepare_ms) = {
        let app = app.clone();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            let live = app.store.get(&id).ok_or("no such project")?;
            let original = super::resolve_original_media(&live.project, &media)?;
            range(start, end, original.duration)?;
            let path = PathBuf::from(super::local_original_path(&app, original)?);
            let dir = app.store.cache_dir().join("clean-preview").join(&id);
            let scratch =
                crate::effects::Scratch::new(&dir, "watermark-").map_err(|e| e.to_string())?;
            let overview = with_astra.then(|| scratch.path().join("overview.mp4"));
            let before = scratch.path().join("before.mp4");
            let lease = crate::encoder::background_blocking(|| cancel.load(Ordering::Acquire))?;
            let mut prepare_ms = 0;
            let prepare = || {
                let made = watermark::excerpt(&path, &before, span, overview.as_deref(), &cancel);
                drop(lease);
                prepare_ms = started.elapsed().as_millis();
                made.map(|_| ())
            };
            let scan = if let Some(options) = options {
                let plan =
                    overlays::fit_while_preparing(&path, &before, &options, &cancel, prepare)?;
                // Keyframe reads overlap the trim. Report only the remaining wait.
                Some(Arc::new(Scan {
                    source: path,
                    options,
                    plan,
                    elapsed: started.elapsed().as_millis().saturating_sub(prepare_ms),
                }))
            } else {
                prepare()?;
                None
            };
            Ok::<_, String>((
                scratch,
                dir.join(crate::transcribe::uuid()),
                scan,
                prepare_ms,
            ))
        })
        .await
        .map_err(|e| e.to_string())??
    };
    let input = scratch.path().join("before.mp4");
    let result = if with_astra {
        astra::run(&app, input, scan, cancel).await?
    } else {
        tokio::task::spawn_blocking(move || match scan {
            Some(scan) => repair_overlays(input, &cancel, &scan, vec![]),
            None => repair(input, &cancel, None),
        })
        .await
        .map_err(|e| e.to_string())??
    };
    let ready = dir.clone();
    tokio::task::spawn_blocking(move || {
        if with_astra {
            std::fs::remove_file(scratch.path().join("overview.mp4"))?;
        }
        std::fs::rename(scratch.path(), ready)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    let mut report = json!({
        "before":dir.join("before.mp4"), "file":dir.join("after.mp4"), "sourceRange":span,
        "width":result.info.width, "height":result.info.height,
        "fps":result.info.fps, "duration":result.info.duration, "encoder":result.encoder,
        "prepareMs":prepare_ms, "detectMs":result.detect_ms, "renderMs":result.render_ms,
        "totalMs":started.elapsed().as_millis(), "astra":result.astra,
    });
    let fields = report.as_object_mut().ok_or("Invalid preview result")?;
    if let Some(regions) = result.regions {
        if regions
            .iter()
            .any(|r| r.method == "motion-fill" || r.method == "opaque-plate")
        {
            fields.insert("reviewWarning".into(), json!("An opaque overlay hid the scene. Check movement and edges in the filled area before using this footage."));
        }
        fields.insert("regions".into(), json!(regions));
        fields.insert("guides".into(), json!(result.guides));
    } else {
        fields.insert("bbox".into(), json!(result.bbox));
        fields.insert("corner".into(), json!(result.corner));
        fields.insert("pixels".into(), json!(result.pixels));
    }
    Ok(report)
}

/// The times to compare: the middle of what was repaired first, halfway and last.
fn compared_at(regions: &[Spanned], duration: f64) -> Vec<f64> {
    let mut middles: Vec<f64> = regions
        .iter()
        .map(|r| (r.span[0] + r.span[1]) / 2.)
        .collect();
    middles.sort_by(f64::total_cmp);
    let last = middles.len().saturating_sub(1);
    let mut times: Vec<f64> = Vec::new();
    for i in [0, last / 2, last] {
        let at = middles.get(i).copied().unwrap_or(duration / 2.);
        let at = at.min(duration - 0.05).max(0.);
        if !times.iter().any(|one| (one - at).abs() < 0.2) {
            times.push(at);
        }
    }
    times
}

/// What a preview changed, before beside after, for the agent to see with its answer (#225).
pub(crate) fn compare(made: &Value) -> Result<(edit_engine::render::RgbaImage, String), String> {
    let text = |key: &str| made.get(key).and_then(Value::as_str).ok_or("no preview");
    let number = |key: &str| made.get(key).and_then(Value::as_f64).ok_or("no preview");
    let (before, after) = (text("before")?, text("file")?);
    let regions: Vec<Spanned> = made
        .get("regions")
        .and_then(|all| serde_json::from_value(all.clone()).ok())
        .unwrap_or_default();
    let times = compared_at(&regions, number("duration")?);
    let size = super::sheet_size(number("width")? as u32, number("height")? as u32, 640);
    let mut images = Vec::new();
    let mut labels = Vec::new();
    for &time in &times {
        for (path, said) in [(before, "before"), (after, "after")] {
            images.push(super::sheet_frame(path, time, size)?);
            labels.push(format!("{} s {said}", super::to_fixed(time, 2)));
        }
    }
    let plan = edit_engine::sheet::plan(
        images.len(),
        size,
        edit_engine::sheet::budget_for(images.len(), true),
        Some(2),
        false,
    );
    let sheet = edit_engine::sheet::compose(&images, &labels, None, &plan);
    Ok((
        sheet,
        "Before on the left, after on the right (excerpt seconds). Look closer, or at other moments, with look_at_media and the before or file path, zoom or detail.".to_owned(),
    ))
}

fn repair_overlays(
    input: PathBuf,
    cancel: &AtomicBool,
    scan: &Scan,
    extra: Vec<overlays::Guide>,
) -> Result<Repair, String> {
    let start = Instant::now();
    let mut options = scan.options.clone();
    let revised;
    let plan = if extra.is_empty() {
        &scan.plan
    } else {
        options.guides.extend(extra);
        revised = overlays::fit(&scan.source, &input, &options, cancel)?;
        &revised
    };
    let detect_ms = scan.elapsed + start.elapsed().as_millis();
    let mut boxes = plan.regions.iter().map(|r| r.bounds);
    let first = boxes.next().ok_or(
        "No confirmed overlays. Try a timed guide or select this range on the longer original so Edit can measure the background.",
    )?;
    let (l, t, r, b) = boxes.fold(first, |a, b| {
        (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))
    });
    let file = input.with_file_name("after.mp4");
    let _lease = crate::encoder::background_blocking(|| cancel.load(Ordering::Acquire))?;
    let render = Instant::now();
    let encoder = overlays::render(&input, &file, plan, cancel)?;
    Ok(Repair {
        info: edit_engine::media::probe(&file)?,
        file,
        bbox: [l, t, r, b].map(|n| n as u32),
        corner: "",
        pixels: 0,
        encoder: encoder.name(),
        detect_ms,
        render_ms: render.elapsed().as_millis(),
        astra: None,
        regions: Some(plan.regions.clone()),
        guides: options.guides,
    })
}

fn repair(input: PathBuf, cancel: &AtomicBool, expected: Option<&str>) -> Result<Repair, String> {
    let dir = input.parent().ok_or("missing preview folder")?;
    let output = dir.join("after.mp4");
    let start = Instant::now();
    let mark = watermark::detect(&input, cancel)?;
    let detect_ms = start.elapsed().as_millis();
    let bbox = mark.bbox;
    let (w, h) = mark.frame;
    let corner = match (bbox.0 + bbox.2 < w, bbox.1 + bbox.3 < h) {
        (true, true) => "top-left",
        (false, true) => "top-right",
        (true, false) => "bottom-left",
        (false, false) => "bottom-right",
    };
    if expected.is_some_and(|candidate| candidate != corner) {
        return Err("Astra and Edit disagree about the logo position. No repair was made.".into());
    }
    let _lease = crate::encoder::background_blocking(|| cancel.load(Ordering::Acquire))?;
    let render = Instant::now();
    let encoder = watermark::render(&input, &output, &mark, cancel)?;
    Ok(Repair {
        info: edit_engine::media::probe(&output)?,
        file: output,
        bbox: [bbox.0, bbox.1, bbox.2, bbox.3].map(|n| n as u32),
        corner,
        pixels: mark.pixels.len(),
        encoder: encoder.name(),
        detect_ms,
        render_ms: render.elapsed().as_millis(),
        astra: None,
        regions: None,
        guides: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_comparison_shows_repaired_moments_inside_the_excerpt() {
        let at = |spans: &[[f64; 2]]| {
            let regions: Vec<_> = spans.iter().map(|&span| super::Spanned { span }).collect();
            super::compared_at(&regions, 10.)
        };
        assert_eq!(at(&[[6., 8.], [1., 3.], [4., 5.]]), [2., 4.5, 7.]);
        assert_eq!(at(&[[0., 10.]]), [5.]);
        assert_eq!(at(&[]), [5.]);
        assert_eq!(at(&[[10., 12.]]), [9.95]);
    }

    #[test]
    fn the_preview_is_always_a_short_excerpt() {
        assert!(super::range(12.3, 42.3, 45.).is_ok());
        for (a, b) in [
            (-1., 2.),
            (0., 31.),
            (22., 48.),
            (10., 10.),
            (2., 1.),
            (f64::NAN, 2.),
        ] {
            assert!(super::range(a, b, 45.).is_err());
        }
    }
}
