//! Edit's pictures of an edit with its coded effects drawn live where their renders aren't of their code yet
//! (effect_frames.ts, #48): an effect is a function of t, so the frame asked is drawn now from its code
//! (`look::draw_frames`, about a second) at the moment of its render's frame the clip shows there, and its PNG takes
//! the render's place for that frame alone; the engine then draws the edit over and under it as it will the render.
//! What can't be drawn here (its code isn't on this computer, its page fails) is said in `Shown::missing`, and the
//! frame is drawn as ever. When the caller already evaluated the scene, use just the graphics it saw.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use edit_core::{ClipContent, MediaKind, Project};
use futures_util::{stream, StreamExt};
use serde::Serialize;

use crate::store::Live;
use crate::App;

/// What a picture shows of the effects not rendered from their code yet.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Shown {
    /// Drawn live from their code, with the timeline frames they're drawn in.
    pub live: Vec<LiveEffect>,
    /// Not drawn: what's under them (or an older render) shows in their place.
    pub missing: Vec<Missing>,
}

#[derive(Clone, Debug, Serialize)]
pub struct LiveEffect {
    pub effect: String,
    pub frames: Vec<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub render: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed: Option<bool>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Missing {
    pub effect: String,
    pub why: String,
}

/// The project to draw each of `frames` from, with each effect not rendered from its code yet drawn live in it (None
/// for a frame that shows none: draw it from the edit as it is), and what was drawn; None altogether when no such
/// effect shows at any of them. Never fails: what couldn't be drawn is said in `Shown::missing`.
pub async fn projects_for(
    app: &Arc<App>,
    live: &Live,
    frames: &[i64],
) -> Option<(Vec<Option<Project>>, Shown)> {
    let project = &live.project;
    let graphics: HashSet<&str> = project
        .media
        .iter()
        .filter(|media| media.effect.is_some())
        .map(|media| media.id.as_str())
        .collect();
    let shows = |clip: &edit_core::Clip| match &clip.content {
        ClipContent::Video { media, .. } => {
            graphics.contains(media.as_str())
                && frames
                    .iter()
                    .any(|frame| *frame >= clip.start && *frame < clip.start + clip.duration)
        }
        _ => false,
    };
    // Nothing of an effect at these frames: nothing read from the effects' folders.
    if graphics.is_empty() || !project.clips.iter().any(shows) {
        return None;
    }
    let visible: HashSet<_> = project
        .clips
        .iter()
        .filter(|clip| shows(clip))
        .filter_map(|clip| clip.media_id())
        .collect();
    projects_for_visible(app, live, frames, |id| visible.contains(id)).await
}

/// An agent look already knows what the renderer sees. A hidden or fully covered graphic
/// should neither fetch files nor draw a frame the person will never see.
pub(crate) async fn projects_for_visible(
    app: &Arc<App>,
    live: &Live,
    frames: &[i64],
    pictured: impl Fn(&str) -> bool,
) -> Option<(Vec<Option<Project>>, Shown)> {
    let project = &live.project;
    let visible: Vec<_> = project
        .media
        .iter()
        .filter(|media| media.effect.is_some() && pictured(&media.id))
        .cloned()
        .collect();
    if visible.is_empty() {
        return None;
    }
    let names: HashSet<_> = visible
        .iter()
        .filter_map(|media| media.effect.clone())
        .collect();
    let lost: HashSet<_> = stream::iter(visible)
        .map(|media| async move {
            crate::effect_cloud::missing_for_look(app, &project.id, &media)
                .await
                .then_some(media.id)
        })
        .buffer_unordered(4)
        .filter_map(std::future::ready)
        .collect()
        .await;
    if !lost.is_empty() {
        super::versions::bring(app, &project.id).await;
    }
    let stale: Vec<super::Needed> = {
        let app = Arc::clone(app);
        let id = project.id.clone();
        tokio::task::spawn_blocking(move || {
            app.effects
                .needed_for(&app.store, &id, |name| names.contains(name))
        })
        .await
        .ok()?
        .into_iter()
        .filter(|effect| !effect.fresh || lost.contains(effect.media.id.as_str()))
        .collect()
    };
    if stale.is_empty() {
        return None;
    }
    let fps = project.fps();
    let by_media: HashMap<&str, &super::Needed> = stale
        .iter()
        .map(|effect| (effect.media.id.as_str(), effect))
        .collect();
    // For each frame, each effect's index of its render shown there.
    let mut swaps: Vec<Vec<(String, String, u64)>> = vec![Vec::new(); frames.len()];
    let mut missing: Vec<Missing> = Vec::new();
    for (at, frame) in frames.iter().enumerate() {
        for clip in &project.clips {
            let ClipContent::Video {
                media,
                source_in,
                speed,
                ..
            } = &clip.content
            else {
                continue;
            };
            if *frame < clip.start || *frame >= clip.start + clip.duration {
                continue;
            }
            let Some(effect) = by_media.get(media.as_str()) else {
                continue;
            };
            let Some(swapped) = swaps.get_mut(at) else {
                continue;
            };
            if swapped.iter().any(|one| one.1 == effect.name) {
                continue;
            }
            if effect.current.is_none() {
                if !missing.iter().any(|one| one.effect == effect.name) {
                    missing.push(Missing {
                        effect: effect.name.clone(),
                        why: "made on another computer, its code not here and its render not made there".to_owned(),
                    });
                }
                continue;
            }
            // The render's frame the engine shows here: the clip's moment of the effect, on its frame.
            let count = (effect.media.duration * fps - 1e-6).ceil().max(1.0);
            let time = source_in + (*frame - clip.start) as f64 / fps * speed;
            let index = (time * fps + 1e-6).floor().clamp(0.0, count - 1.0) as u64;
            swapped.push((media.clone(), effect.name.clone(), index));
        }
    }
    if swaps.iter().all(Vec::is_empty) {
        return (!missing.is_empty()).then(|| {
            (
                vec![None; frames.len()],
                Shown {
                    live: Vec::new(),
                    missing,
                },
            )
        });
    }
    // Each effect's frames drawn, one effect after another (each on its own kept page).
    let mut wanted: Vec<(String, Vec<u64>)> = Vec::new();
    for (_, effect, index) in swaps.iter().flatten() {
        match wanted.iter_mut().find(|one| one.0 == *effect) {
            Some(one) => one.1.push(*index),
            None => wanted.push((effect.clone(), vec![*index])),
        }
    }
    let mut drawn: HashMap<String, HashMap<u64, String>> = HashMap::new();
    for (effect, indexes) in wanted {
        let result = {
            let app = Arc::clone(app);
            let id = project.id.clone();
            let effect = effect.clone();
            tokio::task::spawn_blocking(move || {
                super::look::draw_frames(&app, &id, &effect, &indexes)
            })
            .await
            .map_err(|error| error.to_string())
            .and_then(|result: Result<(String, Vec<(u64, std::path::PathBuf)>), String>| result)
        };
        match result {
            Ok((_, files)) => {
                drawn.insert(
                    effect,
                    files
                        .into_iter()
                        .map(|(index, path)| (index, path.to_string_lossy().into_owned()))
                        .collect(),
                );
            }
            Err(error) => missing.push(Missing {
                effect,
                why: format!(
                    "couldn't be drawn from its code here: {}",
                    super::first_lines(&error)
                ),
            }),
        }
    }
    let (width, height) = (project.settings.width, project.settings.height);
    let mut shown_live: Vec<LiveEffect> = Vec::new();
    let projects: Vec<Option<Project>> = frames
        .iter()
        .zip(&swaps)
        .map(|(frame, swapped)| {
            let mut copy: Option<Project> = None;
            for (media_id, effect, index) in swapped {
                let Some(file) = drawn.get(effect).and_then(|files| files.get(index)) else {
                    continue;
                };
                let edited = copy.get_or_insert_with(|| (**project).clone());
                if let Some(media) = edited.media.iter_mut().find(|media| media.id == *media_id) {
                    media.path.clone_from(file);
                    media.kind = MediaKind::Image;
                    media.width = width;
                    media.height = height;
                    media.has_audio = false;
                    media.effect_key = None;
                    media.stacked_alpha = false;
                    media.cloud = None;
                }
                match shown_live.iter_mut().find(|one| one.effect == *effect) {
                    Some(one) => one.frames.push(*frame),
                    None => shown_live.push(LiveEffect {
                        effect: effect.clone(),
                        frames: vec![*frame],
                        render: None,
                        failed: None,
                    }),
                }
            }
            copy
        })
        .collect();
    for live in &mut shown_live {
        if let Some(current) = stale
            .iter()
            .find(|one| one.name == live.effect)
            .and_then(|one| one.current.as_ref())
        {
            live.render = app
                .effects
                .renders
                .state(&project.id, &live.effect, &current.key);
            live.failed = live
                .render
                .as_ref()
                .map(|state| state.contains("failed") || state.contains("not made yet"));
        }
    }
    missing.retain(|one| !shown_live.iter().any(|live| live.effect == one.effect));
    Some((
        projects,
        Shown {
            live: shown_live,
            missing,
        },
    ))
}

/// What `shown` says to whoever looks at the picture, in a line or two; None when every effect in it is rendered from
/// its code.
pub fn note(shown: &Shown) -> Option<String> {
    let mut lines = Vec::new();
    let names: Vec<_> = shown
        .live
        .iter()
        .filter(|one| one.failed != Some(true))
        .map(|live| {
            if let Some(state) = &live.render {
                format!("{} (its render: {state})", live.effect)
            } else {
                live.effect.clone()
            }
        })
        .collect();
    if !names.is_empty() {
        let one = names.len() == 1;
        lines.push(format!(
            "LIVE: {} drawn now from {} current code, {} done yet: the same page, size and inputs {}, so this is what the export will show.",
            names.join(", "),
            if one { "its" } else { "their" },
            if one { "its render not" } else { "their renders not" },
            if one { "its render draws" } else { "their renders draw" },
        ));
    }
    for item in shown.live.iter().filter(|one| one.failed == Some(true)) {
        lines.push(format!("LIVE: {} drawn now from its current code, but {}. The export can't show it until that's fixed: this picture is what its code draws, not what's rendered.",item.effect,item.render.as_deref().unwrap_or("its render failed")));
    }
    if !shown.missing.is_empty() {
        let one = shown.missing.len() == 1;
        let each: Vec<String> = shown
            .missing
            .iter()
            .map(|missing| format!("{} ({})", missing.effect, missing.why))
            .collect();
        lines.push(format!(
            "NOT DRAWN: {}. This picture shows what's under {} (or an older render) in {} place.",
            each.join("; "),
            if one { "it" } else { "them" },
            if one { "its" } else { "their" },
        ));
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Supersample a sheet cell at most to its original long edge, with a
/// 28-pixel allowance for the sheet composer's token grid.
pub(crate) fn cell_side(width: u32, height: u32, count: usize, budget: u32) -> u32 {
    let long = width.max(height);
    let shape = f64::from(long) / f64::from(width.min(height).max(1));
    let most = (f64::from(budget) * 28. * 28. * shape / count.max(1) as f64).sqrt() + 28.;
    long.min(1988).min(most.ceil() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sheet_cells_cover_the_sheet_without_overshooting_the_source() {
        assert!((360..480).contains(&cell_side(1920, 1080, 12, 1300)));
        assert_eq!(cell_side(1920, 1080, 1, 4784), 1920);
        assert_eq!(cell_side(3840, 2160, 1, 4784), 1988);
    }
    #[test]
    fn live_frames_of_failed_renders_never_promise_the_export_will_show_them() {
        assert!(note(&Shown::default()).is_none());
        let mut shown = Shown {
            live: vec![LiveEffect {
                effect: "court".into(),
                frames: vec![30],
                render: Some("rendering, 12 of 180 frames".into()),
                failed: Some(false),
            }],
            missing: vec![],
        };
        assert!(note(&shown)
            .unwrap()
            .contains("court (its render: rendering, 12 of 180 frames)"));
        let item = shown.live.first_mut().unwrap();
        item.failed = Some(true);
        item.render = Some("its render failed: its page threw".into());
        shown.missing.push(Missing {
            effect: "map".into(),
            why: "no WebGL".into(),
        });
        let line = note(&shown).unwrap();
        assert!(line.contains("court drawn now from its current code, but its render failed"));
        assert!(!line.contains("what the export will show"));
        assert!(line.contains("NOT DRAWN: map (no WebGL)"));
    }
}
