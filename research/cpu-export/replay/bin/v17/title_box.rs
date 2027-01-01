// Local trial for callouts in a 1920x1080 picture. Use Edit's own drawing
// engine on an even subrectangle translated by whole pixels. Restrict the
// case to ordinary horizontal callouts without a label or a background.
// Uncertain geometry draws at full size. Nothing is scaled or stretched.
use edit_core::Layer;
use edit_render::text::{rasterize, FontBook, GlyphCache, TextSpec};
#[derive(Clone, Copy)]
pub struct Box2 {
    pub left: usize,
    pub top: usize,
    pub width: usize,
    pub height: usize,
}
impl Box2 {
    pub fn all() -> Self {
        Self {
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
        }
    }
    pub fn translate(self, layer: &Layer) -> Layer {
        let mut moved = layer.clone();
        if self.width == 1920 && self.height == 1080 {
            return moved;
        }
        let (x, y) = (
            (self.left + self.width / 2) as f32 - 960.,
            (self.top + self.height / 2) as f32 - 540.,
        );
        let Layer::Text {
            transform, style, ..
        } = &mut moved
        else {
            unreachable!()
        };
        transform.x -= x;
        transform.y -= y;
        let line = style.leader.as_mut().unwrap();
        line.x -= x;
        line.y -= y;
        moved
    }
}
fn fit(a: f32, b: f32, extent: usize, step: usize) -> Option<(usize, usize)> {
    if !a.is_finite() || !b.is_finite() || b <= 0. || a >= extent as f32 || a >= b {
        return None;
    }
    let l = (a.max(0.).floor() as usize) & !1;
    let end = ((b.min(extent as f32).ceil() as usize) + 1) & !1;
    let width = (end - l).div_ceil(step).saturating_mul(step).min(extent);
    let origin = (l.min(extent - width)) & !1;
    if width == 0 || origin + width < end {
        return None;
    }
    Some((origin, width))
}
pub fn window(layer: &Layer, book: &FontBook, cache: &mut GlyphCache) -> Option<Box2> {
    let Layer::Text {
        style: s,
        animation,
        local_frame,
        shown_glyphs,
        transform: t,
        text,
        ..
    } = layer
    else {
        return None;
    };
    let line = s.leader.as_deref()?;
    if t.rotation != 0.
        || s.background.is_some()
        || s.label.is_some()
        || t.scale <= 0.
        || !matches!(animation.preset, edit_core::TextPreset::Rise)
    {
        return None;
    }
    let scale = t.scale;
    let px = s.size * scale;
    let glow = if s.glow.enabled {
        s.glow.radius.max(0.) * scale
    } else {
        0.
    };
    let shadow = s
        .shadow
        .map_or(0., |k| (k.distance + k.size + k.blur * 1.5) * scale);
    let pad = 2. * glow + shadow + px * 0.5 + 2.;
    let spec = TextSpec {
        text,
        family: &s.font,
        weight: s.weight,
        px,
        color: s.color,
        tracking: s.tracking * scale,
        line_height: s.line_height,
        animation,
        local_frame: *local_frame - line.draw,
        shown_glyphs: *shown_glyphs,
        pad,
        max_width: s.max_width.map(|k| k * scale),
        align: s.align,
        label: None,
    };
    let pixels = rasterize(book, cache, &spec)?;
    // The GPU shadow is a translated copy of the same texture.
    let margin = s.shadow.map_or(0., |k| k.distance.abs() * scale) + line.width.abs() * scale + 6.;
    let frame = |x: f32, p: f32, w: u32, block: f32, extent: usize, step| {
        let radius = 0.5 * (w as f32).max(block);
        let center = (extent / 2) as f32;
        fit(
            center + p.min(x - radius) - margin,
            center + p.max(x + radius) + margin,
            extent,
            step,
        )
    };
    let (left, width) = frame(t.x, line.x, pixels.width, pixels.block[0], 1920, 128)?;
    let (top, height) = frame(t.y, line.y, pixels.height, pixels.block[1], 1080, 64)?;
    if width * height > 1_400_000 {
        return None;
    }
    Some(Box2 {
        left,
        top,
        width,
        height,
    })
}
#[cfg(test)]
mod tests {
    use super::fit;
    #[test]
    fn even_contains_clipped_bounds() {
        for (n, s) in [(1920, 128), (1080, 64)] {
            for a in (-200..n as i32 + 50).step_by(7) {
                for d in [1., 12.5, 66., 321., 1310., 2600.] {
                    let low = a as f32 + 0.25;
                    let high = low + d;
                    let pair = fit(low, high, n, s);
                    if high <= 0. || low >= n as f32 {
                        assert!(pair.is_none());
                        continue;
                    }
                    let (o, w) = pair.unwrap();
                    assert_eq!(o % 2 + w % 2, 0);
                    assert!(
                        o + w <= n
                            && (o as f32) <= low.max(0.)
                            && ((o + w) as f32) >= high.min(n as f32)
                    );
                }
            }
        }
    }
}
