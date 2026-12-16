//! Where a cleaned copy holds its own picture (Dec 16).
//!
//! A clean of a project's footage cleans only where its clips play it (the server's clean.rs). Until Dec 16 the rest
//! of the file was copied in, re-encoded whole, so every clean stored the footage again (a 3.86 GB bodycam source
//! cleaned twice was ~8 GB more in R2 and on every Mac). A copy made since is `Media::sparse`: outside its
//! `cleaned_ranges` the file is black filler at the source's clock (its sound whole), a few KB a second. Nothing
//! ever shows that filler: wherever a sparse copy isn't clean, its picture is the original's (`cleaned_from`).
//!
//! - `Project::picture_at` is that rule for one moment: the timeline's scene (`evaluate`, so the browser's preview,
//!   the native player, playback chunks and every export), the timeline's pictures, stills and an effect's footage
//!   all read the picture through it. A clip trimmed or moved on a sparse copy past where it's clean plays the
//!   original there, burned-in text and all (exactly what an old whole copy showed there), until the server's
//!   follow-up clean (`clean::follow`) cleans that stretch too and moves the clip onto the new copy.
//! - `cleaned_ranges` of a sparse copy sit inside the stretches its file really pictures (`inside`), by more than
//!   the slack a clip's ends get (`SLACK`) and a frame, so a frame the copy is asked for is never filler, however a
//!   decoder rounds the time to a frame.
//! - Old copies (not sparse) are whole files and keep working as they were: their picture is always their own.

use crate::model::{Clip, ClipContent, Media, Project};

/// How far past a stretch of a cleaned copy a clip's ends may land and still count as inside it (frames turned to
/// seconds land a hair either side).
pub const SLACK: f64 = 0.05;

/// Whether source seconds `[from, to]` lie within one of `ranges` (with `SLACK`).
pub fn through(ranges: &[[f64; 2]], from: f64, to: f64) -> bool {
    ranges
        .iter()
        .any(|[a, b]| *a <= from + SLACK && to <= *b + SLACK)
}

/// The stretches to call clean in a sparse copy whose file pictures `pictured` (whole chunks, source seconds) of
/// `duration` at `fps`: each brought in from the filler beside it by `SLACK` and a frame, so a clip that counts as
/// inside one (`through`) never reaches a frame of filler. An end at the file's start or end isn't next to filler.
pub fn inside(pictured: &[[f64; 2]], fps: f64, duration: f64) -> Vec<[f64; 2]> {
    let gap = SLACK + 1.0 / fps.max(1.0) + 0.01;
    pictured
        .iter()
        .filter_map(|&[a, b]| {
            let from = if a <= 0.0 { 0.0 } else { a + gap };
            let to = if b >= duration - 0.001 { b } else { b - gap };
            (to > from).then_some([from, to])
        })
        .collect()
}

impl Media {
    /// Whether this cleaned copy is clean through source seconds `[from, to]`: all of it unless `cleaned_ranges`
    /// says where. Never for footage that isn't a cleaned copy.
    pub fn clean_through(&self, from: f64, to: f64) -> bool {
        self.cleaned_from.is_some()
            && self
                .cleaned_ranges
                .as_ref()
                .is_none_or(|ranges| through(ranges, from, to))
    }

    /// Whether this file holds its own picture through source seconds `[from, to]`: anything but a sparse cleaned
    /// copy outside where it's clean.
    pub fn pictured_through(&self, from: f64, to: f64) -> bool {
        !self.sparse || self.clean_through(from, to)
    }
}

impl Project {
    /// The media whose file holds `media`'s picture at its source second `time`: itself, or for a sparse cleaned
    /// copy outside where it's clean, the original it was cleaned from (itself still when that's gone).
    pub fn picture_at<'a>(&'a self, media: &'a Media, time: f64) -> &'a Media {
        self.picture_through(media, time, time)
    }

    /// The media whose file holds the picture `clip` plays, a second either side (`picture_through`): what reads a
    /// clip's own footage (faces, tracking, slow motion) reads it there. None: not a video clip of a media here.
    pub fn clip_picture(&self, clip: &Clip) -> Option<&Media> {
        let ClipContent::Video {
            media,
            source_in,
            speed,
            ..
        } = &clip.content
        else {
            return None;
        };
        let media = self.media(media)?;
        let to = source_in + clip.duration as f64 / self.fps() * speed.abs().max(1e-6);
        Some(self.picture_through(media, (source_in - 1.0).max(0.0), to + 1.0))
    }

    /// As `picture_at`, for a stretch: the original when any of `[from, to]` is outside where a sparse copy is
    /// clean (one file for the whole stretch).
    pub fn picture_through<'a>(&'a self, media: &'a Media, from: f64, to: f64) -> &'a Media {
        if media.pictured_through(from, to) {
            return media;
        }
        media
            .cleaned_from
            .as_deref()
            .and_then(|original| self.media(original))
            .unwrap_or(media)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media(id: &str) -> Media {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": id, "path": format!("/{id}.mp4"), "kind": "video", "duration": 600.0,
        }))
        .unwrap()
    }

    fn project(copy: Media) -> Project {
        let mut project = Project::new("p".into(), "p".into(), crate::Settings::default());
        project.media = vec![media("orig"), copy];
        project
    }

    fn copy(sparse: bool) -> Media {
        Media {
            cleaned_from: Some("orig".into()),
            cleaned_ranges: Some(vec![[98.0, 112.0], [300.0, 330.0]]),
            sparse,
            ..media("copy")
        }
    }

    #[test]
    fn a_sparse_copy_shows_the_original_wherever_it_is_not_clean() {
        let p = project(copy(true));
        let c = p.media("copy").unwrap();
        assert_eq!(p.picture_at(c, 100.0).id, "copy");
        assert_eq!(p.picture_at(c, 112.04).id, "copy", "within the slack");
        assert_eq!(p.picture_at(c, 112.2).id, "orig");
        assert_eq!(p.picture_at(c, 0.0).id, "orig");
        assert_eq!(p.picture_through(c, 99.0, 111.0).id, "copy");
        assert_eq!(p.picture_through(c, 99.0, 120.0).id, "orig");
        assert_eq!(
            p.picture_through(c, 110.0, 301.0).id,
            "orig",
            "not one stretch"
        );
    }

    #[test]
    fn an_old_whole_copy_and_other_footage_always_show_their_own_picture() {
        let p = project(copy(false));
        let c = p.media("copy").unwrap();
        assert_eq!(p.picture_at(c, 0.0).id, "copy");
        let o = p.media("orig").unwrap();
        assert_eq!(p.picture_at(o, 0.0).id, "orig");
        assert!(!o.clean_through(0.0, 1.0));
    }

    #[test]
    fn a_sparse_copy_whose_original_is_gone_shows_itself() {
        let mut p = project(copy(true));
        p.media.retain(|one| one.id != "orig");
        let c = p.media("copy").unwrap();
        assert_eq!(p.picture_at(c, 0.0).id, "copy");
    }

    #[test]
    fn what_is_called_clean_stays_a_frame_and_the_slack_inside_the_pictured_chunks() {
        let pictured = [[0.0, 20.0], [90.0, 120.0], [580.0, 600.0]];
        let clean = inside(&pictured, 30.0, 600.0);
        assert_eq!(clean.len(), 3);
        assert_eq!(clean[0][0], 0.0, "the file's start isn't beside filler");
        assert_eq!(clean[2][1], 600.0, "nor its end");
        for (&[a, b], &[from, to]) in pictured.iter().zip(&clean) {
            // The furthest a clip inside reaches, as a frame a decoder rounds to either way.
            let (first, last) = (from - SLACK, to + SLACK);
            assert!(a == 0.0 || (first * 30.0).floor() >= a * 30.0, "{from}");
            assert!(b == 600.0 || (last * 30.0).round() < b * 30.0, "{to}");
        }
        // Too short to keep anything clean once brought in.
        assert!(inside(&[[100.0, 100.1]], 30.0, 600.0).is_empty());
    }
}
