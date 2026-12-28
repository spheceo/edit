//! Fit the same mathematical repair to a preview or a window of a long recording.
//! Use independent source keyframes for the publisher ink, then measure the
//! actual shot. Test the ink again at render time, including at scene changes.
//! A guide bounds the search and never authorizes erasing a rectangle.

mod alpha;
mod band;
mod captions;
mod clock;
mod detail;
mod drift;
mod faint;
mod flash;
mod glyph;
mod logos;
mod motion;
mod patch;
mod plate;
mod texture;

use crate::{mask::Rect, Frame, Time};
pub use flash::{Flashes, Scan};
pub use logos::Reference;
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
    pub(crate) fn rect(&self, w: usize, h: usize) -> Rect {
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
        self.validate_source(duration)
    }

    /// Production guides use source seconds and are clipped to each analysis
    /// window. A long source need not fit the preview duration limit.
    pub fn validate_source(&self, duration: f64) -> Result<(), String> {
        if !duration.is_finite() || duration <= 0. || self.guides.len() > 128 {
            return Err(
                "Use a positive source duration and at most 128 timed overlay guides".into(),
            );
        }
        for (i, g) in self.guides.iter().enumerate() {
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
                return Err("Use normalized left, top, right, bottom bounds and increasing seconds within the video".into());
            }
            if g.kind == Target::Logo
                && self.guides[..i].iter().any(|other| {
                    other.kind == Target::Logo
                        && other.start < g.end
                        && g.start < other.end
                        && crate::mask::overlaps(g.rect(1920, 1080), other.rect(1920, 1080))
                })
            {
                return Err("Combine overlapping logo guides for the same time range".into());
            }
            // The top is checked against the picture itself (`Camera::open`).
            if clock::corner_strip(g.rect(1920, 1080), (1920, 1080)) {
                return Err(format!("Guide {} is a thin strip in a bottom corner, where cameras stamp their own text. It's protected.", i + 1));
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
    #[serde(skip)]
    pub(crate) guide: Option<usize>,
}

#[derive(Clone)]
pub struct Plan {
    size: (usize, usize),
    camera: clock::Camera,
    captions: captions::Captions,
    logos: Vec<logos::Logo>,
    motion: Option<motion::Motion>,
    drift: Option<drift::Track>,
    faint: Option<faint::Track>,
    /// What was asked for, by its place in the options, to tell what of it was repaired.
    asked: Vec<(usize, Rect, [f64; 2])>,
    pub regions: Vec<Region>,
    /// Brief lettering left alone, as it may be part of the scene.
    pub unsure: Vec<Region>,
}

/// Hold a few *unmodified* neighbours for a solid plate. The reader builds
/// their small masked views once, independent of worker completion order.
/// All other plans pass each frame straight through.
pub struct Window {
    size: (usize, usize),
    start: f64,
    rect: Option<Rect>,
    radius: usize,
    recent: VecDeque<Arc<motion::View>>,
    pending: VecDeque<Frame>,
}

pub struct Picture {
    frame: Frame,
    nearby: Vec<Arc<motion::View>>,
}

impl Picture {
    /// Padding supplies motion context but is neither emitted nor repaired.
    pub fn original(self) -> Frame {
        self.frame
    }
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
            // On the clock the plan was fitted on, as `repair_selected` puts the frame itself.
            let mut view = motion::View::new(&frame, rect);
            view.at = since(self.start, frame.pts).seconds();
            self.recent.push_back(Arc::new(view));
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

/// A source time on the clock of the window that starts at `start`.
fn since(start: f64, pts: Time) -> Time {
    Time {
        value: ((pts.seconds() - start) * 1_000_000.).round() as i64,
        scale: 1_000_000,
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
        flashes: &Flashes,
    ) -> Result<Self, String> {
        options.validate(duration)?;
        let reference = reference.map(Reference::new);
        let mut plan = Self::analyze(reference.as_ref(), shot, duration, options, true)?;
        plan.add(options, flashes);
        for (index, guide) in options.guides.iter().enumerate() {
            if guide.kind == Target::Subtitle
                && !plan.regions.iter().any(|r| r.guide == Some(index))
            {
                return Err("Couldn't verify any lettering inside the timed subtitle guide".into());
            }
        }
        Ok(plan)
    }

    fn add(&mut self, options: &Options, flashes: &Flashes) {
        let marks = self
            .logos
            .iter()
            .map(|l| l.ink(self.size))
            .collect::<Vec<_>>();
        let lines = self
            .asked
            .iter()
            .filter(|(index, ..)| options.guides[*index].kind == Target::Subtitle)
            .copied()
            .collect::<Vec<_>>();
        self.unsure = self
            .captions
            .add(flashes, &lines, &mut self.regions, |rect| {
                clock::protected(rect, self.size)
                    || self.camera.includes_readout(rect)
                    || marks.iter().any(|&m| crate::mask::overlaps(m, rect))
            });
    }

    /// A guide or a camera clock can span many scenes. A window with no
    /// verified ink stays unchanged. Never relax the evidence threshold.
    /// `flashes` is what a look at every frame of it found.
    pub fn fit_window(
        reference: Option<&Reference<'_>>,
        shot: &[Frame],
        duration: f64,
        options: &Options,
        flashes: &Flashes,
    ) -> Result<Self, String> {
        options.validate_source(duration)?;
        let mut plan = Self::analyze(reference, shot, duration, options, false)?;
        plan.add(options, flashes);
        Ok(plan)
    }

    fn analyze(
        reference: Option<&Reference<'_>>,
        shot: &[Frame],
        duration: f64,
        options: &Options,
        strict: bool,
    ) -> Result<Self, String> {
        let refs = reference.map_or(shot, |r| &*r.frames);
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
        let mut camera = clock::Camera::find(shot, options.remove_timestamp);
        if strict && options.remove_timestamp && camera.top.is_none() {
            return Err("Couldn't isolate a top-right camera timestamp".into());
        }
        let source = reference.map(|r| &*r.frames);
        let guides = camera.open(source, shot, &options.guides, strict)?;
        let asked = guides
            .iter()
            .enumerate()
            .map(|(index, g)| (index, g.rect(w, h), [g.start, g.end]))
            .collect();
        let logos = logos::locate(reference, shot, &guides, &camera, duration, strict)?;
        let mut regions = logos
            .iter()
            .map(|l| Region {
                kind: "logo",
                guide: l.guide,
                method: l.method(),
                bounds: l.rect,
                span: l.span,
            })
            .collect::<Vec<_>>();
        let exclude = logos.iter().map(|m| m.ink((w, h))).collect::<Vec<_>>();
        let captions = captions::Captions::fit(
            shot,
            &exclude,
            &guides,
            duration,
            &mut regions,
            &mut |bounds, span| camera.caption(shot, source, bounds, span),
        )?;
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
        // An unrelated caption guide must not disable moving logos. The
        // tracker excludes the regions that have already been identified.
        let drift = drift::Track::fit(shot, duration, &mut regions);
        let faint = if drift.is_none() && camera.top.is_none() {
            faint::Track::fit(shot, duration, &mut regions)
        } else {
            None
        };
        if let Some(p) = &camera.top {
            regions.push(Region {
                kind: "timestamp",
                guide: None,
                method: "strokes",
                bounds: p.rect,
                span: [0., duration],
            });
        }
        Ok(Self {
            size: (w, h),
            logos,
            motion,
            drift,
            faint,
            camera,
            captions,
            asked,
            regions,
            unsure: vec![],
        })
    }
    /// For explicit boxes on tiny clips where no automatic analysis is possible.
    pub fn empty(size: (usize, usize)) -> Self {
        Self {
            size,
            camera: clock::Camera::default(),
            captions: captions::Captions::default(),
            logos: vec![],
            motion: None,
            drift: None,
            faint: None,
            asked: vec![],
            regions: vec![],
            unsure: vec![],
        }
    }

    // Fixed marks occupy the first slots in the render plan. A slot can
    // occur on either side of a cutaway, with no mark in between. Report
    // each run independently without allocating a second render mask.
    pub(crate) fn measured_regions(&self) -> impl Iterator<Item = Region> + '_ {
        self.regions.iter().enumerate().flat_map(|(index, region)| {
            let spans = self
                .logos
                .get(index)
                .map_or(std::slice::from_ref(&region.span), |logo| {
                    logo.appearances.as_slice()
                });
            spans.iter().map(move |&span| Region {
                span,
                ..region.clone()
            })
        })
    }

    /// `start` is the source time the plan's own clock starts at: `Repair::start`, or 0 for a plan
    /// fitted on the whole excerpt.
    pub fn window(&self, fps: f64, start: f64) -> Window {
        let rect = self.motion.as_ref().map(|m| m.rect);
        let (w, h) = self.size;
        // Cap the extra full-resolution buffers at 32 MiB even on 4K video.
        let max = (32 * 1024 * 1024 / (w * h * 3 / 2).max(1)).min(7);
        let radius = if rect.is_some() {
            ((fps * 0.23).round() as usize).min(max)
        } else {
            0
        };
        Window {
            size: self.size,
            start,
            rect,
            radius,
            recent: VecDeque::new(),
            pending: VecDeque::new(),
        }
    }
    pub fn repair(&mut self, mut input: Picture) -> Result<Frame, String> {
        self.apply_with(&mut input.frame, &input.nearby, None)?;
        Ok(input.frame)
    }
    pub fn repair_selected(
        &mut self,
        mut input: Picture,
        policy: &mut crate::Repair,
    ) -> Result<Frame, String> {
        let source_pts = input.frame.pts;
        policy.at(source_pts);
        input.frame.pts = since(policy.start(), source_pts);
        self.apply_with(&mut input.frame, &input.nearby, Some(policy))?;
        input.frame.pts = source_pts;
        Ok(input.frame)
    }
    pub fn apply(&mut self, f: &mut Frame) -> Result<(), String> {
        self.apply_with(f, &[], None)
    }
    fn apply_with(
        &mut self,
        f: &mut Frame,
        nearby: &[Arc<motion::View>],
        mut policy: Option<&mut crate::Repair>,
    ) -> Result<(), String> {
        if !valid(f, self.size) || f.pts.scale <= 0 {
            return Err("Invalid overlay frame".into());
        }
        let protected = self.camera.save(f);
        let (plates, mut repaired) = self.captions.apply(f, &mut policy)?;
        // A guide goes first and the automatic removal carries on wherever it
        // didn't: before and after its times too, so the mark never shows at
        // either edge of it (#236).
        let mut guided = Vec::new();
        for asked in [true, false] {
            for (index, logo) in self.logos.iter_mut().enumerate() {
                if logo.guide.is_some() != asked
                    || policy
                        .as_ref()
                        .is_some_and(|p| !p.automatic(index, f.pts.seconds()))
                    || (!asked && guided.iter().any(|&r| crate::mask::overlaps(r, logo.rect)))
                {
                    continue;
                }
                if logo.apply(f, &plates, self.motion.as_ref(), nearby)? {
                    if let Some(p) = &mut policy {
                        p.applied(index);
                    }
                    if asked {
                        guided.push(logo.rect);
                    } else {
                        repaired.push(logo.rect);
                    }
                }
            }
        }
        if let Some(p) = &mut policy {
            let at = f.pts.seconds();
            for &(index, rect, [start, end]) in &self.asked {
                if at >= start
                    && at < end
                    && repaired.iter().any(|&r| crate::mask::overlaps(r, rect))
                {
                    p.answered(index);
                }
            }
        }
        if let Some(track) = &self.drift {
            track.apply(f, &self.regions, &mut policy);
        }
        for rect in plates {
            texture::apply(f, rect, true, |_, _| true);
        }
        if self.camera.restore(f, &protected, policy.as_deref_mut())? {
            if let Some(p) = &mut policy {
                p.applied(self.regions.len() - 1);
            }
        }
        if let Some(faint) = &mut self.faint {
            faint.apply(f, &self.regions, &mut policy)?;
        }
        if let Some(p) = &mut policy {
            for (index, logo) in self.logos.iter().enumerate() {
                if p.automatic(index, f.pts.seconds()) && logo.shown(f) {
                    p.left(index);
                }
            }
            for region in self.captions.left(f) {
                p.left(region);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
