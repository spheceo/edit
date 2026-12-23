//! Compare an effect against the same moments of a project video or still.
//! Both sides share project coordinates, grid and crop before the sheet scales.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
use super::{
    blocking, effects, error_lines, house_line, image, look, ready_line, text, told_of_webgl,
    Answer, Call, Content, EFFECT_FRAMES_MOST,
};
use edit_core::MediaKind;
use edit_engine::render::{self, RgbaImage};
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

fn filters(grid: bool, zoom: Option<&Value>, w: u32, h: u32, size: u32) -> Result<String, String> {
    if w == 0 || h == 0 {
        return Err("comparison needs positive frame dimensions".into());
    }
    let mut filters = vec![format!("scale={w}:{h},setsar=1")];
    if grid {
        let rows = ((12. * f64::from(h) / f64::from(w)).round() as u32).clamp(1, 36);
        let line = (w / 640).max(2);
        let font = (h / rows * 18 / 100).max(12);
        for col in 1..12 {
            filters.push(format!(
                "drawbox=x={}:y=0:w={line}:h={h}:color=yellow@0.8:t=fill",
                col * w / 12
            ));
        }
        for row in 1..rows {
            filters.push(format!(
                "drawbox=x=0:y={}:w={w}:h={line}:color=yellow@0.8:t=fill",
                row * h / rows
            ));
        }
        for col in 0..12 {
            for row in 0..rows {
                let letter = char::from(b'A' + col);
                filters.push(format!("drawtext=text='{letter}{}':x={}:y={}:fontsize={font}:fontcolor=yellow:box=1:boxcolor=black@0.55",row+1,u32::from(col)*w/12+line+3,row*h/rows+line+3));
            }
        }
    }
    if let Some(z) = zoom.filter(|z| !z.is_null()) {
        let n = |k: &str| {
            z.get(k)
                .and_then(Value::as_f64)
                .map(|v| v.round() as u32)
                .ok_or("zoom needs x, y, width and height")
        };
        let x = n("x")?.min(w.saturating_sub(16));
        let y = n("y")?.min(h.saturating_sub(16));
        // Check the requested size before rounding, just as regionOf did.
        if ["width", "height"]
            .iter()
            .any(|key| z.get(*key).and_then(Value::as_f64).is_some_and(|v| v < 16.))
        {
            return Err("zoom needs at least 16 by 16 pixels".into());
        }
        let cw = n("width")?.min(w - x);
        let ch = n("height")?.min(h - y);
        if cw < 16 || ch < 16 {
            return Err("zoom needs at least 16 by 16 pixels".into());
        }
        filters.push(format!("crop={cw}:{ch}:{x}:{y}"));
    }
    filters.push(format!(
        "scale={size}:{size}:force_original_aspect_ratio=decrease:force_divisible_by=2,setsar=1"
    ));
    Ok(filters.join(","))
}
fn sheet(
    dir: &Path,
    filter: &str,
    reference: bool,
    labels: &[String],
    columns: usize,
    rows: usize,
) -> Result<Vec<u8>, String> {
    let mut cmd = vec![
        crate::config::tool("ffmpeg").to_string_lossy().into_owned(),
        "-v".into(),
        "error".into(),
        "-y".into(),
        "-i".into(),
        // A page's stills are JPEGs, and FFmpeg reads a file by its name's ending.
        dir.join(if dir.join("ours000.jpg").is_file() {
            "ours%03d.jpg"
        } else {
            "ours%03d.png"
        })
        .display()
        .to_string(),
    ];
    let font = super::label_font(dir)?;
    let labeled = |left: bool| {
        let y = if filter.contains("drawtext=") {
            "h-th-6"
        } else {
            "6"
        };
        let mut graph = filter.replace("drawtext=", &format!("drawtext=fontfile='{font}':"));
        for (i, label) in labels.iter().enumerate() {
            // Labels contain only times and frame counts generated below.
            let text = match label.split_once(" (") {
                Some((_, theirs)) if left => theirs.trim_end_matches(')'),
                Some((ours, _)) => ours,
                _ => label.as_str(),
            };
            graph.push_str(&format!(",drawtext=fontfile='{font}':text='{text}':x=6:y={y}:fontsize=18:fontcolor=yellow:box=1:boxcolor=black@0.75:enable='eq(n,{i})'"));
        }
        graph
    };
    let ours = labeled(false);
    let graph = if reference {
        cmd.extend(["-i".into(), dir.join("ref%03d.png").display().to_string()]);
        let theirs = labeled(true);
        format!("[1:v]{theirs}[left];[0:v]{ours}[right];[left][right]hstack,")
    } else {
        format!("[0:v]{ours},")
    };
    cmd.extend([
        "-filter_complex".into(),
        format!("{graph}tile={columns}x{rows}:padding=4"),
        "-frames:v".into(),
        "1".into(),
        "-q:v".into(),
        "3".into(),
        "-f".into(),
        "image2pipe".into(),
        "-vcodec".into(),
        "mjpeg".into(),
        "pipe:1".into(),
    ]);
    let done = crate::process::run(&cmd, Duration::from_secs(90)).map_err(|e| e.to_string())?;
    if !done.status.success() || done.stdout.is_empty() {
        return Err(format!("comparison sheet: {}", done.stderr_text()));
    }
    Ok(done.stdout)
}
/// A cloud range request can fail halfway through reading the picture. The
/// decoder discards its failed reader, so one new attempt reopens the stream.
/// Local file errors and an empty result are not transient range errors.
fn read_reference<T>(path: &str, mut read: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    match read() {
        Err(_) if edit_engine::util::is_url(Path::new(path)) => read(),
        result => result,
    }
}

pub(super) async fn compare(call: &Call, name: &str) -> Answer {
    let live = call.app.store.get(&call.project).ok_or("no such project")?;
    let p = &live.project;
    let fps = p.fps();
    let beside = call.args.get("beside").filter(|v| !v.is_null());
    let reference = if let Some(v) = beside {
        let id = v
            .get("media_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let media = p.media(id).cloned().ok_or_else(|| {
            format!("beside.media_id: no media {id} (the reference's, from look_at_media)")
        })?;
        // Prefer the full-resolution original. A cloud-only media may have
        // a complete local copy or need this server's playback URL.
        let mut source = look::MediaFrames::new(&call.app, &call.project, media).await;
        if !source.draws_from_code() && !Path::new(&source.media.path).is_file() {
            source.media.path = crate::timeline_media::picture_input(
                &call.app.media,
                call.app.port(),
                &source.media,
            )
            .ok_or_else(|| format!("beside.media_id: no picture available for {id}"))?;
        }
        Some(source)
    } else {
        None
    };
    let offset = beside
        .and_then(|v| v.get("start"))
        .and_then(Value::as_f64)
        .unwrap_or_default();
    let most = if reference.is_some() {
        24
    } else {
        EFFECT_FRAMES_MOST
    };
    let mut rest = String::new();
    let times = if call.flag("every_frame") {
        let start = call.number("start").unwrap_or(0.).max(0.);
        let end = call
            .number("end")
            .filter(|t| *t > start)
            .unwrap_or(start + 1.);
        let first = (start * fps).round();
        let total = ((end * fps).round() - first).max(1.) as usize;
        if total > most {
            rest = format!("Continue at {:.3} s.", (first + most as f64) / fps);
        }
        (0..total.min(most))
            .map(|i| (first + i as f64) / fps)
            .collect::<Vec<_>>()
    } else {
        let moments = call
            .args
            .get("times")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_f64)
            .filter(|v| *v >= 0.)
            .collect::<Vec<_>>();
        if moments.is_empty() || moments.len() > 8 {
            return Err("give 1–8 times or every_frame with start and end".into());
        }
        moments
    };
    let (w, h) = (p.settings.width, p.settings.height);
    let small = times.len() <= 2;
    let grid = call.flag("grid");
    let filter = filters(
        grid,
        call.args.get("zoom"),
        w,
        h,
        if small { 960 } else { 480 },
    )?;
    let columns = match (reference.is_some(), small) {
        (true, true) => 1,
        (false, false) => 4,
        _ => 2,
    };
    let app = call.app.clone();
    let project = call.project.clone();
    let effect = name.to_owned();
    let mut out = blocking(move || {
        let look =
            look::look(&app, &project, &effect, Some(&times), 0, false).map_err(told_of_webgl)?;
        let mut out: Vec<Content> = Vec::new();
        let cache = app.store.cache_dir();
        let first = times.first().copied().unwrap_or_default();
        for part in look.stills.chunks(columns * 4) {
            let scratch = effects::Scratch::new(&cache, "compare-").map_err(|e| e.to_string())?;
            let dir = scratch.path();
            let mut labels = Vec::new();
            for (i, still) in part.iter().enumerate() {
                let kind = if still.mime == "image/jpeg" {
                    "jpg"
                } else {
                    "png"
                };
                std::fs::write(dir.join(format!("ours{i:03}.{kind}")), &still.picture)
                    .map_err(|e| e.to_string())?;
                let mut label = format!("{:.2}s f{:.0}", still.time, still.time * fps);
                if let Some(source) = &reference {
                    let media = &source.media;
                    let t = if media.kind == MediaKind::Image {
                        0.
                    } else {
                        offset + still.time - first
                    };
                    let frame = if t < 0.
                        || (media.kind != MediaKind::Image
                            && media.duration > 0.
                            && t >= media.duration)
                    {
                        label.push_str(" (outside reference)");
                        RgbaImage {
                            width: w,
                            height: h,
                            pixels: vec![0; w as usize * h as usize * 4],
                        }
                    } else {
                        label.push_str(&format!(" (ref {t:.2}s)"));
                        read_reference(&media.path, || source.frames(&[t], w.max(h)))?
                            .into_iter()
                            .next()
                            .ok_or("reference has no picture")?
                    };
                    std::fs::write(
                        dir.join(format!("ref{i:03}.png")),
                        render::encode_png(&frame)?,
                    )
                    .map_err(|e| e.to_string())?;
                }
                labels.push(label);
            }
            let caption = if reference.is_some() {
                "reference left, effect right"
            } else {
                "effect"
            };
            out.extend(image(
                sheet(
                    dir,
                    &filter,
                    reference.is_some(),
                    &labels,
                    columns,
                    part.len().div_ceil(columns),
                )?,
                format!(
                    "{effect} ({caption}), left to right then down: {}",
                    labels.join(", ")
                ),
                "image/jpeg",
            ));
        }
        let mut lines = error_lines(&look.errors);
        lines.extend(ready_line(&look));
        lines.extend(look.problems);
        if !rest.is_empty() {
            lines.push(rest);
        }
        if !lines.is_empty() {
            out.extend(text(lines.join("\n")));
        }
        Ok(out)
    })
    .await?;
    let line = house_line(call, name).await?;
    if !line.is_empty() {
        out.extend(text(line));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dropped_reference_reads_reopen_the_stream_once() {
        let stream = "http://127.0.0.1:8383/api/cloud/preview?key=test";
        let mut attempts = 0;
        let result = read_reference(stream, || {
            attempts += 1;
            if attempts == 1 {
                Err("decoder failed".into())
            } else {
                Ok(23)
            }
        });
        assert_eq!(result, Ok(23));
        for (path, count) in [(stream, 2), ("reference.mp4", 1)] {
            let mut reads = 0;
            let result: Result<(), String> = read_reference(path, || {
                reads += 1;
                Err("decoder failed".into())
            });
            assert!(result.is_err());
            assert_eq!(reads, count);
        }
    }

    #[test]
    fn zoom_bounds_are_checked_before_rounding_and_clipped_to_the_picture() {
        let mut zoom = serde_json::json!({"x":301,"y":200,"width":15.9,"height":32});
        assert!(filters(false, Some(&zoom), 320, 180, 320).is_err());
        zoom["width"] = 32.into();
        assert!(filters(false, Some(&zoom), 320, 180, 320)
            .unwrap()
            .contains("crop=19:16:301:164"));
        assert!(filters(true, None, 0, 180, 320).is_err());
    }

    #[test]
    fn comparison_tiles_use_the_same_pixels_and_grid_on_both_sides() {
        if edit_engine::util::ffmpeg_command()
            .arg("-version")
            .output()
            .is_err()
        {
            return;
        }
        let dir = tempfile::Builder::new()
            .prefix("Sam's reel: [1],two")
            .tempdir()
            .unwrap();
        let pixels = RgbaImage {
            width: 320,
            height: 180,
            pixels: vec![255; 320 * 180 * 4],
        };
        let png = render::encode_png(&pixels).unwrap();
        for name in ["ref000.png", "ours000.png"] {
            std::fs::write(dir.path().join(name), &png).unwrap();
        }
        let zoom = serde_json::json!({"x":80,"y":40,"width":160,"height":90});
        let graph = filters(true, Some(&zoom), 320, 180, 320).unwrap();
        let jpg = sheet(
            dir.path(),
            &graph,
            true,
            &["0.00s f0 (ref 1.00s)".into()],
            1,
            1,
        )
        .unwrap();
        assert_eq!(crate::research::image_dimensions(&jpg), Some((640, 180)));
        // The effect's own stills come as JPEGs.
        std::fs::remove_file(dir.path().join("ours000.png")).unwrap();
        std::fs::write(dir.path().join("ours000.jpg"), &jpg).unwrap();
        let again = sheet(dir.path(), &graph, false, &["0.00s f0".into()], 1, 1).unwrap();
        assert_eq!(crate::research::image_dimensions(&again), Some((320, 180)));
    }
}
