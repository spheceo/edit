//! A vignette (an adjustment's grade darkening the edges) that snaps on or off (vignettes.ts): where no other carries
//! on across its edge, the edge fades. A plan fades each one it adds or changes by itself (`ease_changed`); the audit
//! says what's left (`vignette_snaps`) and the plan's `ease_vignettes` fades them all.

use std::collections::HashSet;

use edit_core::{Clip, ClipContent, Project};
use serde_json::{json, Value};

use super::view::View;

/// A vignette at least this strong is seen.
const LEAST: f32 = 0.2;
/// The fade an edge gets (frames), at most a quarter of the clip.
const FADE: i64 = 12;
/// Clips shorter than this are flashes, not looks.
const SHORTEST: i64 = 8;

struct Edge {
    clip: String,
    into: bool,
    at: i64,
}

fn looks<'a>(view: &View<'a>) -> Vec<&'a Clip> {
    view.shown()
        .filter(|clip| {
            clip.duration >= SHORTEST
                && matches!(&clip.content, ClipContent::Adjustment { grade, .. } if grade.vignette >= LEAST)
        })
        .collect()
}

/// Vignettes laid twice over the same stretch with the same grade: the later copies.
fn doubled(looks: &[&Clip]) -> Vec<String> {
    let mut seen = HashSet::new();
    looks
        .iter()
        .filter(|clip| {
            let ClipContent::Adjustment { grade, blur, .. } = &clip.content else {
                return false;
            };
            let look = serde_json::to_string(&(grade, blur)).unwrap_or_default();
            !seen.insert((clip.start, clip.duration, look))
        })
        .map(|clip| clip.id.clone())
        .collect()
}

fn snaps(view: &View) -> (Vec<Edge>, Vec<String>) {
    let mut looks = looks(view);
    let twice = doubled(&looks);
    looks.retain(|clip| !twice.contains(&clip.id));
    let carried = |frame: i64, own: &str| {
        looks
            .iter()
            .any(|other| other.id != own && other.contains(frame))
    };
    let mut edges = Vec::new();
    for clip in &looks {
        if clip.start > 0 && clip.fade_in <= 1 && !carried(clip.start - 1, &clip.id) {
            edges.push(Edge {
                clip: clip.id.clone(),
                into: true,
                at: clip.start,
            });
        }
        if clip.end() < view.total && clip.fade_out <= 1 && !carried(clip.end(), &clip.id) {
            edges.push(Edge {
                clip: clip.id.clone(),
                into: false,
                at: clip.end(),
            });
        }
    }
    edges.sort_by_key(|edge| edge.at);
    (edges, twice)
}

pub fn issues(view: &View) -> Option<Value> {
    let (edges, twice) = snaps(view);
    let first = edges.first().map(|edge| edge.at);
    if edges.is_empty() && twice.is_empty() {
        return None;
    }
    let mut issue = json!({
        "kind": "vignette_snaps",
        "start": first,
        "count": edges.len(),
        "edges": edges.iter().take(12).map(|edge| edge.at).collect::<Vec<_>>(),
        "fix": "op ease_vignettes fades each in or out (12 frames, a quarter of a short clip) where no other vignette carries on, and removes a vignette laid twice",
    });
    if let Some(fields) = issue.as_object_mut().filter(|_| !twice.is_empty()) {
        fields.insert("doubled".into(), json!(twice));
    }
    Some(issue)
}

fn fade(project: &mut Project, edges: &[Edge]) -> usize {
    let mut eased = 0;
    for edge in edges {
        if let Some(clip) = project.clips.iter_mut().find(|clip| clip.id == edge.clip) {
            let frames = (clip.duration / 4).clamp(2, FADE);
            if edge.into {
                clip.fade_in = frames;
            } else {
                clip.fade_out = frames;
            }
            eased += 1;
        }
    }
    eased
}

/// The plan's own rule: every snapping edge of the vignettes it `changed` fades.
pub fn ease_changed(project: &mut Project, changed: impl Fn(&Clip) -> bool) -> usize {
    let (mut edges, _) = snaps(&View::new(project));
    edges.retain(|edge| project.clip(&edge.clip).is_some_and(&changed));
    fade(project, &edges)
}

/// The plan's `ease_vignettes`: fades every snapping edge (or those in start..end) and drops the copies.
pub fn ease(project: &mut Project, from: Option<i64>, to: Option<i64>) -> Value {
    let twice = doubled(&looks(&View::new(project)));
    project.clips.retain(|clip| !twice.contains(&clip.id));
    let (mut edges, _) = snaps(&View::new(project));
    edges.retain(|edge| {
        from.is_none_or(|from| edge.at >= from) && to.is_none_or(|to| edge.at <= to)
    });
    json!({ "eased": fade(project, &edges), "removed": twice })
}
