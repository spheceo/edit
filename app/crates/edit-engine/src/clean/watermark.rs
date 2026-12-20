//! A fixed logo needs one fit and one small patch per frame. Feed only that
//! patch through Rust, overlay it at its original coordinates in FFmpeg, and
//! copy the excerpt's sound. Use a single continuous H.264 encode for playback.
//! The optional smaller video is for Astra's overview. Frame checks and the
//! output always come from the full-size excerpt.

use super::{run_with_cancel, stderr_tail, stream_nv12_sampled, Detection, EncoderProfile};
use crate::util::{check_cancel, ffmpeg_command, ffmpeg_said, watched_output, Watched};
use edit_clean::fixed::Brush;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;

/// One short, already isolated excerpt. Measure the native pixels, including coloured marks
/// which disappear at OCR resolution. Never cache a partial scan as the source's full analysis.
pub fn detect(path: &Path, cancel: &AtomicBool) -> Result<Detection, String> {
    let info = crate::media::probe(path)?;
    if !(0.0..=30.2).contains(&info.duration) || info.duration == 0.0 || info.fps <= 0.0 {
        return Err("Give a short video excerpt (up to 30 seconds)".into());
    }
    let (w, h) = (info.width as usize, info.height as usize);
    if w == 0 || h == 0 || !w.is_multiple_of(2) || !h.is_multiple_of(2) || w * h > 4096 * 2160 {
        return Err("Watermark previews need an even-sized picture up to 4K".into());
    }
    let rate = (24.0 / info.duration).min(info.fps);
    run_with_cancel(Some(cancel), || {
        let mut samples = Vec::with_capacity(24);
        stream_nv12_sampled(path, w, h, rate, Some(cancel), |_, frame, _| {
            samples.push(frame);
            samples.len() < 24
        })?;
        let expected = (info.duration * rate).round() as usize;
        if samples.len() < 6 || samples.len() + 1 < expected {
            return Err("Not enough readable frames to locate the watermark".into());
        }
        edit_clean::fixed::fixed_logo(&samples).ok_or_else(|| {
            "Couldn't isolate one fixed corner watermark on a changing background".into()
        })
    })
}

fn codec(cmd: &mut Command, encoder: EncoderProfile) {
    match encoder {
        EncoderProfile::HwNvenc => {
            cmd.args([
                "-c:v",
                "h264_nvenc",
                "-preset",
                "p3",
                "-tune",
                "hq",
                "-rc",
                "vbr",
                "-cq",
                "17",
                "-b:v",
                "0",
                "-profile:v",
                "high",
            ]);
        }
        EncoderProfile::HwVideotoolbox => {
            cmd.args([
                "-c:v",
                "h264_videotoolbox",
                "-q:v",
                "76",
                "-profile:v",
                "high",
            ]);
        }
        EncoderProfile::SwX264 => {
            cmd.args([
                "-c:v",
                "libx264",
                "-preset",
                crate::export::SW_X264_PRESET,
                "-crf",
                "16",
            ]);
        }
    }
    cmd.args(["-pix_fmt", "yuv420p", "-movflags", "+faststart"]);
}

fn encode(
    cancel: &AtomicBool,
    mut work: impl FnMut(EncoderProfile) -> Result<(), String>,
) -> Result<EncoderProfile, String> {
    run_with_cancel(Some(cancel), || {
        check_cancel()?;
        let mut last = String::from("No H.264 encoder is available.");
        for profile in crate::export::encoders_here() {
            check_cancel()?;
            match work(profile) {
                Ok(()) => return Ok(profile),
                Err(msg) => last = msg,
            }
        }
        check_cancel()?;
        Err(last)
    })
}

pub fn excerpt(
    source: &Path,
    output: &Path,
    span: [f64; 2],
    overview: Option<&Path>,
    cancel: &AtomicBool,
) -> Result<EncoderProfile, String> {
    let [start, end] = span;
    if !start.is_finite()
        || start < 0.
        || !(0.0..=30.0 + 1e-8).contains(&(end - start))
        || end <= start
    {
        return Err("Invalid watermark preview range".into());
    }
    let duration = format!("{:.6}", end - start);
    encode(cancel, |profile| {
        let mut cmd = ffmpeg_command();
        cmd.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-y",
            "-ss",
            &format!("{start:.6}"),
            "-t",
            &duration,
            "-i",
        ])
        .arg(source)
        .args([
            "-t",
            &duration,
            "-map",
            "0:v:0",
            "-map",
            "0:a:0?",
            "-vf",
            "pad=ceil(iw/2)*2:ceil(ih/2)*2",
            "-fps_mode",
            "cfr",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
        ]);
        codec(&mut cmd, profile);
        cmd.arg(output);
        if let Some(overview) = overview {
            cmd.args([
                "-t",
                &duration,
                "-map",
                "0:v:0",
                "-map",
                "0:a:0?",
                "-vf",
                "scale=960:540:force_original_aspect_ratio=decrease:force_divisible_by=2",
                "-fps_mode",
                "cfr",
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-crf",
                "23",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-b:a",
                "128k",
                "-movflags",
                "+faststart",
            ])
            .arg(overview);
        }
        let out = watched_output(cmd.stdin(Stdio::null()))?;
        if !out.status.success() {
            return Err(ffmpeg_said(&String::from_utf8_lossy(&out.stderr))
                .unwrap_or_else(|| "Couldn't prepare the watermark excerpt".into()));
        }
        let info = crate::media::probe(output)?;
        if info.fps <= 0. || (info.duration - (end - start)).abs() > (1. / info.fps).max(0.08) {
            return Err("The prepared excerpt does not cover the requested interval".into());
        }
        Ok(())
    })
}

pub(super) fn picture(path: &Path) -> Result<crate::probe::Stream, String> {
    crate::probe::info(path)?
        .streams
        .into_iter()
        .find(|s| s.kind == crate::probe::Kind::Video && !s.attached_pic)
        .ok_or_else(|| "No video in watermark excerpt".into())
}

pub fn render(
    input: &Path,
    output: &Path,
    mark: &Detection,
    cancel: &AtomicBool,
) -> Result<EncoderProfile, String> {
    let info = picture(input)?;
    let rate = info.avg_frame_rate;
    if rate.value().is_none()
        || info.width.map(|n| n as usize) != Some(mark.frame.0)
        || info.height.map(|n| n as usize) != Some(mark.frame.1)
    {
        return Err("Watermark does not match this excerpt".into());
    }
    let mut brush = Brush::new(mark).ok_or("The watermark needs clear pixels on each side")?;
    let crop = brush.crop();
    let mut buf = vec![0; crop.2 * crop.3 * 3 / 2];
    render_pipe(
        input,
        output,
        &info,
        Some(crop),
        cancel,
        |mut frames, mut pipe| {
            let mut written = 0;
            while frames.read_exact(&mut buf).is_ok() {
                check_cancel()?;
                brush.apply(&mut buf)?;
                pipe.write_all(&buf).map_err(|e| e.to_string())?;
                written += 1;
            }
            Ok(written)
        },
    )
}

pub(super) fn render_pipe(
    input: &Path,
    output: &Path,
    info: &crate::probe::Stream,
    crop: Option<(usize, usize, usize, usize)>,
    cancel: &AtomicBool,
    mut process: impl FnMut(std::process::ChildStdout, std::process::ChildStdin) -> Result<i64, String>,
) -> Result<EncoderProfile, String> {
    let (x, y, w, h) = crop.unwrap_or((
        0,
        0,
        info.width.unwrap_or_default() as usize,
        info.height.unwrap_or_default() as usize,
    ));
    let rate = info.avg_frame_rate;
    let rate = format!("{}/{}", rate.num, rate.den);
    // The pipe drops the source colour tags. Without them FFmpeg converts the
    // entire crop from a different matrix and a rectangle shows even where
    // the repair left every pixel alone.
    let mut tags = super::raw_frame_tags(info);
    if let Some(range @ ("pc" | "tv")) = info.color_range.as_deref() {
        if !tags.is_empty() {
            tags.push(',');
        }
        tags.push_str(&format!("setparams=range={range}"));
    }
    let patch = if tags.is_empty() {
        String::new()
    } else {
        format!("[1:v:0]{tags}[patch];")
    };
    let pad = if tags.is_empty() {
        "[1:v:0]"
    } else {
        "[patch]"
    };
    let overlay = if crop.is_some() {
        format!("{patch}[0:v:0]{pad}overlay={x}:{y}:shortest=1:repeatlast=0[v]")
    } else {
        // Multiple disjoint bands. Send one complete frame and only read
        // sound from the original input, avoiding a second video decode.
        format!("{patch}{pad}null[v]")
    };
    encode(cancel, |profile| {
        let mut dec = ffmpeg_command();
        dec.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
            .arg(input)
            .args([
                "-map",
                "0:v:0",
                "-vf",
                &format!("crop={w}:{h}:{x}:{y}"),
                "-fps_mode",
                "passthrough",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "nv12",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut enc = ffmpeg_command();
        enc.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i"])
            .arg(input)
            .args([
                "-f",
                "rawvideo",
                "-pix_fmt",
                "nv12",
                "-s",
                &format!("{w}x{h}"),
                "-r",
                &rate,
                "-i",
                "pipe:0",
                "-filter_complex",
                &overlay,
                "-map",
                "[v]",
                "-map",
                "0:a:0?",
                "-c:a",
                "copy",
            ]);
        codec(&mut enc, profile);
        enc.arg(output)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut decoder = Watched::new(dec.spawn().map_err(|e| e.to_string())?);
        let mut encoder = Watched::new(enc.spawn().map_err(|e| e.to_string())?);
        let frames = decoder
            .child
            .stdout
            .take()
            .ok_or("Missing preview decoder")?;
        let pipe = encoder
            .child
            .stdin
            .take()
            .ok_or("Missing preview encoder")?;
        let dec_err = stderr_tail(decoder.child.stderr.take());
        let enc_err = stderr_tail(encoder.child.stderr.take());
        let written = process(frames, pipe)?;
        let decoded = decoder.wait().map_err(|e| e.to_string())?;
        let encoded = encoder.wait().map_err(|e| e.to_string())?;
        check_cancel()?;
        if !decoded.success() || !encoded.success() {
            let error = format!(
                "{}\n{}",
                dec_err.join().unwrap_or_default(),
                enc_err.join().unwrap_or_default()
            );
            return Err(ffmpeg_said(&error)
                .unwrap_or_else(|| "The watermark preview could not be encoded".into()));
        }
        if written == 0
            || info.nb_frames.is_some_and(|n| n != written)
            || picture(output)?.nb_frames != Some(written)
        {
            return Err("The repaired copy did not preserve every frame".into());
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // An animated coloured wall and one white L leave a known answer. Include a
    // fractional frame rate and sound to exercise the overlay clock as well.
    #[test]
    fn repair_keeps_every_frame_and_copies_the_sound() {
        let folder =
            std::env::temp_dir().join(format!("edit-fixed-preview-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let (source, before, after, overview) = (
            folder.join("in.mp4"),
            folder.join("before.mp4"),
            folder.join("after.mp4"),
            folder.join("overview.mp4"),
        );
        let ok=ffmpeg_command().args(["-v","error","-nostdin","-y","-f","lavfi","-i",
            "color=black:size=320x192:rate=30000/1001:duration=2,geq=lum='65+40*sin(0.3*N)':cb=86:cr=190,drawbox=12:144:32:4:white:fill,drawbox=12:144:4:32:white:fill",
            "-f","lavfi","-i","sine=frequency=440:duration=2","-c:v","libx264","-colorspace","bt709","-color_trc","bt709","-color_primaries","bt709","-c:a","aac"]).arg(&source).status().unwrap();
        assert!(ok.success());
        let cancelled = AtomicBool::new(true);
        assert!(excerpt(&source, &before, [0., 1.], None, &cancelled).is_err());
        assert!(!before.exists());
        let flag = AtomicBool::new(false);
        excerpt(&source, &before, [0.2, 1.7], Some(&overview), &flag).unwrap();
        assert!(overview.exists());
        let d = detect(&before, &flag).unwrap();
        assert!(d.pixels.contains(&(145 * 320 + 14)));
        render(&before, &after, &d, &flag).unwrap();
        let a = picture(&before).unwrap();
        let b = picture(&after).unwrap();
        assert_eq!(a.nb_frames, Some(45));
        assert_eq!(a.nb_frames, b.nb_frames);
        assert_eq!(a.avg_frame_rate, b.avg_frame_rate);
        let audio = |path: &Path| {
            let out = ffmpeg_command()
                .args(["-v", "error", "-nostdin", "-i"])
                .arg(path)
                .args(["-map", "0:a:0", "-c", "copy", "-f", "adts", "pipe:1"])
                .output()
                .unwrap();
            assert!(out.status.success() && !out.stdout.is_empty());
            out.stdout
        };
        assert_eq!(audio(&before), audio(&after));
        // The patch and its surroundings have the same colour. A missing
        // matrix on the raw input causes a several-level shift here.
        let frames = super::super::decode_nv12_sampled(&after, 320, 192, 2., None).unwrap();
        assert!(!frames.is_empty());
        for f in frames {
            let inside = f.y[160 * 320 + 30];
            let outside = f.y[160 * 320 + 66];
            assert!(
                inside.abs_diff(outside) < 4,
                "inside {inside}, outside {outside}"
            );
        }
        assert!(detect(&after, &flag).is_err());
        // The overlay pass streams full frames to independent workers. The
        // ordering and time base must match the fixed-crop path, even for a
        // short source without an independent keyframe set.
        let overlays = folder.join("overlays.mp4");
        let plan =
            super::super::overlays::fit(&source, &before, &Default::default(), &flag).unwrap();
        super::super::overlays::render(&before, &overlays, &plan, &flag).unwrap();
        let result = picture(&overlays).unwrap();
        assert_eq!(result.nb_frames, a.nb_frames);
        assert_eq!(result.avg_frame_rate, a.avg_frame_rate);
        assert_eq!(audio(&overlays), audio(&before));
        let sample =
            |path: &Path| super::super::decode_nv12_sampled(path, 320, 192, 6., None).unwrap();
        let (raw, cleaned) = (sample(&before), sample(&overlays));
        assert_eq!(raw.len(), cleaned.len());
        for (raw, cleaned) in raw.iter().zip(&cleaned) {
            assert!(raw.y[1000].abs_diff(cleaned.y[1000]) <= 3);
        }
        assert!(
            super::super::overlays::fit(&source, &before, &Default::default(), &cancelled).is_err()
        );
        std::fs::remove_dir_all(folder).unwrap();
    }
}
