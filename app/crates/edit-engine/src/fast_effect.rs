//! Text and card effects drawn by Edit's own compositor, not a browser. An
//! effect that is only text and solids (a title, a lower third, a caption
//! over the picture, a card) needs none of a web page's freedom: written as a
//! `FastEffect` (JSON), it's drawn on the GPU by edit-render, the same text
//! pipeline every export draws Edit's text clips with (edit-core's
//! `TextStyle`: its box and border, shadow, glow, label, alignment, wrapping
//! and glyph animations), and streamed straight into FFmpeg. No Chrome starts
//! and no PNG is written.
//!
//! What comes out is what an effect's page renders to (effects.ts
//! `encodeArgs`, so the engine, the cloud and the player take it as any
//! render): with see-through parts (no `background`) it's stacked
//! (`Media::stacked_alpha`), the picture with its colour premultiplied above
//! its alpha as grey, in one H.264 twice the height; with a background, plain
//! H.264. Either is BT.709 TV range 4:2:0, a keyframe every half second, no
//! B-frames, at most twice the best export's bitrate (half as much again
//! stacked), on the video hardware's encoder when given one, else libx264 at
//! CRF 17.
//!
//! A frame is drawn over nothing (`Renderer::set_see_through`): what no layer
//! covers is clear, and the composite's alpha is kept exactly, as Chrome
//! keeps what a page leaves unpainted. Frames are read back three at a time
//! (one drawn while the one before is copied and the one before that read)
//! and written to FFmpeg from a thread of their own.
//!
//! Measured (Dec 14, an RTX 4060; the tests here): a 1920×1080 lower third
//! (a boxed, labelled, shadowed name sliding in with a typewriter, a role
//! under it) drawn and read back at 1,300 frames a second, its alpha within
//! 2 steps of what it composites to over black and over white; 30 s of it
//! rendered end to end at 146 (stacked) and 197 (opaque) frames a second on
//! NVENC. Not yet used by effects.ts: see `TODO.md`.

use std::io::Write;
use std::path::Path;
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use edit_core::{Gradient, Layer, Rgba, Scene, TextAnimation, TextPreset, TextStyle, Transform};
use edit_render::{wgpu, Renderer};
use serde::Deserialize;

/// An effect of text and solids, drawn frame by frame.
#[derive(Clone, Debug, Deserialize)]
pub struct FastEffect {
    /// Project pixels (even: 4:2:0).
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    /// Seconds.
    pub duration: f64,
    /// Drawn beneath everything (straight sRGB): the effect is opaque and
    /// plain H.264. None: see-through, stacked.
    #[serde(default)]
    pub background: Option<Rgba>,
    /// Bottom first.
    pub layers: Vec<FastLayer>,
}

/// One thing shown for a stretch of the effect.
#[derive(Clone, Debug, Deserialize)]
pub struct FastLayer {
    /// Seconds it shows from, and until (None: the effect's end).
    #[serde(default)]
    pub from: f64,
    #[serde(default)]
    pub to: Option<f64>,
    /// Seconds it fades in over from `from`, and out over before `to`.
    #[serde(default)]
    pub fade_in: f64,
    #[serde(default)]
    pub fade_out: f64,
    /// Where it slides in from (project pixels from its place), eased out over
    /// `slide_seconds`.
    #[serde(default)]
    pub slide_from: Option<[f32; 2]>,
    #[serde(default = "half_a_second")]
    pub slide_seconds: f64,
    #[serde(default = "whole")]
    pub opacity: f32,
    #[serde(flatten)]
    pub content: FastContent,
}

fn half_a_second() -> f64 {
    0.5
}

fn whole() -> f32 {
    1.0
}

/// What a layer draws.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FastContent {
    /// A title, lower third or caption: a text clip's text, style and
    /// animation (a card is its box: `style.background`).
    Text {
        text: String,
        #[serde(default)]
        style: Box<TextStyle>,
        #[serde(default)]
        transform: Transform,
        #[serde(default)]
        animation: TextAnimation,
    },
    /// The whole frame in a colour, or a gradient of it.
    Solid {
        color: Rgba,
        #[serde(default)]
        gradient: Option<Gradient>,
    },
}

/// The most frames one effect may have (an hour at 60 frames a second).
const MOST_FRAMES: u64 = 3600 * 60;
/// Frames read back at once (`draw`).
const IN_FLIGHT: usize = 3;
/// What ends the wait for a frame back from the GPU (a frame takes about a
/// millisecond; a GPU that hands none back in this long isn't going to).
const READBACK_LIMIT: Duration = Duration::from_secs(10);

impl FastEffect {
    /// `json`, checked.
    pub fn parse(json: &str) -> Result<Self, String> {
        let effect: Self =
            serde_json::from_str(json).map_err(|error| format!("not a fast effect: {error}"))?;
        effect.check()?;
        Ok(effect)
    }

    fn check(&self) -> Result<(), String> {
        let even = |side: u32| (2..=8192).contains(&side) && side.is_multiple_of(2);
        if !even(self.width) || !even(self.height) {
            return Err(format!(
                "a fast effect's size is even and at most 8192 ({}×{})",
                self.width, self.height
            ));
        }
        if !(self.fps.is_finite() && self.fps > 0.0 && self.fps <= 240.0) {
            return Err(format!(
                "a fast effect's rate is up to 240 frames a second ({})",
                self.fps
            ));
        }
        if !(self.duration.is_finite() && self.duration > 0.0) || self.frames() > MOST_FRAMES {
            return Err(format!(
                "a fast effect lasts more than nothing and at most an hour ({} s)",
                self.duration
            ));
        }
        for (index, layer) in self.layers.iter().enumerate() {
            let times = [
                layer.from,
                layer.to.unwrap_or(0.0),
                layer.fade_in,
                layer.fade_out,
                layer.slide_seconds,
            ];
            if times.iter().any(|time| !time.is_finite() || *time < 0.0) {
                return Err(format!(
                    "layer {index}: its times are seconds, none negative"
                ));
            }
            if let FastContent::Text { animation, .. } = &layer.content {
                // Words come at a clip's word times, which an effect has none of.
                if matches!(animation.preset, TextPreset::Words | TextPreset::Word) {
                    return Err(format!("layer {index}: words and word animations need a clip's word times; use typewriter"));
                }
            }
        }
        Ok(())
    }

    /// Frames it has.
    pub fn frames(&self) -> u64 {
        (self.duration * self.fps).round().max(1.0) as u64
    }

    /// Whether it has see-through parts (no background): stacked.
    pub fn stacked(&self) -> bool {
        self.background.is_none()
    }

    /// What's drawn at `frame`.
    pub fn scene_at(&self, frame: u64) -> Scene {
        let now = frame as f64 / self.fps;
        let mut layers = Vec::with_capacity(self.layers.len() + 1);
        if let Some(color) = self.background {
            layers.push(Layer::Solid {
                color,
                opacity: 1.0,
                gradient: None,
            });
        }
        for (index, layer) in self.layers.iter().enumerate() {
            let to = layer.to.unwrap_or(self.duration);
            if now < layer.from || now >= to {
                continue;
            }
            let (since, left) = (now - layer.from, to - now);
            let mut fade = 1.0_f64;
            if layer.fade_in > 0.0 {
                fade = fade.min(since / layer.fade_in);
            }
            if layer.fade_out > 0.0 {
                fade = fade.min(left / layer.fade_out);
            }
            let opacity = layer.opacity * fade.clamp(0.0, 1.0) as f32;
            if opacity <= 0.0 {
                continue;
            }
            match &layer.content {
                FastContent::Text {
                    text,
                    style,
                    transform,
                    animation,
                } => {
                    // Eased out (cubic): fast, then settling into its place.
                    let away = match layer.slide_from {
                        Some(offset) if layer.slide_seconds > 0.0 => {
                            let rest = 1.0 - (since / layer.slide_seconds).clamp(0.0, 1.0);
                            let rest = (rest * rest * rest) as f32;
                            [offset[0] * rest, offset[1] * rest]
                        }
                        _ => [0.0, 0.0],
                    };
                    layers.push(Layer::Text {
                        clip: format!("fast-{index}"),
                        text: if style.uppercase {
                            edit_core::capitals(text)
                        } else {
                            text.clone()
                        },
                        style: (**style).clone(),
                        transform: Transform {
                            x: transform.x + away[0],
                            y: transform.y + away[1],
                            ..*transform
                        },
                        animation: *animation,
                        local_frame: (since * self.fps) as f32,
                        opacity,
                        shown_glyphs: None,
                    });
                }
                FastContent::Solid { color, gradient } => layers.push(Layer::Solid {
                    color: *color,
                    opacity,
                    gradient: *gradient,
                }),
            }
        }
        Scene {
            width: self.width,
            height: self.height,
            layers,
        }
    }
}

/// A buffer of a frame on its way back from the GPU.
struct Flight {
    frame: u64,
    slot: usize,
    submission: wgpu::SubmissionIndex,
    mapped: mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
}

/// Draws every frame of `effect` with `renderer` (its fonts loaded), handing
/// each to `frame` in order as tightly packed RGBA: colour premultiplied and
/// alpha (opaque with a background). Stops at `frame`'s first error.
pub fn draw(
    effect: &FastEffect,
    renderer: &mut Renderer,
    frame: impl FnMut(u64, &[u8]) -> Result<(), String>,
) -> Result<(), String> {
    draw_frames(effect, renderer, 0..effect.frames(), frame)
}

fn draw_frames(
    effect: &FastEffect,
    renderer: &mut Renderer,
    mut frames: impl Iterator<Item = u64>,
    mut frame: impl FnMut(u64, &[u8]) -> Result<(), String>,
) -> Result<(), String> {
    let first = frames.next().ok_or("no frames to draw")?;
    renderer.set_see_through(effect.stacked());
    renderer.render(&effect.scene_at(first));
    let (width, height) = renderer.picture_size();
    let padded = renderer.output_row_bytes() as usize;
    let row = width as usize * 4;
    let buffers: Vec<wgpu::Buffer> = (0..IN_FLIGHT).map(|_| renderer.output_buffer()).collect();
    let mut flights: std::collections::VecDeque<Flight> =
        std::collections::VecDeque::with_capacity(IN_FLIGHT);
    let size = row * height as usize;
    // Rows padded for the copy (a width not a multiple of 64) are packed here.
    let mut pixels = if padded == row {
        Vec::new()
    } else {
        vec![0_u8; size]
    };
    let device = renderer.device().clone();
    let mut land = |flight: Flight, pixels: &mut Vec<u8>| -> Result<(), String> {
        let buffer = buffers.get(flight.slot).ok_or("no readback buffer")?;
        let waited = Instant::now();
        loop {
            match flight.mapped.try_recv() {
                Ok(result) => {
                    result.map_err(|error| format!("GPU readback failed: {error}"))?;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) if waited.elapsed() > READBACK_LIMIT => {
                    return Err(format!(
                        "the GPU handed frame {} back in no {} s",
                        flight.frame,
                        READBACK_LIMIT.as_secs()
                    ));
                }
                Err(mpsc::TryRecvError::Empty) => {
                    let _ = device.poll(wgpu::PollType::Wait {
                        submission_index: Some(flight.submission.clone()),
                        timeout: Some(Duration::from_secs(1)),
                    });
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err("GPU readback was dropped".to_owned())
                }
            }
        }
        let view = buffer
            .slice(..)
            .get_mapped_range()
            .map_err(|error| format!("GPU readback failed: {error}"))?;
        let landed = if padded == row {
            // Tight already: handed on from the mapped memory itself (8 MB a
            // 1080p frame not copied once more).
            frame(
                flight.frame,
                view.get(..size).ok_or("GPU readback came back short")?,
            )
        } else {
            for (into, from) in pixels.chunks_exact_mut(row).zip(view.chunks(padded)) {
                into.copy_from_slice(from.get(..row).ok_or("GPU readback came back short")?);
            }
            frame(flight.frame, pixels.as_slice())
        };
        drop(view);
        buffer.unmap();
        landed
    };
    for index in std::iter::once(first).chain(frames) {
        if index != first {
            renderer.render(&effect.scene_at(index));
        }
        let slot = index as usize % IN_FLIGHT;
        if flights.len() == IN_FLIGHT {
            let oldest = flights.pop_front().ok_or("no frame in flight")?;
            land(oldest, &mut pixels)?;
        }
        let buffer = buffers.get(slot).ok_or("no readback buffer")?;
        let submission = renderer.copy_output_to(buffer);
        let (sent, mapped) = mpsc::channel();
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = sent.send(result);
            });
        flights.push_back(Flight {
            frame: index,
            slot,
            submission,
            mapped,
        });
    }
    while let Some(flight) = flights.pop_front() {
        land(flight, &mut pixels)?;
    }
    Ok(())
}

/// What a render took.
#[derive(Clone, Copy, Debug)]
pub struct Rendered {
    pub frames: u64,
    /// Seconds, start to finish (encoding included).
    pub seconds: f64,
    pub stacked: bool,
}

/// FFmpeg's arguments after its input for `effect`'s video: effects.ts
/// `encodeArgs` for premultiplied frames, word for word. `hardware`: the
/// video hardware's encoder and its options (tools.ts `hardwareH264`), else
/// libx264.
pub fn encode_args(effect: &FastEffect, hardware: Option<&[String]>) -> Vec<String> {
    let (width, height, fps) = (
        f64::from(effect.width),
        f64::from(effect.height),
        effect.fps,
    );
    let cap = (width * height * fps * 0.14 * 2.0).round();
    let rate = if effect.stacked() {
        (cap * 1.5).round()
    } else {
        cap
    };
    let shrink = (4096.0 / (height * 2.0)).min(1.0);
    let even = |value: f64| ((value / 2.0).round() * 2.0).max(2.0) as u32;
    let to_video = "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p";
    let mut args: Vec<String> = Vec::new();
    if effect.stacked() {
        let shrunk = if shrink < 1.0 {
            format!(
                ",scale={}:{}",
                even(width * shrink),
                even(height * 2.0 * shrink)
            )
        } else {
            String::new()
        };
        args.push("-filter_complex".into());
        args.push(format!(
            "[0:v]split[c][m];[c]{to_video}[p];[m]alphaextract,scale=out_range=tv,format=yuv420p[a];[p][a]vstack=inputs=2{shrunk}"
        ));
    } else {
        args.extend(["-vf".into(), to_video.into()]);
    }
    let (rate, twice) = (format!("{rate}"), format!("{}", rate * 2.0));
    match hardware {
        Some(hardware) => {
            args.extend(hardware.iter().cloned());
            args.extend([
                "-b:v".into(),
                rate.clone(),
                "-maxrate".into(),
                rate,
                "-bufsize".into(),
                twice,
            ]);
        }
        None => args.extend(
            [
                "-c:v",
                "libx264",
                "-preset",
                "medium",
                "-crf",
                "17",
                "-maxrate",
                rate.as_str(),
                "-bufsize",
                twice.as_str(),
            ]
            .map(str::to_owned),
        ),
    }
    args.extend([
        "-g".into(),
        format!("{}", (fps / 2.0).round().max(1.0)),
        "-bf".into(),
        "0".into(),
    ]);
    args.extend(
        [
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
        ]
        .map(str::to_owned),
    );
    args
}

/// Stream from `first` until `advance` declines the next frame. Drain in-flight frames
/// and finish the MP4 so a pause leaves an independently playable piece.
pub fn render_to(
    effect: &FastEffect,
    renderer: &mut Renderer,
    out: &Path,
    hardware: Option<&[String]>,
    first: u64,
    mut advance: impl FnMut(u64) -> bool,
) -> Result<Rendered, String> {
    let started = Instant::now();
    let mut command = crate::util::ffmpeg_command();
    command
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-s",
        ])
        .arg(format!("{}x{}", effect.width, effect.height))
        .arg("-framerate")
        .arg(format!("{}", effect.fps))
        .args(["-i", "pipe:0"])
        .args(encode_args(effect, hardware))
        .args(["-an", "-movflags", "+faststart", "-f", "mp4"])
        .arg(out)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("ffmpeg: {error}"))?;
    let mut stdin = child.stdin.take().ok_or("ffmpeg: no input")?;
    let mut stderr = child.stderr.take().ok_or("ffmpeg: no log")?;
    let said = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = std::io::Read::read_to_string(&mut stderr, &mut text);
        text
    });
    // Frames go to FFmpeg from a thread of their own, a few queued, so
    // drawing never waits on a write; their buffers come back to be reused.
    let (send, frames) = mpsc::sync_channel::<Vec<u8>>(IN_FLIGHT);
    let (give_back, returned) = mpsc::channel::<Vec<u8>>();
    let writer = std::thread::spawn(move || -> std::io::Result<()> {
        for pixels in frames {
            stdin.write_all(&pixels)?;
            let _ = give_back.send(pixels);
        }
        stdin.flush()
    });
    let frames = (first..effect.frames()).take_while(|&index| index == first || advance(index));
    let mut written = 0;
    let drawn = draw_frames(effect, renderer, frames, |_, pixels| {
        let mut owned = returned.try_recv().unwrap_or_default();
        owned.clear();
        owned.extend_from_slice(pixels);
        send.send(owned)
            .map_err(|_| "FFmpeg stopped taking frames".to_owned())?;
        written += 1;
        Ok(())
    });
    drop(send);
    let wrote = writer
        .join()
        .map_err(|_| "the frame writer crashed".to_owned())?;
    let status = child.wait().map_err(|error| format!("ffmpeg: {error}"))?;
    let said = said.join().unwrap_or_default();
    let failed = |why: String| {
        let _ = std::fs::remove_file(out);
        Err(why)
    };
    if !status.success() {
        let last = said
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("it stopped")
            .trim()
            .to_owned();
        return failed(format!("ffmpeg: {last}"));
    }
    if let Err(error) = drawn {
        return failed(error);
    }
    if let Err(error) = wrote {
        return failed(format!("writing frames to FFmpeg: {error}"));
    }
    Ok(Rendered {
        frames: written,
        seconds: started.elapsed().as_secs_f64(),
        stacked: effect.stacked(),
    })
}

#[cfg(test)]
mod tests;
