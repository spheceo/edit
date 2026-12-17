// The nearest sampled face stands in for a room camera. For subtitles we
// need the actual midpoint, and for a punch-in at most five seconds away.
use super::{
    onscreen::Files,
    view::{is_subtitle, is_video, name, source_of, View},
};
use crate::faces::{self, Face};
use edit_core::{Clip, ClipContent, MediaKind, SectionKind};
use serde_json::{json, Value};

fn inset(c: &Clip) -> bool {
    name(c) == "File Viewer" || name(c).starts_with("Photo inset · ")
}
fn area([x, y, r, b]: Face) -> f32 {
    (r - x) * (b - y)
}
fn samples(view: &View, files: &Files, clip: &Clip, at: i64, seconds: i64) -> Option<Vec<Face>> {
    let media = view.media(clip)?;
    if media.kind != MediaKind::Video {
        return None;
    }
    let found = files.get(&media.id)?.faces.as_ref()?;
    let (from, speed) = source_of(clip)?;
    let time = from + view.seconds(at - clip.start) * speed;
    let index = super::view::whole(time * faces::RATE);
    let radius = super::view::whole(seconds as f64 * faces::RATE);
    let (_, seen) = found
        .range(index.saturating_sub(radius)..=index.saturating_add(radius))
        .min_by_key(|(i, _)| i.abs_diff(index))?;
    let (x, y, scale) = View::framing(clip, at - clip.start);
    let mut transform = clip.transform().copied().unwrap_or_default();
    transform.x = x as f32;
    transform.y = y as f32;
    transform.scale = scale as f32;
    Some(
        seen.iter()
            .map(|face| {
                faces::in_frame((media.width, media.height), &transform, view.frame(), face)
            })
            .collect(),
    )
}
pub fn issues(view: &View, files: &Files) -> Vec<Value> {
    if !files
        .values()
        .any(|f| f.faces.as_ref().is_some_and(|m| !m.is_empty()))
    {
        return vec![];
    }
    let mut issues = vec![];
    let (w, h) = view.frame();
    let sections = edit_core::sections(view.project);
    for clip in view.shown() {
        let middle = clip.start + clip.duration / 2;
        let (x, y, scale) = View::framing(clip, clip.duration / 2);
        let spot = (x as f32, y as f32);
        let issue = |kind: &str, fix: &str| json!({"kind":kind,"clip":clip.id,"start":clip.start,"fix":fix});
        if let ClipContent::Text { text, style, .. } = &clip.content {
            let caption = name(clip).starts_with("Caption ·");
            if !caption
                && !(is_subtitle(clip) && style.label.is_some() && view.project.script.is_none())
            {
                continue;
            }
            let Some(frame) = faces::picture_at(view.project, middle) else {
                continue;
            };
            let Some(seen) = samples(view, files, frame, middle, 0) else {
                continue;
            };
            let rect = if caption {
                faces::rect(spot, crate::captions_core::caption_size(text, style), 0.)
            } else {
                faces::rect(
                    spot,
                    faces::subtitle_size(text, style, view.project.settings.height),
                    (44. * h / 1080.) as f32,
                )
            };
            if seen
                .iter()
                .any(|f| faces::overlap(&rect, f) > 0.1 * area(*f))
            {
                issues.push(issue(
                    "text_on_face",
                    if caption {
                        "place_captions"
                    } else {
                        "place_subtitles"
                    },
                ));
            }
        } else if is_video(clip) && inset(clip) {
            if name(clip).contains("black and white") || name(clip).ends_with("· name") {
                continue;
            }
            let Some(media) = view.media(clip) else {
                continue;
            };
            let Some(frame) = view
                .shown()
                .filter(|c| {
                    is_video(c)
                        && !inset(c)
                        && view.level(c) < view.level(clip)
                        && c.start <= middle
                        && middle < c.end()
                        && view.media(c).is_some_and(|m| m.kind == MediaKind::Video)
                })
                .max_by_key(|c| view.level(c))
            else {
                continue;
            };
            let Some(seen) = samples(view, files, frame, middle, 120) else {
                continue;
            };
            let (fit, mw, mh) = view.fit(media);
            let rect = faces::rect(
                spot,
                ((mw * fit * scale) as f32, (mh * fit * scale) as f32),
                0.,
            );
            if seen
                .iter()
                .any(|f| faces::overlap(&rect, f) > 0.25 * area(*f).max(1.))
            {
                issues.push(issue(
                    "picture_on_face",
                    "move the inset to the side away from the face",
                ));
            }
        } else if is_video(clip)
            && view.on_base(clip)
            && sections.parts.iter().any(|s| {
                s.kind == SectionKind::Intro && clip.start >= s.start && clip.start < s.end
            })
        {
            let Some(media) = view.media(clip) else {
                continue;
            };
            let (fit, mw, mh) = view.fit(media);
            if scale < 1.2 * (w / mw).max(h / mh) / fit {
                continue;
            }
            let Some(seen) = samples(view, files, clip, middle, 5) else {
                continue;
            };
            if let Some([left, top, right, bottom]) = seen
                .into_iter()
                .max_by(|a, b| area(*a).total_cmp(&area(*b)))
                .map(|f| f.map(f64::from))
            {
                if left < -w / 2.
                    || right > w / 2.
                    || top < -h / 2.
                    || bottom > h / 2.
                    || (left + right).abs() > 0.72 * w
                    || (top + bottom).abs() > 0.72 * h
                {
                    issues.push(issue(
                        "punch_in_off_face",
                        "centre the punch-in on the face or widen the shot",
                    ));
                }
            }
        }
    }
    issues
}
