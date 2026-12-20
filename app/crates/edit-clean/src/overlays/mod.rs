//! A non-generative short preview. Learn repeated publisher ink from sparse
//! source keyframes, then check it against this excerpt. The render uses the
//! excerpt's NV12 samples. No OCR, model or online calls.
//! Timed guides are excerpt-relative. They narrow what to measure, never
//! authorize wiping the camera clock or filling a whole search box.

mod alpha;
mod band;
mod captions;
mod clock;
mod glyph;
mod logos;
mod motion;
mod patch;
mod plate;
mod texture;

use crate::{mask::Rect, Frame};
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, sync::Arc};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    Logo,
    Subtitle,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Guide {
    pub kind: Target,
    /// Left, top, right, bottom as fractions of the uncropped frame.
    pub bounds: [f64; 4],
    pub start: f64,
    pub end: f64,
}

impl Guide {
    fn rect(&self, w: usize, h: usize) -> Rect {
        let [l, t, r, b] = self.bounds;
        (
            (l * w as f64).floor() as usize,
            (t * h as f64).floor() as usize,
            (r * w as f64).ceil() as usize,
            (b * h as f64).ceil() as usize,
        )
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Options {
    pub guides: Vec<Guide>,
    pub remove_timestamp: bool,
}

impl Options {
    pub fn validate(&self, duration: f64) -> Result<(), String> {
        if duration <= 0. || !duration.is_finite() || duration > 30.2 || self.guides.len() > 8 {
            return Err("Use a short excerpt and at most eight timed overlay guides".into());
        }
        for g in &self.guides {
            let [l, t, r, b] = g.bounds;
            if !g.bounds.iter().all(|x| (0.0..=1.0).contains(x))
                || l >= r
                || t >= b
                || b - t > 0.25
                || (g.kind == Target::Logo && (r - l) * (b - t) > 0.125)
                || !g.start.is_finite()
                || !g.end.is_finite()
                || g.start < 0.
                || g.end > duration + 1e-6
                || g.start >= g.end
            {
                return Err("Use normalized left, top, right, bottom bounds and increasing seconds within this excerpt".into());
            }
            if clock::protected(g.rect(1920, 1080), (1920, 1080)) {
                return Err("Camera information is protected. Only the separate timestamp option can request a clock repair.".into());
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Region {
    pub kind: &'static str,
    pub method: &'static str,
    pub bounds: Rect,
    pub span: [f64; 2],
}

#[derive(Clone)]
pub struct Plan {
    size: (usize, usize),
    camera: clock::Camera,
    captions: captions::Captions,
    logos: Vec<logos::Logo>,
    motion: Option<motion::Motion>,
    pub regions: Vec<Region>,
}

/// Hold a few *unmodified* neighbours for a solid plate. The reader builds
/// their small masked views once, independent of worker completion order.
/// All other plans pass each frame straight through.
pub struct Window {
    size: (usize, usize),
    rect: Option<Rect>,
    radius: usize,
    recent: VecDeque<Arc<motion::View>>,
    pending: VecDeque<Frame>,
}

pub struct Picture {
    frame: Frame,
    nearby: Vec<Arc<motion::View>>,
}

impl Window {
    pub fn push(&mut self, frame: Frame) -> Result<(), String> {
        if self.pending.len() > self.radius {
            return Err("Read the pending overlay frame before advancing".into());
        }
        if !valid(&frame, self.size) || frame.pts.scale <= 0 {
            return Err("Invalid overlay frame".into());
        }
        if let Some(rect) = self.rect {
            self.recent
                .push_back(Arc::new(motion::View::new(&frame, rect)));
            if self.recent.len() > 2 * self.radius + 1 {
                self.recent.pop_front();
            }
        }
        self.pending.push_back(frame);
        Ok(())
    }
    pub fn pop(&mut self, eof: bool) -> Option<Picture> {
        if !eof && self.pending.len() <= self.radius {
            return None;
        }
        let frame = self.pending.pop_front()?;
        // At EOF the right edge stays fixed while the left keeps advancing.
        let count = self.radius + 1 + self.pending.len();
        let nearby = self
            .recent
            .iter()
            .skip(self.recent.len().saturating_sub(count))
            .cloned()
            .collect();
        Some(Picture { frame, nearby })
    }
}

fn valid(f: &Frame, (w, h): (usize, usize)) -> bool {
    f.w == w && f.h == h && f.y.len() == w * h && f.uv.len() == w * h / 2
}

impl Plan {
    pub fn size(&self) -> (usize, usize) {
        self.size
    }

    /// Use independent keyframes from the original where possible. A
    /// standalone clip needs tighter checks for slow camera movement.
    pub fn fit(
        reference: Option<&[Frame]>,
        shot: &[Frame],
        duration: f64,
        options: &Options,
    ) -> Result<Self, String> {
        options.validate(duration)?;
        let refs = reference.unwrap_or(shot);
        let f = shot.first().ok_or("No overlay samples")?;
        let (w, h) = (f.w, f.h);
        if !(96..=4096).contains(&w)
            || !(96..=4096).contains(&h)
            || w * h > 4096 * 2160
            || !w.is_multiple_of(2)
            || !h.is_multiple_of(2)
            || !(4..=64).contains(&shot.len())
            || !(4..=64).contains(&refs.len())
            || refs.iter().chain(shot).any(|f| !valid(f, (w, h)))
            || shot.iter().any(|f| f.pts.scale <= 0)
            || shot
                .windows(2)
                .any(|s| s[1].pts.seconds() < s[0].pts.seconds())
        {
            return Err("Overlay analysis needs ordered, matching NV12 samples".into());
        }
        let camera = clock::Camera::find(shot, options.remove_timestamp);
        if options.remove_timestamp && camera.top.is_none() {
            return Err("Couldn't isolate a top-right camera timestamp".into());
        }
        let logos = logos::locate(reference, shot, &options.guides, duration)?;
        let mut regions = logos
            .iter()
            .map(|l| Region {
                kind: "logo",
                method: l.method(),
                bounds: l.rect,
                span: l.span,
            })
            .collect::<Vec<_>>();
        let exclude = logos.iter().map(|m| m.rect).collect::<Vec<_>>();
        let captions =
            captions::Captions::fit(shot, &exclude, &options.guides, duration, &mut regions)?;
        let motion = if let ([logo], [region]) = (logos.as_slice(), regions.as_mut_slice()) {
            if camera.clear_bottom() && options.guides.is_empty() {
                logo.block().map(|rect| {
                    region.method = "motion-fill";
                    motion::Motion::new(shot, rect)
                })
            } else {
                None
            }
        } else {
            None
        };
        if let Some(p) = &camera.top {
            regions.push(Region {
                kind: "timestamp",
                method: "strokes",
                bounds: p.rect,
                span: [0., duration],
            });
        }
        Ok(Self {
            size: (w, h),
            logos,
            motion,
            camera,
            captions,
            regions,
        })
    }
    pub fn window(&self, fps: f64) -> Window {
        let rect = self.motion.as_ref().map(|m| m.rect);
        let (w, h) = self.size;
        // Cap the extra full-resolution buffers at 32 MiB even on 4K video.
        let max = (32 * 1024 * 1024 / (w * h * 3 / 2)).min(7);
        let radius = if rect.is_some() {
            ((fps * 0.23).round() as usize).min(max)
        } else {
            0
        };
        Window {
            size: self.size,
            rect,
            radius,
            recent: VecDeque::new(),
            pending: VecDeque::new(),
        }
    }
    pub fn repair(&mut self, mut input: Picture) -> Result<Frame, String> {
        self.apply_with(&mut input.frame, &input.nearby)?;
        Ok(input.frame)
    }
    pub fn apply(&mut self, f: &mut Frame) -> Result<(), String> {
        self.apply_with(f, &[])
    }
    fn apply_with(&mut self, f: &mut Frame, nearby: &[Arc<motion::View>]) -> Result<(), String> {
        if !valid(f, self.size) || f.pts.scale <= 0 {
            return Err("Invalid overlay frame".into());
        }
        let protected = self.camera.save(f);
        let plates = self.captions.apply(f)?;
        for logo in &mut self.logos {
            logo.apply(f, &plates, self.motion.as_ref(), nearby)?;
        }
        for rect in plates {
            texture::apply(f, rect, true, |_, _| true);
        }
        self.camera.restore(f, &protected)
    }
}

#[cfg(test)]
mod tests;
