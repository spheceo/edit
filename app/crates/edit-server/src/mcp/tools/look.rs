//! The agent's looks (edit_tools.ts): a frame of the edit (`render_frame`), frames of it side by side
//! (`contact_sheet`), and a media file's frames (`look_at_media`: evenly spaced, the moments asked, every frame of a
//! stretch, or each at full size). Each picture is drawn by the engine in this process, ahead of the UI's renders, its
//! coded effects drawn live from their code where their renders aren't of it yet (effects/live.rs), and sent as a JPEG
//! for the model (`encode_for_agent`). A single frame uses the same live path as a sheet. Only an explicit
//! `wait_for_effects` starts and waits for the whole render before drawing.
//!
//! Language and channel marks are applied to a private copy, as in export.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

use edit_core::{Media, MediaKind, Project};
use edit_engine::render::{self, RgbaImage};
use edit_engine::sheet;
use serde_json::Value;

use super::common::{blocking, fixed, floor, live};
use crate::effects::look::MediaFrames;
use crate::mcp::look_wait::{until, Footage, LOOK_WAIT};
use crate::mcp::path_guard::{self, Want};
use crate::mcp::registry::{image, int_of, text, Answer, Content, ToolCall};
use crate::store::Live;
use crate::App;

/// A picture for the model, and its caption.
pub(crate) fn picture(found: &RgbaImage, caption: String) -> Result<Vec<Content>, String> {
    let (data, mime) = render::encode_for_agent(found)?;
    Ok(image(data, caption, mime))
}

/// `frames` of `live` at most `max` px on the long side, coded effects drawn live where their render isn't of their
/// code yet; with what the picture says about them.
pub async fn draw(
    app: &Arc<App>,
    live: &Live,
    frames: Vec<i64>,
    max: u32,
) -> Result<(Vec<RgbaImage>, Option<String>), String> {
    draw_before(app, live, frames, max, Instant::now() + LOOK_WAIT).await
}

async fn draw_before(
    app: &Arc<App>,
    live: &Live,
    frames: Vec<i64>,
    max: u32,
    deadline: Instant,
) -> Result<(Vec<RgbaImage>, Option<String>), String> {
    draw_with(
        app,
        live,
        frames,
        deadline,
        |live, frames, visible| async move { draw_ready(app, &live, frames, max, &visible).await },
    )
    .await
}

/// The media the renderer reads for `frames`: what's on screen, not everything a clip names there. A hidden track's
/// and one under full-frame footage aren't drawn (`evaluate_seen`), so either can be away (Dec 21: an offline clip on a
/// hidden track refused a look at a frame that was all here). A coded effect may be drawn live with what's under it
/// showing, so it covers nothing here.
fn pictured(project: &Project, frames: &[i64]) -> HashSet<String> {
    use edit_core::Layer;
    let coded = |layer: &Layer| {
        matches!(layer, Layer::Video { media, .. }
            if project.media(media).is_some_and(|media| media.effect.is_some()))
    };
    let mut seen = HashSet::new();
    for &frame in frames {
        let scene = edit_core::evaluate(project, frame);
        let top = scene
            .layers
            .iter()
            .rposition(|layer| !coded(layer) && edit_core::covers_frame(project, &scene, layer))
            .unwrap_or(0);
        for layer in scene.layers.iter().skip(top) {
            match layer {
                Layer::Video { media, .. } => {
                    seen.insert(media.clone());
                }
                Layer::Waveform { sources, .. } => {
                    seen.extend(sources.iter().map(|one| one.media.clone()));
                }
                _ => {}
            }
        }
    }
    seen
}

async fn draw_with<T, F>(
    app: &Arc<App>,
    live: &Live,
    frames: Vec<i64>,
    deadline: Instant,
    draw: impl FnOnce(Live, Vec<i64>, HashSet<String>) -> F,
) -> Result<T, String>
where
    F: std::future::Future<Output = Result<T, String>>,
{
    let visible = pictured(&live.project, &frames);
    let mut project = (*live.project).clone();
    let mut footage = Vec::new();
    for media in project
        .media
        .iter_mut()
        .filter(|m| visible.contains(m.id.as_str()) && m.kind != MediaKind::Audio)
    {
        let mut one = Footage::new(media);
        let pending = one.clone();
        until(app, deadline, &[pending], one.ready(app, media)).await?;
        footage.push(one);
    }
    let mut live = live.clone();
    live.project = Arc::new(project);
    until(app, deadline, &footage, draw(live, frames, visible)).await
}

async fn draw_ready(
    app: &Arc<App>,
    live: &Live,
    frames: Vec<i64>,
    max: u32,
    visible: &HashSet<String>,
) -> Result<(Vec<RgbaImage>, Option<String>), String> {
    let renderer = app.frames.renderer()?;
    let Some((projects, shown)) =
        crate::effects::live::projects_for_visible(app, live, &frames, |id| visible.contains(id))
            .await
    else {
        return Ok((
            renderer
                .render_for_agent((*live.project).clone(), frames, max)
                .await?,
            None,
        ));
    };
    let mut images = Vec::with_capacity(frames.len());
    for (frame, project) in frames.iter().zip(projects) {
        let project = project.unwrap_or_else(|| (*live.project).clone());
        images.extend(
            renderer
                .render_for_agent(project, vec![*frame], max)
                .await?,
        );
    }
    Ok((images, crate::effects::live::note(&shown)))
}

pub(crate) fn caption_with(caption: String, said: Option<String>) -> String {
    match said {
        Some(said) => format!("{caption}\n{said}"),
        None => caption,
    }
}

// Only renders visible at the requested moments. A failure, cancellation,
// changed code or the deadline returns control to the live drawing fallback.
async fn wait_effects(call: &ToolCall, project: &Project, frames: &[i64]) -> Result<(), String> {
    use crate::effects::render::{start_renders, Trigger};
    let ids = pictured(project, frames);
    let names: HashSet<_> = project
        .media
        .iter()
        .filter(|media| ids.contains(&media.id))
        .filter_map(|media| media.effect.clone())
        .collect();
    if names.is_empty() {
        return Ok(());
    }
    let app = call.app.clone();
    let id = call.project.clone();
    const REQUESTED_EFFECT_WAIT: Duration = Duration::from_secs(600);
    let deadline = Instant::now() + REQUESTED_EFFECT_WAIT;
    let Ok(pending) = tokio::time::timeout_at(
        deadline,
        blocking(move || {
            Ok(app
                .effects
                .needed_for(&app.store, &id, |name| names.contains(name)))
        }),
    )
    .await
    else {
        return Ok(());
    };
    let pending = pending?;
    for need in pending
        .into_iter()
        .filter(|n| !n.fresh && ids.contains(&n.media.id))
    {
        let Some(effect) = need.current else { continue };
        let app = &call.app;
        let task = async {
            let _ = start_renders(app, &call.project, Some(&need.name), Trigger::Automatic).await;
            while app
                .effects
                .renders
                .running(&call.project, &need.name, &effect.key)
                .is_some_and(|r| !r.cancelled())
            {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        };
        if tokio::time::timeout_at(deadline, task).await.is_err() {
            break;
        }
    }
    Ok(())
}

pub async fn render_frame(call: ToolCall) -> Answer {
    let mut found = live(&call.app, &call.project)?;
    let fps = found.project.fps();
    let frame = call
        .int("frame")
        .or_else(|| call.number("time").map(|time| floor(time * fps)))
        .unwrap_or(0);
    if call.flag("wait_for_effects") == Some(true) {
        wait_effects(&call, &found.project, &[frame]).await?;
        found = live(&call.app, &call.project)?;
    }
    let deadline = Instant::now() + LOOK_WAIT;
    let code = call
        .string("language")
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    if !code.is_empty() && code != crate::in_language::ORIGINAL {
        if !found.project.languages.contains_key(&code) {
            return Err(format!("this edit isn't in {code} yet (translate_edit makes it)").into());
        }
        found.project = Arc::new(crate::in_language::in_language(&found.project, &code));
    }
    let mut mark_note = "";
    if call.flag("watermark") == Some(true) {
        until(&call.app, deadline, &[], async {
            crate::channels::refresh(&call.app).await;
            Ok(())
        })
        .await?;
        let picked = call
            .app
            .channels
            .channel_of(found.project.channel.as_deref())
            .and_then(|c| crate::channel_marks::mark_for(&c))
            .ok_or("this project's channel has no watermark set")?;
        let mark = until(
            &call.app,
            deadline,
            &[],
            crate::exports::resolve_mark(&call.app, &picked),
        )
        .await?;
        let end = found.project.duration().max(frame.saturating_add(1)).max(1);
        let spans = crate::exports::story_spans(&found.project, 0, end);
        mark_note = if spans.iter().any(|(a, b)| *a <= frame && frame < *b) {
            " (with channel watermark)"
        } else {
            " (channel watermark outside Story spans)"
        };
        found.project = Arc::new(crate::channel_marks::with_watermark(
            &found.project,
            0,
            end,
            &mark.logo,
            &spans,
            &mark.look,
        )?);
    }
    let max = call
        .int("max_size")
        .filter(|max| *max >= 0)
        .map_or(960, |max| u32::try_from(max).unwrap_or(960));
    let (images, said) = draw_before(&call.app, &found, vec![frame], max, deadline).await?;
    let first = images.into_iter().next().ok_or("nothing was rendered")?;
    #[allow(clippy::cast_precision_loss)]
    let caption = caption_with(
        format!(
            "frame {frame} ({}s){mark_note}",
            fixed(frame as f64 / fps, 2)
        ),
        said,
    );
    Ok(until(
        &call.app,
        deadline,
        &[],
        blocking(move || picture(&first, caption)),
    )
    .await?)
}

/// The sheet's budget and columns as the tool's arguments ask (edit_tools.ts `sheetSpec`).
pub(crate) fn sheet_args(call: &ToolCall, count: usize) -> (u32, Option<u32>) {
    let fine = call.string("detail") == Some("fine");
    let columns = call
        .int("columns")
        .filter(|columns| *columns >= 0)
        .map(|columns| u32::try_from(columns.clamp(1, 8)).unwrap_or(1));
    (sheet::budget_for(count, fine), columns)
}

/// A dense look's closest frames: two a second (#195: the agent's whole-video check, a sheet every ~2.5 s of small
/// tiles, passed a cut a two-frames-a-second review then found still had creators' pop-ups, watermarks and speakers
/// cropped out of frame).
pub const DENSE_EVERY_S: f64 = 0.5;
/// A dense look's frames in one call (24 s at two a second), in sheets of `DENSE_SHEET` at fine detail.
pub const DENSE_MOST: usize = 48;
pub const DENSE_SHEET: usize = 12;

/// The moments a dense look takes from `start` to `end` (seconds), `every` apart (at least `DENSE_EVERY_S`): at most
/// `DENSE_MOST`, and where the next look carries on when that cut it short.
pub fn dense_times(start: f64, end: f64, every: f64) -> (Vec<f64>, Option<f64>) {
    let every = if every.is_finite() {
        every.max(DENSE_EVERY_S)
    } else {
        DENSE_EVERY_S
    };
    let start = start.max(0.0);
    let end = end.max(start);
    let mut times = Vec::new();
    let mut at = 0_u32;
    loop {
        let time = start + f64::from(at) * every;
        if time > end + 1e-9 {
            return (times, None);
        }
        if times.len() == DENSE_MOST {
            return (times, Some(time));
        }
        times.push(time);
        at += 1;
    }
}

/// `contact_sheet` with `every_s` or `fps`: the stretch at that density, in sheets of fine detail.
async fn dense_sheets(call: &ToolCall, found: &Live, every: f64) -> Answer {
    let fps = found.project.fps();
    #[allow(clippy::cast_precision_loss)]
    let length = found.project.duration() as f64 / fps;
    let start = call.number("start").unwrap_or(0.0).max(0.0);
    let end = call.number("end").unwrap_or(length).min(length.max(start));
    let (times, next) = dense_times(start, end, every);
    let frames: Vec<i64> = times.iter().map(|time| floor(time * fps)).collect();
    let refreshed;
    let found = if call.flag("wait_for_effects") == Some(true) {
        wait_effects(call, &found.project, &frames).await?;
        refreshed = live(&call.app, &call.project)?;
        &refreshed
    } else {
        found
    };
    let deadline = Instant::now() + LOOK_WAIT;
    let settings = &found.project.settings;
    let mut content = Vec::new();
    let mut said_effects = None;
    for (chunk, (frames, times)) in frames
        .chunks(DENSE_SHEET)
        .zip(times.chunks(DENSE_SHEET))
        .enumerate()
    {
        let plan = sheet::plan(
            frames.len(),
            (settings.width, settings.height),
            sheet::budget_for(frames.len(), true),
            None,
            true,
        );
        let side = crate::effects::live::cell_side(
            settings.width,
            settings.height,
            frames.len(),
            sheet::budget_for(frames.len(), true),
        );
        let (images, said) = draw_before(&call.app, found, frames.to_vec(), side, deadline).await?;
        if images.is_empty() {
            return Err("nothing was rendered".into());
        }
        said_effects = said_effects.or(said);
        let first = chunk * DENSE_SHEET + 1;
        let times = times.to_vec();
        let caption = format!(
            "frames {first}–{} ({}s to {}s), left-to-right then down",
            first + times.len() - 1,
            fixed(times.first().copied().unwrap_or(0.0), 2),
            fixed(times.last().copied().unwrap_or(0.0), 2)
        );
        content.extend(
            until(
                &call.app,
                deadline,
                &[],
                blocking(move || {
                    let labels: Vec<String> = (first..first + images.len())
                        .map(|n| n.to_string())
                        .collect();
                    let composed = sheet::compose(&images, &labels, Some(&times), &plan);
                    picture(&composed, caption)
                }),
            )
            .await?,
        );
    }
    let every = every.max(DENSE_EVERY_S);
    let mut words = format!(
        "{} frames, one every {}s, {}s to {}s. Look in each for text or logos the source burned in (a creator's pop-up, watermark, handle, subscribe card), a speaker cut off by the frame, and black or frozen frames.",
        times.len(),
        fixed(every, 2),
        fixed(start, 2),
        fixed(times.last().copied().unwrap_or(start), 2)
    );
    if let Some(next) = next {
        words.push_str(&format!(
            " The stretch goes on: the next look starts at {}s (start: {}).",
            fixed(next, 2),
            fixed(next, 2)
        ));
    }
    if let Some(said) = said_effects {
        words.push('\n');
        words.push_str(&said);
    }
    content.extend(text(words));
    Ok(content)
}

pub async fn contact_sheet(call: ToolCall) -> Answer {
    let found = live(&call.app, &call.project)?;
    let fps = found.project.fps();
    // Dense: every `every_s` seconds (or `fps` frames a second), at most two a second.
    let every = call
        .number("every_s")
        .filter(|every| every.is_finite() && *every > 0.0)
        .or_else(|| {
            call.number("fps")
                .filter(|rate| rate.is_finite() && *rate > 0.0)
                .map(|rate| 1.0 / rate)
        });
    if let Some(every) = every {
        return dense_sheets(&call, &found, every).await;
    }
    let given: Option<Vec<f64>> = call
        .args
        .get("times")
        .and_then(Value::as_array)
        .map(|times| {
            times
                .iter()
                .filter_map(Value::as_f64)
                .filter(|time| time.is_finite() && *time >= 0.0)
                .collect()
        });
    let frames: Vec<i64> = match given {
        Some(given) if !given.is_empty() => {
            if given.len() > 24 {
                return Err("times: at most 24 moments".into());
            }
            given.iter().map(|time| floor(time * fps)).collect()
        }
        _ => {
            let Some(start) = call.number("start") else {
                return Err("start is required (or times, the moments to compare)".into());
            };
            let Some(end) = call.number("end") else {
                return Err("end is required".into());
            };
            let end = end.max(start);
            let count = call
                .int("count")
                .filter(|count| *count >= 0)
                .unwrap_or(12)
                .clamp(1, 24);
            (0..count)
                .map(|index| {
                    #[allow(clippy::cast_precision_loss)]
                    let time = if count == 1 {
                        start
                    } else {
                        start + (end - start) * index as f64 / (count - 1) as f64
                    };
                    floor(time * fps)
                })
                .collect()
        }
    };
    let found = if call.flag("wait_for_effects") == Some(true) {
        wait_effects(&call, &found.project, &frames).await?;
        live(&call.app, &call.project)?
    } else {
        found
    };
    let deadline = Instant::now() + LOOK_WAIT;
    let count = frames.len();
    let (budget, columns) = sheet_args(&call, count);
    let settings = &found.project.settings;
    let plan = sheet::plan(
        count,
        (settings.width, settings.height),
        budget,
        columns,
        true,
    );
    let side =
        crate::effects::live::cell_side(settings.width, settings.height, frames.len(), budget);
    let (images, said) = draw_before(&call.app, &found, frames.clone(), side, deadline).await?;
    if images.is_empty() {
        return Err("nothing was rendered".into());
    }
    #[allow(clippy::cast_precision_loss)]
    let times: Vec<f64> = frames.iter().map(|frame| *frame as f64 / fps).collect();
    let caption = caption_with(
        format!(
            "{count} frames, left-to-right then down: {}",
            times
                .iter()
                .map(|time| format!("{}s", fixed(*time, 2)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        said,
    );
    Ok(until(
        &call.app,
        deadline,
        &[],
        blocking(move || {
            let labels: Vec<String> = (1..=images.len()).map(|n| n.to_string()).collect();
            let composed = sheet::compose(&images, &labels, Some(&times), &plan);
            picture(&composed, caption)
        }),
    )
    .await?)
}

/// A time a quarter into its frame, so a seek never lands on the one before it (edit_tools.ts `floorFrameTime`).
pub fn floor_frame_time(time: f64, fps: f64, duration: f64) -> f64 {
    if fps <= 0.0 || !time.is_finite() {
        return time.max(0.0);
    }
    let clamped = time.max(0.0);
    let most = if duration > 0.0 {
        ((duration * fps - 1e-6).ceil() - 1.0).max(0.0)
    } else {
        f64::INFINITY
    };
    let frame = (clamped * fps + 1e-6).floor().min(most);
    (frame + 0.25) / fps
}

/// Every frame a look shows at most; the rest is the next look's.
pub const EVERY_FRAME_MOST: usize = 120;
const EVERY_FRAME_SHEETS: usize = 10;
pub const FULL_MOST: usize = 8;
const FULL_BUDGET: u32 = 4784;

#[derive(Clone, Copy)]
struct Zoom {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}
impl Zoom {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn of(call: &ToolCall, media: &Media) -> Result<Option<Self>, String> {
        let Some(value) = call.arg("zoom").filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        if media.kind == MediaKind::Audio {
            return Err("nothing to zoom into in audio".into());
        }
        let n = |k: &str| {
            value
                .get(k)
                .and_then(Value::as_f64)
                .map(|v| v.round() as u32)
                .ok_or("zoom requires x, y, width and height in pixels")
        };
        let x = n("x")?.min(media.width.saturating_sub(16));
        let y = n("y")?.min(media.height.saturating_sub(16));
        let w = n("width")?.min(media.width - x);
        let h = n("height")?.min(media.height - y);
        if w < 16 || h < 16 {
            return Err("zoom needs at least 16 by 16 pixels".into());
        }
        Ok(Some(Self { x, y, w, h }))
    }
    fn crop(self, image: RgbaImage) -> Result<RgbaImage, String> {
        if self.x + self.w > image.width || self.y + self.h > image.height {
            return Err("the decoded frame is too small for this zoom".into());
        }
        let mut pixels = Vec::new();
        for y in self.y..self.y + self.h {
            let from = (y as usize * image.width as usize + self.x as usize) * 4;
            pixels.extend_from_slice(
                image
                    .pixels
                    .get(from..from + self.w as usize * 4)
                    .ok_or("incomplete frame")?,
            );
        }
        Ok(RgbaImage {
            width: self.w,
            height: self.h,
            pixels,
        })
    }
}

/// A sheet of `media`'s frames at `times` (seconds of the file), budgeted and laid out as asked (blocking).
fn media_sheet(
    source: &MediaFrames,
    times: &[f64],
    budget: u32,
    columns: Option<u32>,
    zoom: Option<Zoom>,
) -> Result<RgbaImage, String> {
    edit_engine::util::with_below(true, || {
        let media = &source.media;
        let plan = sheet::plan(
            times.len().max(1),
            zoom.map_or((media.width.max(2), media.height.max(2)), |z| (z.w, z.h)),
            budget,
            columns,
            true,
        );
        let side = plan.cell_width.max(plan.cell_height);
        let images = if let Some(z) = zoom {
            let mut cropped = Vec::new();
            for time in times {
                let image = source
                    .frames(&[*time], media.width.max(media.height))?
                    .into_iter()
                    .next()
                    .ok_or("no frame decoded")?;
                cropped.push(render::downscale(&z.crop(image)?, side));
            }
            cropped
        } else {
            source.frames(times, side)?
        };
        let labels: Vec<String> = (1..=images.len()).map(|n| n.to_string()).collect();
        Ok(sheet::compose(&images, &labels, Some(times), &plan))
    })
}

pub async fn look_at_media(call: ToolCall) -> Answer {
    let deadline = Instant::now() + LOOK_WAIT;
    let found = live(&call.app, &call.project)?;
    let (mut media, label) = match call
        .string("path")
        .map(str::trim)
        .filter(|path| !path.is_empty())
    {
        Some(path) => {
            // Edit's own agents only look at what path_guard lets them read, at its real place.
            let file = if call.caller.in_app {
                until(
                    &call.app,
                    deadline,
                    &[Footage::for_path(&crate::files::expand_home(path))],
                    path_guard::allowed(&call.app, &call.project, path, Want::Read),
                )
                .await?
            } else {
                crate::files::expand_home(path)
            };
            let footage = [Footage::for_path(&file)];
            let probed = until(&call.app, deadline, &footage, async {
                if !crate::drives::present(&file)
                    .await
                    .map_err(|why| why.to_string())?
                {
                    return Err(format!("no file at {}", file.display()));
                }
                if crate::drives::drive_of(&file).is_some() {
                    crate::drives::file(&file, |path| std::fs::File::open(path).map(drop))
                        .await
                        .map_err(|why| why.to_string())?;
                }
                let probe_path = file.clone();
                blocking(move || edit_engine::media::probe(&probe_path)).await
            })
            .await?;
            let name = file
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let media = serde_json::from_value::<Media>(serde_json::json!({
                "id": format!("file:{name}"),
                "name": name,
                "path": file.to_string_lossy(),
                "kind": probed.kind,
                "duration": probed.duration,
                "width": probed.width,
                "height": probed.height,
                "fps": probed.fps,
                "has_audio": probed.has_audio,
            }))
            .map_err(|error| error.to_string())?;
            (media, name)
        }
        None => {
            let Some(id) = call.string("media_id") else {
                return Err("media_id or path is required".into());
            };
            let Some(media) = found.project.media(id).cloned() else {
                return Err(format!("no media {id}").into());
            };
            (media, id.to_owned())
        }
    };
    let mut footage = Footage::new(&media);
    let pending = footage.clone();
    until(
        &call.app,
        deadline,
        &[pending],
        footage.ready(&call.app, &mut media),
    )
    .await?;
    let app = Arc::clone(&call.app);
    let answer = until(&app, deadline, &[footage], async move {
        Ok(look_at_ready(&call, media, label).await)
    })
    .await?;
    answer
}

async fn look_at_ready(call: &ToolCall, media: Media, label: String) -> Answer {
    let start = call.number("start").unwrap_or(0.0).max(0.0);
    let long = if media.kind == MediaKind::Image {
        0.0
    } else {
        media.duration
    };
    if long > 0.0 && start >= long {
        return Err(format!(
            "{label} is {} s long: start inside it (its seconds count from this file's own start; an imported range starts at 0, not at its place in the source video)",
            fixed(long, 2)
        )
        .into());
    }
    let end = if long > 0.0 {
        call.number("end").unwrap_or(long).min(long)
    } else {
        call.number("end").unwrap_or(media.duration)
    };
    let count = usize::try_from(
        call.int("count")
            .filter(|count| *count >= 0)
            .unwrap_or(12)
            .clamp(1, 24),
    )
    .unwrap_or(12);
    let zoom = Zoom::of(call, &media)?;
    let source = MediaFrames::new(&call.app, &call.project, media).await;
    let media = &source.media;
    let cache = call.app.store.cache_dir();
    if call.flag("every_frame") == Some(true)
        || call.string("detail") == Some("full")
        || call.args.get("times").is_some_and(Value::is_array)
    {
        return study(call, source, start, end, count).await;
    }
    let (budget, columns) = sheet_args(call, count);
    let fps = if media.kind == MediaKind::Video && media.fps > 0.0 {
        media.fps
    } else {
        0.0
    };
    let span_end = if long > 0.0 {
        start.max(end.min(long))
    } else {
        start.max(end)
    };
    #[allow(clippy::cast_precision_loss)]
    let raw: Vec<f64> = (0..count)
        .map(|index| {
            if count == 1 {
                start
            } else {
                start + (span_end - start) * index as f64 / (count - 1) as f64
            }
        })
        .collect();
    let raw = if call.string("pick") == Some("auto")
        && media.kind == MediaKind::Video
        && !source.draws_from_code()
    {
        let path = media.path.clone();
        let scan_cache = cache.clone();
        let picks = blocking(move || {
            let light = edit_engine::media::light_preview(&scan_cache, Path::new(&path));
            let input = light.as_deref().and_then(Path::to_str).unwrap_or(&path);
            super::frame_picks::scan(input, start, span_end, count)
        })
        .await?;
        if picks.is_empty() {
            raw
        } else {
            picks
        }
    } else {
        raw
    };
    let decode: Vec<f64> = if fps > 0.0 {
        raw.iter()
            .map(|time| floor_frame_time(*time, fps, long))
            .collect()
    } else {
        raw.clone()
    };
    let caption = format!(
        "{label}: {} frames, left-to-right then down, at {}",
        raw.len(),
        raw.iter()
            .map(|time| format!("{}s", fixed(*time, 2)))
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(blocking(move || {
        let composed = media_sheet(&source, &decode, budget, columns, zoom)?;
        picture(&composed, caption)
    })
    .await?)
}

/// A reference studied frame by frame (edit_tools.ts `studyMedia`).
async fn study(call: &ToolCall, source: MediaFrames, start: f64, end: f64, count: usize) -> Answer {
    let media = &source.media;
    let zoom = Zoom::of(call, media)?;
    let full = call.string("detail") == Some("full");
    let every = call.flag("every_frame") == Some(true);
    let most = if full {
        FULL_MOST
    } else if every {
        EVERY_FRAME_MOST
    } else {
        24
    };
    let fps = if media.fps > 0.0 { media.fps } else { 30.0 };
    let mut rest = String::new();
    let times: Vec<f64> = if every {
        if media.kind != MediaKind::Video {
            return Err(
                format!("{} is a still: every_frame is for moving footage", media.id).into(),
            );
        }
        let first = floor(start * fps + 1e-6);
        let last = first.max(floor(end * fps - 1e-6));
        let shown = usize::try_from(last - first + 1).unwrap_or(0).min(most);
        let shown_i = i64::try_from(shown).unwrap_or(0);
        if first + shown_i <= last {
            #[allow(clippy::cast_precision_loss)]
            {
                rest = format!(
                    " Frames {}–{last} are left: look again with start {}.",
                    first + shown_i,
                    fixed((first + shown_i) as f64 / fps, 3)
                );
            }
        }
        #[allow(clippy::cast_precision_loss)]
        (0..shown_i)
            .map(|index| (first + index) as f64 / fps + 0.25 / fps)
            .collect()
    } else if let Some(given) = call.args.get("times").and_then(Value::as_array) {
        let times: Vec<f64> = given
            .iter()
            .filter_map(Value::as_f64)
            .filter(|time| {
                time.is_finite()
                    && *time >= 0.0
                    && (media.duration <= 0.0 || *time < media.duration)
            })
            .collect();
        if times.is_empty() {
            return Err(format!(
                "times: moments (seconds of the file) inside its {} s",
                fixed(media.duration, 2)
            )
            .into());
        }
        if times.len() > most {
            return Err(format!(
                "times: at most {most} moments a look{}",
                if full { " at full size" } else { "" }
            )
            .into());
        }
        times
    } else {
        let shown = count.min(most);
        #[allow(clippy::cast_precision_loss)]
        (0..shown)
            .map(|index| {
                if shown == 1 {
                    start
                } else {
                    start + (end - start) * index as f64 / (shown - 1) as f64
                }
            })
            .collect()
    };
    let frame_of = move |time: f64| floor(time * fps + 1e-6);
    let said = move |time: f64| format!("frame {} ({} s)", frame_of(time), fixed(time, 2));
    let video = media.kind == MediaKind::Video;
    let duration = media.duration;
    let decode_at = move |time: f64| {
        if video {
            floor_frame_time(time, fps, duration)
        } else {
            time
        }
    };
    let mut out: Vec<Content> = Vec::new();
    if full {
        for time in times {
            let source = source.clone();
            let at = decode_at(time);
            let caption = format!("{}: {}, at full size", media.id, said(time));
            out.extend(
                blocking(move || {
                    let composed = media_sheet(&source, &[at], FULL_BUDGET, None, zoom)?;
                    picture(&composed, caption)
                })
                .await?,
            );
        }
    } else {
        let per = if every && times.len().div_ceil(count) > EVERY_FRAME_SHEETS {
            12.max(times.len().div_ceil(EVERY_FRAME_SHEETS))
        } else {
            count
        };
        if per != count {
            rest = format!(
                " {per} frames to a sheet, not {count}, so the look fits in {} sheets.{rest}",
                times.len().div_ceil(per)
            );
        }
        let (budget, columns) = sheet_args(call, per.min(times.len()));
        for part in times.chunks(per) {
            let decoded: Vec<f64> = part.iter().map(|time| decode_at(*time)).collect();
            let first = part.first().copied().unwrap_or(0.0);
            let last = part.last().copied().unwrap_or(first);
            let what = if every {
                format!(
                    "every frame, {}–{} ({}–{} s, {} a second)",
                    frame_of(first),
                    frame_of(last),
                    fixed(first, 2),
                    fixed(last, 2),
                    fixed(fps, 2)
                )
            } else {
                part.iter()
                    .map(|time| said(*time))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let caption = format!("{}: {what}, left-to-right then down", media.id);
            let source = source.clone();
            out.extend(
                blocking(move || {
                    let composed = media_sheet(&source, &decoded, budget, columns, zoom)?;
                    picture(&composed, caption)
                })
                .await?,
            );
        }
    }
    if !rest.is_empty() {
        out.extend(text(rest.trim().to_owned()));
    }
    Ok(out)
}

/// The project of a call as it is now (for tools that only read it).
pub fn project_of(call: &ToolCall) -> Result<Arc<Project>, String> {
    Ok(live(&call.app, &call.project)?.project)
}

/// Whole numbers among `values`.
pub fn ints(values: Option<&Value>) -> Vec<i64> {
    values
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(int_of).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod wait_tests;
