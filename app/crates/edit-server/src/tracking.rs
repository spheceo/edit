//! Match the boxes drawn on a project frame to the original file. Effects
//! follow a fixed-size region. Captions and blur can also follow a changing
//! size or use the face detector. Both honour clip timing and keyed motion.

use edit_core::{Clip, Media, Transform};
use edit_engine::track::{self, Anchor, Sample, TrackOptions, Tracked};
use std::path::PathBuf;

pub fn source_seconds(clip: &Clip, frame: i64, fps: f64) -> f64 {
    let (source_in, speed) = clip.source_timing().unwrap_or((0., 1.));
    source_in + ((frame - clip.start) as f64 / fps) * speed
}

pub fn timeline_frame(clip: &Clip, seconds: f64, fps: f64) -> f64 {
    let (source_in, speed) = clip.source_timing().unwrap_or((0., 1.));
    clip.start as f64 + ((seconds - source_in) / speed) * fps
}

pub struct Shot<'a> {
    pub clip: &'a Clip,
    pub size: (u32, u32),
    pub frame: (f64, f64),
    pub fps: f64,
}

impl Shot<'_> {
    fn framing(&self, at: i64) -> Transform {
        footage_framing(
            self.clip,
            &self.clip.transform().copied().unwrap_or_default(),
            at,
        )
    }

    /// Inputs use top-left project pixels. The engine uses source pixels,
    /// including when a box's corners were supplied in reverse order.
    pub fn anchor(&self, at: i64, b: [f64; 4]) -> Anchor {
        let fit = self.framing(at);
        let point = |x, y| {
            to_source(
                self.size,
                &fit,
                self.frame,
                (x - self.frame.0 / 2., y - self.frame.1 / 2.),
            )
        };
        let a = point(b[0], b[1]);
        let c = point(b[2], b[3]);
        Anchor {
            at: source_seconds(self.clip, at, self.fps),
            region: [a.0.min(c.0), a.1.min(c.1), a.0.max(c.0), a.1.max(c.1)],
        }
    }

    pub fn anchors(
        &self,
        first: Anchor,
        more: &[(f64, [f64; 4])],
        outside: impl FnOnce(f64) -> String,
    ) -> Result<Vec<Anchor>, String> {
        let mut anchors = vec![first];
        for &(seconds, region) in more {
            let at = (seconds * self.fps).floor() as i64;
            if !self.clip.contains(at) {
                return Err(outside(seconds));
            }
            anchors.push(self.anchor(at, region));
        }
        Ok(anchors)
    }

    /// Output corners relative to the project centre. Each caller chooses
    /// whether to round in clip-local frames or in timeline frames.
    pub fn corners(
        &self,
        at: i64,
        sample: &Sample,
        (w, h): (f64, f64),
    ) -> ((f64, f64), (f64, f64)) {
        let fit = self.framing(at);
        let point = |x, y| to_project(self.size, &fit, self.frame, (x, y));
        (
            point(sample.x - w / 2., sample.y - h / 2.),
            point(sample.x + w / 2., sample.y + h / 2.),
        )
    }
}

pub async fn follow(
    media: &Media,
    (from, to): (f64, f64),
    anchors: Vec<Anchor>,
    face_guided: bool,
) -> Result<Tracked, String> {
    let path = PathBuf::from(&media.path);
    let size = (media.width, media.height);
    let fps = media.fps;
    crate::blocking(move || {
        track::track_anchors_with_options(
            &path,
            size,
            fps,
            from,
            to,
            &anchors,
            TrackOptions { face_guided },
        )
    })
    .await
    .map_err(|error| format!("the tracker crashed ({error}); this is a bug in Edit"))?
}

/// A footage clip's framing at timeline `frame`: its transform with its x, y and scale keyframes applied.
pub fn footage_framing(footage: &Clip, transform: &Transform, frame: i64) -> Transform {
    edit_core::keyed_framing(footage, transform, (frame - footage.start) as f32)
}

/// Source pixels → project pixels from the frame's centre, through the clip's fit and transform.
pub fn to_project(
    media: (u32, u32),
    transform: &Transform,
    project: (f64, f64),
    point: (f64, f64),
) -> (f64, f64) {
    let (mw, mh) = (f64::from(media.0.max(1)), f64::from(media.1.max(1)));
    let fit = (project.0 / mw).min(project.1 / mh) * f64::from(transform.scale);
    (
        (point.0 - mw / 2.0) * fit + f64::from(transform.x),
        (point.1 - mh / 2.0) * fit + f64::from(transform.y),
    )
}

/// Project pixels from the frame's centre → source pixels.
pub fn to_source(
    media: (u32, u32),
    transform: &Transform,
    project: (f64, f64),
    point: (f64, f64),
) -> (f64, f64) {
    let (mw, mh) = (f64::from(media.0.max(1)), f64::from(media.1.max(1)));
    let fit = (project.0 / mw).min(project.1 / mh) * f64::from(transform.scale);
    (
        (point.0 - f64::from(transform.x)) / fit + mw / 2.0,
        (point.1 - f64::from(transform.y)) / fit + mh / 2.0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn boxes_return_to_the_same_pixels_after_a_retime_and_keyframed_zoom() {
        let clip: Clip = serde_json::from_value(json!({
            "type":"video","track":"v1","id":"v","media":"m","start":48,"duration":96,
            "source_in":30.0,"speed":0.5,"transform":{"x":10.0,"y":20.0},
            "keyframes":{"scale":[{"frame":0,"value":1.0},{"frame":48,"value":2.0}]}
        }))
        .expect("retimed video");
        let shot = Shot {
            clip: &clip,
            size: (1920, 1080),
            frame: (960., 540.),
            fps: 24.,
        };
        let region = [580., 325., 400., 255.];
        let first = shot.anchor(48, region);
        let next = shot
            .anchors(first, &[(4., region)], |_| "out of bounds".into())
            .expect("two boxes");
        assert_eq!(
            first,
            Anchor {
                at: 30.,
                region: [780., 470., 1140., 610.]
            }
        );
        let second = *next.last().expect("second box");
        assert_eq!(
            second,
            Anchor {
                at: 31.,
                region: [870., 505., 1050., 575.]
            }
        );
        assert_eq!(timeline_frame(&clip, second.at, 24.), 96.);
        let sample = Sample {
            time: 31.,
            x: 960.,
            y: 540.,
            width: 180.,
            height: 70.,
        };
        assert_eq!(
            shot.corners(96, &sample, (180., 70.)),
            ((-80., -15.), (100., 55.))
        );
        assert!(shot
            .anchors(first, &[(1.999, region)], |_| "before".into())
            .is_err());
        assert!(shot
            .anchors(first, &[(6., region)], |_| "after".into())
            .is_err());
    }
}
