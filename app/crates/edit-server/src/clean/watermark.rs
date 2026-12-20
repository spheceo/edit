//! A bounded watermark preview reads one local original and leaves the project's media, timeline,
//! detections and clean settings alone. Only the excerpt is decoded by the detector and cleaner.
//! The two playable copies live in the preview cache, outside project sync.

mod astra;

use crate::App;
use edit_engine::clean::watermark;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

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
    cancel: Arc<AtomicBool>,
) -> Result<Value, String> {
    let started = Instant::now();
    let [start, end] = span;
    let (scratch, dir) = {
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
            let _lease = crate::encoder::background_blocking(|| cancel.load(Ordering::Acquire))?;
            watermark::excerpt(
                &path,
                &scratch.path().join("before.mp4"),
                span,
                overview.as_deref(),
                &cancel,
            )?;
            Ok::<_, String>((scratch, dir.join(crate::transcribe::uuid())))
        })
        .await
        .map_err(|e| e.to_string())??
    };
    let input = scratch.path().join("before.mp4");
    let prepare_ms = started.elapsed().as_millis();
    let mut result = if with_astra {
        astra::run(&app, input, cancel).await?
    } else {
        tokio::task::spawn_blocking(move || repair(input, &cancel, None))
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
    result["before"] = json!(dir.join("before.mp4"));
    result["file"] = json!(dir.join("after.mp4"));
    result["sourceRange"] = json!(span);
    result["prepareMs"] = json!(prepare_ms);
    result["totalMs"] = json!(started.elapsed().as_millis());
    Ok(result)
}

fn repair(input: PathBuf, cancel: &AtomicBool, expected: Option<&str>) -> Result<Value, String> {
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
    let count = mark.pixels.len();
    let _lease = crate::encoder::background_blocking(|| cancel.load(Ordering::Acquire))?;
    let render = Instant::now();
    let encoder = watermark::render(&input, &output, &mark, cancel)?;
    let finished = edit_engine::media::probe(&output)?;
    Ok(
        json!({"file":output,"bbox":bbox,"corner":corner,"pixels":count,"width":finished.width,
        "height":finished.height,"fps":finished.fps,"duration":finished.duration,"encoder":encoder.name(),
        "detectMs":detect_ms,"renderMs":render.elapsed().as_millis()}),
    )
}

#[cfg(test)]
mod tests {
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
