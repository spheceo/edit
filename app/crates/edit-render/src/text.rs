//! CPU text rasterization shared by preview and export so glyphs land on
//! identical pixels in both.

use std::collections::HashMap;
use std::sync::Arc;

use edit_core::{glyph_reveal, Rgba, TextAnimation};
use fontdue::{Font, FontSettings, Metrics};

#[derive(Clone)]
struct Face {
    family: String,
    weight: u16,
    font: Font,
}

#[derive(Default)]
pub struct FontBook {
    faces: Arc<Vec<Face>>,
}

impl FontBook {
    pub fn add(&mut self, family: &str, weight: u16, bytes: &[u8]) -> Result<(), String> {
        let font = Font::from_bytes(bytes, FontSettings::default()).map_err(str::to_owned)?;
        let faces = Arc::make_mut(&mut self.faces);
        faces.retain(|face| !(face.family == family && face.weight == weight));
        faces.push(Face {
            family: family.to_owned(),
            weight,
            font,
        });
        Ok(())
    }

    /// Native preview, exports and layout checks share the parsed faces while
    /// in use. There is no strong reference in the cache after the last book
    /// drops. Adding a custom face only changes the book it was added to.
    #[cfg(feature = "bundled-fonts")]
    pub fn reset_to_bundled(&mut self) -> Result<(), String> {
        use std::sync::{Mutex, Weak};
        static CACHE: Mutex<Weak<Vec<Face>>> = Mutex::new(Weak::new());
        let mut cache = CACHE.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(faces) = cache.upgrade() {
            self.faces = faces;
            return Ok(());
        }
        *self = Self::default();
        // Keep usable faces for best-effort layout checks even if one failed.
        let mut result = Ok(());
        for &(family, weight, file) in BUNDLED_FONTS {
            if let Some(bytes) = bundled_font_bytes(file) {
                result = result.and(self.add(family, weight, bytes));
            }
        }
        if result.is_ok() {
            *cache = Arc::downgrade(&self.faces);
        }
        result
    }

    pub fn is_empty(&self) -> bool {
        self.faces.is_empty()
    }

    /// The face that draws `ch`: `primary` when it has it, else the fallback
    /// family's (Japanese: no face of ours has a kanji, and 栗山龍 came out
    /// as blank boxes in a run of Nov 9), else any face that has it.
    fn face_for(&self, primary: usize, ch: char) -> usize {
        let has = |index: usize| {
            self.faces
                .get(index)
                .is_some_and(|face| face.font.lookup_glyph_index(ch) != 0)
        };
        if ch.is_whitespace() || ch.is_control() || has(primary) {
            return primary;
        }
        let weight = self.faces.get(primary).map_or(400, |face| face.weight);
        let distance = |face: &Face| (i32::from(face.weight) - i32::from(weight)).abs();
        let fallback = self
            .faces
            .iter()
            .enumerate()
            .filter(|(index, face)| {
                face.family.eq_ignore_ascii_case(FALLBACK_FAMILY) && has(*index)
            })
            .min_by_key(|(_, face)| distance(face))
            .map(|(index, _)| index);
        fallback
            .or_else(|| (0..self.faces.len()).find(|index| has(*index)))
            .unwrap_or(primary)
    }

    fn font(&self, index: usize) -> Option<&Font> {
        self.faces.get(index).map(|face| &face.font)
    }

    /// How far `ch` moves the pen after `previous` (its kerning only between
    /// letters of the same face), and the face drawing it.
    fn step(
        &self,
        primary: usize,
        previous: Option<(char, usize)>,
        ch: char,
        px: f32,
    ) -> (f32, usize) {
        let face = self.face_for(primary, ch);
        let Some(font) = self.font(face) else {
            return (0.0, face);
        };
        let kern = previous
            .filter(|(_, before)| *before == face)
            .and_then(|(prev, _)| font.horizontal_kern(prev, ch, px))
            .unwrap_or(0.0);
        (kern + font.metrics(ch, px).advance_width, face)
    }

    /// Closest weight in the requested family, else the closest weight overall.
    fn pick(&self, family: &str, weight: u16) -> Option<usize> {
        let distance = |face: &Face| (i32::from(face.weight) - i32::from(weight)).abs();
        let in_family = self
            .faces
            .iter()
            .enumerate()
            .filter(|(_, face)| face.family.eq_ignore_ascii_case(family))
            .min_by_key(|(_, face)| distance(face));
        in_family
            .or_else(|| {
                self.faces
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, face)| distance(face))
            })
            .map(|(index, _)| index)
    }
}

/// Fonts used by Edit. Geist, Montserrat, Reenie Beanie, VT323 (VHS
/// lettering), Tinos (a serif) and Arimo (a sans, static weights cut from the
/// variable font) and Gabarito (Bold cut from the variable font: the in-video
/// subtitle look) are SIL OFL 1.1.
/// Drawn from where a text's own face has no glyph: Noto Sans JP (SIL OFL
/// 1.1), Bold, kept to kana, full-width forms and the JIS X 0208 kanji.
pub const FALLBACK_FAMILY: &str = "Noto Sans JP";

/// One catalogue for the native font bytes, the renderer's fallback order
/// and effect pages' named subset. The browser downloads its faces separately.
macro_rules! fonts {
    ($( $name:ident => ($family:literal, $weight:literal, $file:literal) ),+ $(,)?) => {
        pub mod faces {
            $(pub const $name: (&str, u16, &str) = ($family, $weight, $file);)+
        }
        pub const BUNDLED_FONTS: &[(&str, u16, &str)] = &[$(faces::$name),+];

        #[cfg(feature = "bundled-fonts")]
        pub fn bundled_font_bytes(file: &str) -> Option<&'static [u8]> {
            match file {
                $($file => Some(include_bytes!(concat!("../fonts/", $file))),)+
                _ => None,
            }
        }
    };
}

fonts! {
    MONTSERRAT_600 => ("Montserrat", 600, "Montserrat-SemiBold.ttf"),
    GEIST_400 => ("Geist", 400, "Geist-Regular.ttf"),
    GEIST_500 => ("Geist", 500, "Geist-Medium.ttf"),
    GEIST_600 => ("Geist", 600, "Geist-SemiBold.ttf"),
    GEIST_700 => ("Geist", 700, "Geist-Bold.ttf"),
    GEIST_900 => ("Geist", 900, "Geist-Black.ttf"),
    REENIE_BEANIE_400 => ("Reenie Beanie", 400, "ReenieBeanie.ttf"),
    GEIST_MONO_500 => ("Geist Mono", 500, "GeistMono-Medium.ttf"),
    GEIST_MONO_600 => ("Geist Mono", 600, "GeistMono-SemiBold.ttf"),
    VT323_400 => ("VT323", 400, "VT323-Regular.ttf"),
    TINOS_400 => ("Tinos", 400, "Tinos-Regular.ttf"),
    TINOS_700 => ("Tinos", 700, "Tinos-Bold.ttf"),
    ARIMO_400 => ("Arimo", 400, "Arimo-Regular.ttf"),
    ARIMO_700 => ("Arimo", 700, "Arimo-Bold.ttf"),
    GABARITO_700 => ("Gabarito", 700, "Gabarito-Bold.ttf"),
    NOTO_SANS_JP_700 => ("Noto Sans JP", 700, "NotoSansJP-Bold.ttf"),
}

/// What to draw: style values already scaled to output pixels.
pub struct TextSpec<'a> {
    pub text: &'a str,
    /// How lines line up with each other within the block.
    pub align: edit_core::TextAlign,
    pub family: &'a str,
    pub weight: u16,
    pub px: f32,
    pub color: Rgba,
    pub tracking: f32,
    pub line_height: f32,
    pub animation: &'a TextAnimation,
    pub local_frame: f32,
    /// Draw only this many glyphs (not counting whitespace); the rest keep
    /// their place. `None`: all.
    pub shown_glyphs: Option<usize>,
    /// Transparent border so glows and animated glyphs never clip.
    pub pad: f32,
    /// Wrap at this width (output pixels); `None` breaks only at newlines.
    pub max_width: Option<f32>,
    /// A small line above the text in its own colour (who's speaking).
    pub label: Option<LabelSpec<'a>>,
}

pub struct LabelSpec<'a> {
    pub text: &'a str,
    pub px: f32,
    pub color: Rgba,
    /// Space between the text's line box and the label's (output pixels).
    pub above: f32,
}

/// Premultiplied RGBA8.
pub struct TextImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    /// The laid-out lines' box (widest line × line height × lines), centred in the image.
    pub block: [f32; 2],
    /// The box around the glyphs drawn (all of them unless `shown_glyphs`): its
    /// centre's offset from the image's, and its size. A background grows with it.
    pub shown_box: [f32; 4],
    /// The label's line box (width, height) and how far its centre sits above the image's.
    pub label: Option<[f32; 3]>,
}

#[derive(Default)]
pub struct GlyphCache {
    glyphs: HashMap<(usize, char, u32), (Metrics, Vec<u8>)>,
}

impl GlyphCache {
    fn glyph(&mut self, font: &Font, face: usize, ch: char, px: f32) -> &(Metrics, Vec<u8>) {
        let key = (face, ch, (px * 4.0).round() as u32);
        if self.glyphs.len() > 4096 {
            self.glyphs.clear();
        }
        self.glyphs
            .entry(key)
            .or_insert_with(|| font.rasterize(ch, key.2 as f32 / 4.0))
    }
}

struct Placed {
    ch: char,
    x: f32,
    baseline: f32,
    index: usize,
}

pub const MAX_TEXT_DIMENSION: u32 = 8192;

/// Wraps `text` as `rasterize` lays it out (greedy, by words; an overlong word
/// breaks by letters; newlines always break): its lines, measured with the
/// font's advances and kerning at `px` with `tracking` between letters.
fn wrap(
    book: &FontBook,
    face: usize,
    px: f32,
    tracking: f32,
    max_width: Option<f32>,
    text: &str,
) -> Vec<String> {
    let advance = |text: &str| -> f32 { measured(book, face, text, px, tracking) };
    let mut wrapped: Vec<String> = Vec::new();
    for paragraph in text.split('\n') {
        let Some(max) = max_width.filter(|max| *max > px) else {
            wrapped.push(paragraph.to_owned());
            continue;
        };
        let mut line = String::new();
        for word in paragraph.split(' ') {
            let candidate = if line.is_empty() {
                word.to_owned()
            } else {
                format!("{line} {word}")
            };
            if advance(&candidate) <= max || line.is_empty() && advance(word) <= max {
                line = candidate;
                continue;
            }
            if !line.is_empty() {
                wrapped.push(std::mem::take(&mut line));
            }
            if advance(word) <= max {
                line = word.to_owned();
            } else {
                for ch in word.chars() {
                    let next = format!("{line}{ch}");
                    if advance(&next) > max && !line.is_empty() {
                        wrapped.push(std::mem::take(&mut line));
                        line.push(ch);
                    } else {
                        line = next;
                    }
                }
            }
        }
        wrapped.push(line);
    }
    wrapped
}

/// The lines `text` takes in `family` at `weight`, `px` and `tracking`, wrapped
/// at `max_width` (all in the same pixels), exactly as `rasterize` draws them;
/// None when the book has no font. What the subtitles' one-line rule measures.
pub fn wrap_lines(
    book: &FontBook,
    family: &str,
    weight: u16,
    px: f32,
    tracking: f32,
    max_width: Option<f32>,
    text: &str,
) -> Option<Vec<String>> {
    let face = book.pick(family, weight)?;
    Some(wrap(
        book,
        face,
        px.clamp(1.0, 2000.0),
        tracking,
        max_width,
        text,
    ))
}

/// A line's width: each letter from the face that has it, `tracking` between.
fn measured(book: &FontBook, face: usize, text: &str, px: f32, tracking: f32) -> f32 {
    let mut pen = 0.0_f32;
    let mut previous: Option<(char, usize)> = None;
    for ch in text.chars() {
        let (step, own) = book.step(face, previous, ch, px);
        pen += step + tracking;
        previous = Some((ch, own));
    }
    if previous.is_some() {
        pen - tracking
    } else {
        0.0
    }
}

pub fn rasterize(book: &FontBook, cache: &mut GlyphCache, spec: &TextSpec) -> Option<TextImage> {
    let face = book.pick(spec.family, spec.weight)?;
    let font = &book.faces.get(face)?.font;
    let px = spec.px.clamp(1.0, 2000.0);
    let line_metrics = font.horizontal_line_metrics(px)?;
    let line_advance = px * spec.line_height.max(0.1);

    let measure = |text: &str, px: f32| -> f32 { measured(book, face, text, px, spec.tracking) };
    // Wrap to the width (greedy, by words; an overlong word breaks by letters).
    let wrapped = wrap(book, face, px, spec.tracking, spec.max_width, spec.text);

    // Lay out each line, then centre lines on the widest.
    let mut lines: Vec<(Vec<(char, f32)>, f32)> = Vec::new();
    for line in wrapped.iter().map(String::as_str) {
        let mut pen = 0.0_f32;
        let mut glyphs = Vec::new();
        let mut previous: Option<(char, usize)> = None;
        for ch in line.chars() {
            let (step, own) = book.step(face, previous, ch, px);
            // The kerning moves this letter; its own advance moves the next.
            let kern = previous
                .filter(|(_, before)| *before == own)
                .and_then(|(prev, _)| book.font(own)?.horizontal_kern(prev, ch, px))
                .unwrap_or(0.0);
            glyphs.push((ch, pen + kern));
            pen += step + spec.tracking;
            previous = Some((ch, own));
        }
        let width = if glyphs.is_empty() {
            0.0
        } else {
            pen - spec.tracking
        };
        lines.push((glyphs, width.max(0.0)));
    }
    let block_width = lines.iter().map(|(_, width)| *width).fold(0.0, f32::max);
    let text_height =
        line_metrics.ascent - line_metrics.descent + line_advance * (lines.len() as f32 - 1.0);
    let pad = spec.pad.max(0.0).ceil();
    // The label sits centred above the lines; the image grows evenly so the lines stay centred.
    let label = spec
        .label
        .as_ref()
        .filter(|label| !label.text.trim().is_empty())
        .and_then(|label| {
            let px = label.px.clamp(1.0, 2000.0);
            let metrics = font.horizontal_line_metrics(px)?;
            let line = px * spec.line_height.max(0.1);
            let offset = line_advance * lines.len() as f32 / 2.0 + label.above + line / 2.0;
            Some((label, px, metrics, measure(label.text, px), line, offset))
        });
    let content_width = label
        .as_ref()
        .map_or(block_width, |label| block_width.max(label.3));
    let half_height = label.as_ref().map_or(text_height / 2.0, |label| {
        (text_height / 2.0).max(label.5 + label.4 / 2.0)
    });
    let width = ((content_width + 2.0 * pad).ceil() as u32).clamp(1, MAX_TEXT_DIMENSION);
    let height = ((half_height * 2.0 + 2.0 * pad).ceil() as u32).clamp(1, MAX_TEXT_DIMENSION);
    // The lines centred exactly in the whole-pixel image, which is drawn by
    // its centre: left at `pad`, the rounding up put the text up to half a
    // pixel off, by another amount every frame its size changed, so text under
    // a moving camera shimmered against its window (a Notepad's lines "moving
    // around", Oct 30–31).
    let inset_x = (width as f32 - (content_width + 2.0 * pad)) / 2.0;
    let inset_y = (height as f32 - (half_height * 2.0 + 2.0 * pad)) / 2.0;
    let top = pad + inset_y + half_height - text_height / 2.0;

    let mut placed = Vec::new();
    let mut index = 0;
    for (row, (glyphs, line_width)) in lines.iter().enumerate() {
        let left = pad + inset_x + line_offset(spec.align, content_width, *line_width);
        let baseline = top + line_metrics.ascent + line_advance * row as f32;
        for &(ch, x) in glyphs {
            placed.push(Placed {
                ch,
                x: left + x,
                baseline,
                index,
            });
            if !ch.is_whitespace() {
                index += 1;
            }
        }
    }

    let mut pixels = vec![0_u8; width as usize * height as usize * 4];
    let [r, g, b, a] = spec.color.0;
    let shown = spec.shown_glyphs.unwrap_or(usize::MAX);
    for glyph in placed
        .iter()
        .filter(|glyph| !glyph.ch.is_whitespace() && glyph.index < shown)
    {
        let (alpha, rise, scale) = glyph_reveal(spec.animation, spec.local_frame, glyph.index, px);
        let alpha = alpha * a;
        if alpha <= 0.0 || scale <= 0.0 {
            continue;
        }
        let own = book.face_for(face, glyph.ch);
        let Some(own_font) = book.font(own) else {
            continue;
        };
        let (metrics, bitmap) = cache.glyph(own_font, own, glyph.ch, px);
        if metrics.width == 0 || metrics.height == 0 {
            continue;
        }
        let left = glyph.x + metrics.xmin as f32;
        let top = glyph.baseline - metrics.ymin as f32 - metrics.height as f32 + rise;
        blit(
            &mut pixels,
            width,
            height,
            bitmap,
            metrics.width,
            metrics.height,
            left,
            top,
            scale,
            [r, g, b],
            alpha,
        );
    }
    let tracking = spec.tracking;
    if let Some((label_spec, px, metrics, label_width, _, offset)) = &label {
        let centre = pad + inset_y + half_height - offset;
        let baseline = centre + (metrics.ascent + metrics.descent) / 2.0;
        let mut pen = pad + inset_x + (content_width - label_width) / 2.0;
        let mut previous: Option<(char, usize)> = None;
        let [r, g, b, a] = label_spec.color.0;
        for ch in label_spec.text.chars() {
            let own = book.face_for(face, ch);
            if let Some((prev, _)) = previous.filter(|(_, before)| *before == own) {
                pen += book
                    .font(own)
                    .and_then(|f| f.horizontal_kern(prev, ch, *px))
                    .unwrap_or(0.0);
            }
            let Some(own_font) = book.font(own) else {
                continue;
            };
            let (glyph, bitmap) = cache.glyph(own_font, own, ch, *px);
            let advance = glyph.advance_width;
            if !ch.is_whitespace() && glyph.width > 0 && glyph.height > 0 {
                let left = pen + glyph.xmin as f32;
                let top = baseline - glyph.ymin as f32 - glyph.height as f32;
                blit(
                    &mut pixels,
                    width,
                    height,
                    bitmap,
                    glyph.width,
                    glyph.height,
                    left,
                    top,
                    1.0,
                    [r, g, b],
                    a,
                );
            }
            pen += advance + tracking;
            previous = Some((ch, own));
        }
    }
    let block = [block_width, line_advance * lines.len() as f32];
    // A box grows with the glyphs a typewriter has put up so far, never ahead
    // of them (word reveals come as `shown_glyphs` already): a typed tag's
    // black box ran the whole line from its first letter ("*UNDER OATH*", an
    // interrogation intro's hook lines). Glyphs come up in order, so it's the
    // run revealed.
    let revealed = placed
        .iter()
        .filter(|glyph| !glyph.ch.is_whitespace())
        .take_while(|glyph| glyph_reveal(spec.animation, spec.local_frame, glyph.index, px).0 > 0.0)
        .count();
    let total = placed
        .iter()
        .filter(|glyph| !glyph.ch.is_whitespace())
        .count();
    let growing = spec.animation.preset == edit_core::TextPreset::Typewriter && revealed < total;
    let shown_glyphs = match (spec.shown_glyphs, growing) {
        (Some(shown), true) => Some(shown.min(revealed)),
        (None, true) => Some(revealed),
        (given, false) => given,
    };
    let shown_box = match shown_glyphs {
        None => [0.0, 0.0, block[0], block[1]],
        Some(shown) => {
            // Each line from its start to the end of its last glyph shown (all
            // of it once every glyph is), down to the last line with any.
            let (mut left, mut right, mut rows) = (f32::MAX, f32::MIN, 0);
            let mut index = 0;
            for (row, (glyphs, line_width)) in lines.iter().enumerate() {
                let start = line_offset(spec.align, block[0], *line_width) - block[0] / 2.0;
                let (mut end, mut whole) = (None, true);
                for &(ch, x) in glyphs.iter().filter(|(ch, _)| !ch.is_whitespace()) {
                    if index >= shown {
                        whole = false;
                        break;
                    }
                    index += 1;
                    end = Some(
                        x + book
                            .font(book.face_for(face, ch))
                            .map_or(0.0, |own| own.metrics(ch, px).advance_width),
                    );
                }
                if let Some(end) = end {
                    let end = if whole {
                        *line_width
                    } else {
                        end.min(*line_width)
                    };
                    left = left.min(start);
                    right = right.max(start + end);
                    rows = row + 1;
                }
            }
            if rows == 0 {
                [0.0, 0.0, 0.0, 0.0]
            } else {
                let height = line_advance * rows as f32;
                [
                    (left + right) / 2.0,
                    (height - block[1]) / 2.0,
                    right - left,
                    height,
                ]
            }
        }
    };
    Some(TextImage {
        width,
        height,
        pixels,
        block,
        shown_box,
        label: label.map(|(_, _, _, label_width, line, offset)| [label_width, line, offset]),
    })
}

/// Composite one coverage bitmap at (left, top), scaled about its centre, with bilinear sampling.
#[allow(clippy::too_many_arguments)]
fn blit(
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    coverage: &[u8],
    src_w: usize,
    src_h: usize,
    left: f32,
    top: f32,
    scale: f32,
    rgb: [f32; 3],
    alpha: f32,
) {
    let cx = left + src_w as f32 / 2.0;
    let cy = top + src_h as f32 / 2.0;
    let half_w = src_w as f32 * scale / 2.0;
    let half_h = src_h as f32 * scale / 2.0;
    let x0 = (cx - half_w).floor().max(0.0) as i64;
    let y0 = (cy - half_h).floor().max(0.0) as i64;
    let x1 = ((cx + half_w).ceil() as i64).min(i64::from(dst_w));
    let y1 = ((cy + half_h).ceil() as i64).min(i64::from(dst_h));
    let sample = |x: i64, y: i64| -> f32 {
        if x < 0 || y < 0 || x >= src_w as i64 || y >= src_h as i64 {
            0.0
        } else {
            coverage
                .get(y as usize * src_w + x as usize)
                .map_or(0.0, |&value| f32::from(value) / 255.0)
        }
    };
    for y in y0..y1 {
        for x in x0..x1 {
            // Pixel centre mapped back into the unscaled bitmap.
            let sx = (x as f32 + 0.5 - cx) / scale + src_w as f32 / 2.0 - 0.5;
            let sy = (y as f32 + 0.5 - cy) / scale + src_h as f32 / 2.0 - 0.5;
            let fx = sx.floor();
            let fy = sy.floor();
            let tx = sx - fx;
            let ty = sy - fy;
            let (ix, iy) = (fx as i64, fy as i64);
            let c = sample(ix, iy) * (1.0 - tx) * (1.0 - ty)
                + sample(ix + 1, iy) * tx * (1.0 - ty)
                + sample(ix, iy + 1) * (1.0 - tx) * ty
                + sample(ix + 1, iy + 1) * tx * ty;
            let src_a = c * alpha;
            if src_a <= 0.0 {
                continue;
            }
            let offset = (y as usize * dst_w as usize + x as usize) * 4;
            let Some([pr, pg, pb, pa]) = dst.get_mut(offset..offset + 4) else {
                continue;
            };
            let keep = 1.0 - src_a;
            for (out, color) in [pr, pg, pb].into_iter().zip(rgb) {
                let value = color * src_a + f32::from(*out) / 255.0 * keep;
                *out = (value * 255.0).round().clamp(0.0, 255.0) as u8;
            }
            let value = src_a + f32::from(*pa) / 255.0 * keep;
            *pa = (value * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
}

/// Where a line starts within a block `block` wide.
fn line_offset(align: edit_core::TextAlign, block: f32, line: f32) -> f32 {
    match align {
        edit_core::TextAlign::Left => 0.0,
        edit_core::TextAlign::Center => (block - line) / 2.0,
        edit_core::TextAlign::Right => block - line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "bundled-fonts")]
    #[test]
    fn native_books_share_the_catalogue_and_keep_custom_faces_local() {
        let mut a = FontBook::default();
        let mut b = FontBook::default();
        a.reset_to_bundled().unwrap();
        b.reset_to_bundled().unwrap();
        assert!(Arc::ptr_eq(&a.faces, &b.faces));
        assert_eq!(a.faces.len(), BUNDLED_FONTS.len());
        for &(family, weight, file) in BUNDLED_FONTS {
            assert!(bundled_font_bytes(file).is_some());
            assert!(a
                .faces
                .iter()
                .any(|face| face.family == family && face.weight == weight));
        }
        assert!(bundled_font_bytes("../Geist-Bold.ttf").is_none());
        b.add("Extra", 700, include_bytes!("../fonts/Geist-Bold.ttf"))
            .unwrap();
        assert_eq!(b.faces.len(), a.faces.len() + 1);
        assert!(!a.faces.iter().any(|face| face.family == "Extra"));
        b.reset_to_bundled().unwrap();
        assert!(Arc::ptr_eq(&a.faces, &b.faces));
    }

    fn geist() -> FontBook {
        let mut book = FontBook::default();
        book.add("Geist", 700, include_bytes!("../fonts/Geist-Bold.ttf"))
            .unwrap();
        book
    }

    fn spec<'a>(text: &'a str, animation: &'a TextAnimation, local_frame: f32) -> TextSpec<'a> {
        TextSpec {
            text,
            align: edit_core::TextAlign::default(),
            family: "Geist",
            weight: 700,
            px: 44.0,
            color: Rgba([1.0, 1.0, 1.0, 1.0]),
            tracking: 0.0,
            line_height: 1.15,
            animation,
            local_frame,
            shown_glyphs: None,
            pad: 8.0,
            max_width: None,
            label: None,
        }
    }

    #[test]
    fn a_letter_its_face_has_none_of_is_drawn_from_the_japanese_face() {
        // A run of Nov 9: "Ryu Kuriyama" / "栗山龍" typed on, the kanji blank boxes in Geist.
        let still = TextAnimation {
            preset: edit_core::TextPreset::None,
            duration: 0.0,
            stagger: 0.0,
        };
        let ink = |book: &FontBook| {
            let image = rasterize(
                book,
                &mut GlyphCache::default(),
                &spec("栗山龍", &still, 0.0),
            )
            .unwrap();
            // The kanji's own strokes: many columns inked, not three outlines.
            let inked = (0..image.width as usize)
                .filter(|x| {
                    (0..image.height as usize)
                        .any(|y| image.pixels[(y * image.width as usize + x) * 4 + 3] > 128)
                })
                .count();
            (image.width, inked)
        };
        let alone = geist();
        let mut with = geist();
        with.add(
            FALLBACK_FAMILY,
            700,
            include_bytes!("../fonts/NotoSansJP-Bold.ttf"),
        )
        .unwrap();
        let (width, inked) = ink(&with);
        // Three full-width kanji at 44 px: about 132 px of letters, most columns with ink.
        assert!(width > 120, "{width}");
        assert!(inked > 80, "{inked} of {width}");
        assert_ne!(ink(&alone), (width, inked));
        // Latin stays in its own face, the kanji beside it in the fallback.
        assert_eq!(with.face_for(0, 'R'), 0);
        assert_eq!(with.face_for(0, '栗'), 1);
        assert_eq!(with.face_for(0, ' '), 0);
    }

    #[test]
    fn text_stays_centred_on_its_place_as_it_scales() {
        // A camera zooming over a Notepad changes its lines' size every frame;
        // each line's ink must scale about the image's centre, not jump by the
        // half pixel the image's rounding up left over.
        let book = geist();
        let mut cache = GlyphCache::default();
        let still = TextAnimation {
            preset: edit_core::TextPreset::None,
            duration: 0.0,
            stagger: 0.0,
        };
        let offset = |px: f32, cache: &mut GlyphCache| {
            let mut given = spec("- Fight with her mother", &still, 0.0);
            given.align = edit_core::TextAlign::Left;
            given.px = px;
            let image = rasterize(&book, cache, &given).unwrap();
            let (mut sum, mut mass) = (0.0_f64, 0.0_f64);
            for y in 0..image.height as usize {
                for x in 0..image.width as usize {
                    let alpha = f64::from(image.pixels[(y * image.width as usize + x) * 4 + 3]);
                    sum += alpha * (x as f64 + 0.5);
                    mass += alpha;
                }
            }
            // The ink's centre from the image's centre, per pixel of font size.
            (sum / mass - f64::from(image.width) / 2.0) / f64::from(px)
        };
        let sizes: Vec<f32> = (0..20).map(|step| 40.0 + step as f32 * 0.07).collect();
        let offsets: Vec<f64> = sizes.iter().map(|&px| offset(px, &mut cache)).collect();
        let mean = offsets.iter().sum::<f64>() / offsets.len() as f64;
        for (px, offset) in sizes.iter().zip(&offsets) {
            let drift = (offset - mean) * f64::from(*px);
            assert!(
                drift.abs() < 0.12,
                "at {px} px the line sits {drift:.2} px off"
            );
        }
    }

    #[test]
    fn a_typed_line_s_box_grows_with_its_letters() {
        let book = geist();
        let mut cache = GlyphCache::default();
        let typed = TextAnimation {
            preset: edit_core::TextPreset::Typewriter,
            duration: 1.0,
            stagger: 1.0,
        };
        let mut width = |frame: f32| {
            rasterize(&book, &mut cache, &spec("*UNDER OATH*", &typed, frame))
                .unwrap()
                .shown_box[2]
        };
        // Nothing typed yet: no box; a few letters: a short one; all of them: the whole line.
        assert_eq!(width(-1.0), 0.0);
        let (early, late, all) = (width(2.0), width(6.0), width(40.0));
        assert!(
            0.0 < early && early < late && late < all,
            "{early} {late} {all}"
        );
        let still = TextAnimation {
            preset: edit_core::TextPreset::None,
            duration: 1.0,
            stagger: 1.0,
        };
        assert_eq!(
            rasterize(&book, &mut cache, &spec("*UNDER OATH*", &still, 0.0))
                .unwrap()
                .shown_box[2],
            all
        );
    }
}
