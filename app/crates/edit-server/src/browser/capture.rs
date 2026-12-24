//! An effect's frames drawn and written (frame_capture.ts): each frame sought in its page, shot as a PNG and written
//! whole (`frame-00042.png`, written beside and renamed in, so one cut short by a quit is drawn again). In Bun this ran
//! in a process of its own behind a relay on Chrome's pipe, to keep 20 MB of base64 a frame off the server's one
//! thread; here it's a thread of the blocking pool reading the page's own pipe, so neither is needed. WebKit's helper
//! draws and writes its frames itself (`WebKitPage::frames`).

use std::path::{Path, PathBuf};
use std::time::Instant;

use super::{Page, Waits};

pub fn frame_name(index: u64) -> String {
    format!("frame-{index:05}.png")
}

/// A frame as it landed: its index, its PNG's size, whether any of it is see-through, and how long its seek, shot and
/// write took (ms).
#[derive(Clone, Copy, Debug)]
pub struct Drawn {
    pub index: u64,
    pub bytes: u64,
    pub alpha: bool,
    pub seek_ms: f64,
    pub shot_ms: f64,
    pub write_ms: f64,
}

/// Draws `indexes` of `page` (already loaded, nothing behind it) at `fps` into `dir`, `landed` told of each; stops at
/// `stop` (a cancel) or the first error.
#[allow(
    clippy::too_many_arguments,
    reason = "a frame's whole spec, each said once"
)]
pub fn frames(
    page: &Page,
    indexes: &[u64],
    fps: f64,
    width: u32,
    height: u32,
    dir: &Path,
    waits: Waits,
    stop: &dyn Fn() -> bool,
    mut landed: impl FnMut(Drawn, PathBuf),
) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|error| format!("its frames' folder: {error}"))?;
    let mut last: Option<Drawn> = None;
    for &index in indexes {
        if stop() {
            return Err("cancelled".to_owned());
        }
        let time = index as f64 / fps;
        let began = Instant::now();
        let said = super::sought(page, time, waits)?;
        let sought = Instant::now();
        let ms = |from: Instant, to: Instant| {
            (to.duration_since(from).as_secs_f64() * 10_000.0).round() / 10.0
        };
        let path = dir.join(frame_name(index));
        // It holds still: the picture before it is this one's too (effect_prints.html).
        if let Some(before) =
            last.filter(|_| said.get("same") == Some(&serde_json::Value::Bool(true)))
        {
            let from = dir.join(frame_name(before.index));
            std::fs::hard_link(&from, &path)
                .or_else(|_| std::fs::copy(&from, &path).map(|_| ()))
                .map_err(|error| format!("writing a frame: {error}"))?;
            let drawn = Drawn {
                index,
                seek_ms: ms(began, sought),
                shot_ms: 0.0,
                write_ms: ms(sought, Instant::now()),
                ..before
            };
            last = Some(drawn);
            landed(drawn, path);
            continue;
        }
        let png = page
            .shot(width, height, 1.0, std::time::Duration::from_secs(60))
            .map_err(|_| format!("{} drew nothing at {time:.2} s", page.engine()))?;
        let shot = Instant::now();
        crate::files::write_atomic(&path, &png)
            .map_err(|error| format!("writing a frame: {error}"))?;
        let drawn = Drawn {
            index,
            bytes: png.len() as u64,
            alpha: png_has_alpha(&png),
            seek_ms: ms(began, sought),
            shot_ms: ms(sought, shot),
            write_ms: ms(shot, Instant::now()),
        };
        last = Some(drawn);
        landed(drawn, path);
    }
    Ok(())
}

/// Whether a PNG has any pixel not wholly opaque (a colour type with no alpha has none).
pub fn png_has_alpha(bytes: &[u8]) -> bool {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let Ok(mut reader) = decoder.read_info() else {
        return false;
    };
    let info = reader.info();
    let channels = match info.color_type {
        png::ColorType::Rgba => 4,
        png::ColorType::GrayscaleAlpha => 2,
        _ => return false,
    };
    if info.bit_depth != png::BitDepth::Eight {
        return true;
    }
    let Some(size) = reader.output_buffer_size() else {
        return false;
    };
    let mut pixels = vec![0_u8; size];
    if reader.next_frame(&mut pixels).is_err() {
        return false;
    }
    pixels
        .iter()
        .skip(channels - 1)
        .step_by(channels)
        .any(|alpha| *alpha < 255)
}

/// A PNG's size, read from its header.
pub fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let reader = decoder.read_info().ok()?;
    let info = reader.info();
    Some((info.width, info.height))
}

/// A PNG decoded to straight RGBA, 8 bits a channel.
pub fn png_rgba(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|error| error.to_string())?;
    let size = reader
        .output_buffer_size()
        .ok_or("a picture too big to read")?;
    let mut pixels = vec![0_u8; size];
    let frame = reader
        .next_frame(&mut pixels)
        .map_err(|error| error.to_string())?;
    pixels.truncate(frame.buffer_size());
    let (width, height) = (frame.width, frame.height);
    let rgba = match frame.color_type {
        png::ColorType::Rgba => pixels,
        png::ColorType::Rgb => pixels
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|[r, g, b]| [*r, *g, *b, 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => pixels
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|[grey, alpha]| [*grey, *grey, *grey, *alpha])
            .collect(),
        png::ColorType::Grayscale => pixels
            .iter()
            .flat_map(|grey| [*grey, *grey, *grey, 255])
            .collect(),
        png::ColorType::Indexed => return Err("an indexed picture left unexpanded".to_owned()),
    };
    Ok((width, height, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            if let Ok(mut writer) = encoder.write_header() {
                let _ = writer.write_image_data(pixels);
            }
        }
        out
    }

    #[test]
    fn alpha_is_read_from_the_pixels() {
        let opaque = png(2, 1, &[1, 2, 3, 255, 4, 5, 6, 255]);
        let clear = png(2, 1, &[1, 2, 3, 255, 4, 5, 6, 0]);
        assert!(!png_has_alpha(&opaque));
        assert!(png_has_alpha(&clear));
        assert_eq!(png_size(&clear), Some((2, 1)));
        assert_eq!(frame_name(42), "frame-00042.png");
        let decoded = png_rgba(&clear).map(|(w, h, px)| (w, h, px.len()));
        assert_eq!(decoded, Ok((2, 1, 8)));
    }
}
