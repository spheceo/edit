//! Windowed detection on source pixels. Windows stay aligned to the original
//! even when a clip is trimmed, a chunk is retried or the user changes cache
//! chunk length. Only a bounded amount of fitted geometry lives across the
//! scan/encode boundary. A cache hit needs no decoder and no model state.

use super::{
    is_cancelled, overlays, run_with_cancel, DetectOutput, Detection, Unsure, USED_MARGIN_SECONDS,
};
use edit_clean::overlays::{Flashes, Options, Plan, Reference};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc, OnceLock},
};

/// The fills kept between the scan and the removal, in pixels over all windows: about 130 MB. A window that isn't
/// kept is decoded and fitted a second time.
const KEPT_AREA: usize = 5_000_000;

/// Divide on frame indices. Give short tails enough context to verify strokes
/// and let a caption straddling two windows seed both masks.
#[derive(Clone, Copy)]
pub(super) struct Section {
    pub first: usize,
    pub last: usize,
    pub offset: f64,
    pub end: f64,
}

pub struct Prepared {
    pub(super) input: PathBuf,
    pub(super) size: (usize, usize),
    pub(super) fps: f64,
    pub(super) total: usize,
    window: usize,
    refs: OnceLock<Result<Option<Reference<'static>>, String>>,
    fitted: HashMap<usize, Arc<Plan>>,
    /// What every frame of a window showed, by its first frame. The same whatever is asked for, so a window fitted
    /// again for a guide only reads its samples.
    seen: parking_lot::Mutex<HashMap<usize, Arc<Flashes>>>,
}

impl Prepared {
    pub(super) fn new(input: &Path, size: (usize, usize), fps: f64, duration: f64) -> Self {
        let total = (fps * duration).round().max(1.) as usize;
        let window = (10. * fps).round().max(1.) as usize;
        Self {
            input: input.to_owned(),
            size,
            fps,
            total,
            window,
            refs: OnceLock::new(),
            fitted: HashMap::new(),
            seen: parking_lot::Mutex::default(),
        }
    }

    pub(super) fn section(&self, frame: usize) -> Section {
        let first = frame / self.window * self.window;
        let last = (first + self.window).min(self.total);
        let pad = (0.35 * self.fps).ceil() as usize;
        let a = first
            .saturating_sub(pad)
            .min(self.total.saturating_sub((2. * self.fps).ceil() as usize));
        let b = (last + pad).min(self.total);
        Section {
            first,
            last,
            offset: a as f64 / self.fps,
            end: b as f64 / self.fps,
        }
    }

    /// Skip even the input probe on an unchanged timeline. Keep exactly the
    /// same margin and source clock here as in the actual scan.
    pub fn covered(
        coverage: &Coverage,
        fps: f64,
        duration: f64,
        used: Option<&[[f64; 2]]>,
    ) -> bool {
        let Some(first) = coverage else {
            return true;
        };
        if !fps.is_finite()
            || fps <= 0.
            || !duration.is_finite()
            || duration <= 0.
            || used.is_none()
        {
            return false;
        }
        Self::new(Path::new(""), (0, 0), fps, duration)
            .missing(used, first)
            .next()
            .is_none()
    }

    fn missing<'a>(
        &'a self,
        used: Option<&'a [[f64; 2]]>,
        covered: &'a [usize],
    ) -> impl Iterator<Item = Section> + 'a {
        (0..self.total)
            .step_by(self.window)
            .filter(|first| covered.binary_search(first).is_err())
            .map(|first| self.section(first))
            .filter(move |s| {
                used.is_none_or(|ranges| {
                    ranges.iter().any(|[a, b]| {
                        a - USED_MARGIN_SECONDS < s.last as f64 / self.fps
                            && b + USED_MARGIN_SECONDS > s.first as f64 / self.fps
                    })
                })
            })
    }

    fn reference(
        &self,
        cancel: Option<&AtomicBool>,
    ) -> Result<Option<&Reference<'static>>, String> {
        if self.total as f64 / self.fps < 45. {
            return Ok(None);
        }
        let count = overlays::capacity(self.size.0, self.size.1)?;
        let refs = self
            .refs
            .get_or_init(|| {
                let local = AtomicBool::new(false);
                overlays::reference(
                    &self.input,
                    self.size,
                    self.total as f64 / self.fps,
                    cancel.unwrap_or(&local),
                )
                .map(|frames| (frames.len() >= count / 2).then(|| Reference::new(frames)))
            })
            .as_ref()
            .map_err(Clone::clone)?;
        Ok(refs.as_ref())
    }

    pub(super) fn fit(
        &self,
        section: Section,
        options: &Options,
        cancel: Option<&AtomicBool>,
    ) -> Result<Arc<Plan>, String> {
        if options.guides.is_empty() && !options.remove_timestamp {
            if let Some(found) = self.fitted.get(&section.first) {
                return Ok(Arc::clone(found));
            }
        }
        if is_cancelled(cancel) {
            return Err("cancelled".into());
        }
        if self.size.0 < 96 || self.size.1 < 96 || self.total < 4 {
            if !options.guides.is_empty() || options.remove_timestamp {
                return Err("This footage is too small or too short to verify an overlay".into());
            }
            return Ok(Arc::new(Plan::empty(self.size)));
        }
        let duration = section.end - section.offset;
        let capacity = overlays::capacity(self.size.0, self.size.1)?;
        let rate = (capacity as f64 / duration)
            .min(6_f64.max(4. / duration))
            .min(self.fps);
        let reference = self.reference(cancel)?;
        let seen = self.seen.lock().get(&section.first).cloned();
        let (shot, found) = overlays::look(
            &self.input,
            self.size,
            self.fps,
            rate,
            Some(section.offset),
            duration,
            capacity,
            seen.is_none(),
            cancel,
        )?;
        if is_cancelled(cancel) {
            return Err("cancelled".into());
        }
        // One rounding tick at EOF is possible on VFR sources. Losing a
        // whole stretch must never enter the cache as a negative detection.
        let expected = (duration * rate).round() as usize;
        if shot.len() < 4 || shot.len() + 1 < expected {
            return Err(format!(
                "Overlay sampling stopped at {:.2}s ({}/{} samples)",
                section.offset,
                shot.len(),
                expected
            ));
        }
        let seen = seen.unwrap_or_else(|| {
            let found = Arc::new(found);
            let mut seen = self.seen.lock();
            let kept = seen.values().map(|s| s.area()).sum::<usize>();
            if kept + found.area() <= KEPT_AREA {
                seen.insert(section.first, Arc::clone(&found));
            }
            found
        });
        let plan = Plan::fit_window(reference, &shot, duration, options, &seen)?;
        if is_cancelled(cancel) {
            return Err("cancelled".into());
        }
        Ok(Arc::new(plan))
    }
}

/// A cached scan covers either the full recording (None) or the listed window
/// starts. On extension retain the existing identities so a saved keep, guide
/// or range can never move to a newly discovered logo.
pub type Coverage = Option<Vec<usize>>;

pub fn detect_ranges(
    path: &Path,
    used: Option<&[[f64; 2]]>,
    previous: Option<(Vec<Detection>, Vec<usize>)>,
    cancel: Option<&AtomicBool>,
    progress: impl Fn(f64) + Sync,
) -> Result<(DetectOutput, Prepared, Coverage), String> {
    run_with_cancel(cancel, || {
        if is_cancelled(cancel) {
            return Err("cancelled".into());
        }
        let info = crate::media::probe(path)?;
        let (width, height) = ((info.width & !1).max(2), (info.height & !1).max(2));
        let picture = super::watermark::picture(path)?;
        let fps = super::picture_rate(info.fps, Some(&picture));
        let duration = picture
            .duration
            .filter(|d| *d > 0.)
            .unwrap_or(info.duration);
        if !duration.is_finite() || duration <= 0. || !fps.is_finite() {
            return Err("Invalid source clock".into());
        }
        let mut source = Prepared::new(path, (width as usize, height as usize), fps, duration);
        let (mut detections, mut covered) = previous.unwrap_or_default();
        covered.sort_unstable();
        covered.dedup();
        covered.retain(|i| *i < source.total && i.is_multiple_of(source.window));
        let sections = source.missing(used, &covered).collect::<Vec<_>>();
        // Compact brushes and blend coefficients are shared between workers.
        // Bound retained coverage, especially on 4K.
        let mut budget = KEPT_AREA;
        let mut unsure = Vec::new();
        for (i, &s) in sections.iter().enumerate() {
            let plan = source.fit(s, &Options::default(), cancel)?;
            edit_clean::detect::record(
                &mut detections,
                &plan,
                s.offset,
                [s.first as f64 / fps, s.last as f64 / fps],
            );
            unsure.extend(plan.unsure.iter().filter_map(|one| {
                let [start, end] = one.span.map(|at| at + s.offset);
                (start >= s.first as f64 / fps && start < s.last as f64 / fps).then_some(Unsure {
                    start,
                    end,
                    bbox: one.bounds,
                })
            }));
            covered.push(s.first);
            let area = plan
                .regions
                .iter()
                .map(|r| {
                    let (l, t, x, y) = r.bounds;
                    (x - l) * (y - t)
                })
                .sum::<usize>();
            if area <= budget && area > 0 {
                budget -= area;
                source.fitted.insert(s.first, plan);
            }
            progress((i + 1) as f64 / sections.len() as f64);
        }
        for d in &mut detections {
            d.spans.sort_by(|a, b| a.start.total_cmp(&b.start));
        }
        covered.sort_unstable();
        let coverage = (covered.len() < source.total.div_ceil(source.window)).then_some(covered);
        Ok((
            DetectOutput {
                width,
                height,
                fps,
                duration,
                detections,
                unsure,
            },
            source,
            coverage,
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extending_the_timeline_exposes_only_new_windows_and_their_trim_margin() {
        let source = Prepared::new(Path::new("clip"), (1920, 1080), 30., 120.);
        let known = vec![0, 300, 2700];
        let views = [[6., 17.], [95., 105.]];
        let missing: Vec<_> = source
            .missing(Some(&views), &known)
            .map(|s| s.first)
            .collect();
        assert_eq!(missing, [3000]);
        let coverage = Some(known);
        assert!(!Prepared::covered(&coverage, 30., 120., None));
        assert!(Prepared::covered(&coverage, 30., 120., Some(&views[..1])));
        assert!(!Prepared::covered(&coverage, 30., 120., Some(&views)));
        assert!(!Prepared::covered(
            &coverage,
            30.,
            120.,
            Some(&[[6., 18.01]])
        ));
    }

    #[test]
    fn a_long_source_is_sampled_only_where_played_and_no_tail_is_starved() {
        for fps in [23.976, 29.97, 30., 60.] {
            let s = Prepared::new(Path::new("clip"), (1920, 1080), fps, 7200.023);
            let mut at = 0;
            while at < s.total {
                let section = s.section(at);
                assert_eq!(at, section.first);
                assert!(section.end - section.offset >= 1.9 && section.end - section.offset < 11.);
                assert!(section.offset <= at as f64 / fps);
                at = section.last;
            }
            assert_eq!(at, s.total);
        }
    }
}
