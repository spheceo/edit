//! Frames for the UI and agents, drawn by the engine in this process
//! (`edit_engine::render::FrameRenderer`): started the first time a frame is
//! asked for, on a thread of its own that lets go of the GPU when idle.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use edit_engine::render::FrameRenderer;

pub struct Frames {
    cache: PathBuf,
    // A stop before the first frame leaves the cell set to None, so a late request can't start a thread.
    renderer: OnceLock<Option<Arc<FrameRenderer>>>,
}

impl Frames {
    pub fn new(cache: PathBuf) -> Self {
        Self {
            cache,
            renderer: OnceLock::new(),
        }
    }

    pub fn renderer(&self) -> Result<Arc<FrameRenderer>, String> {
        self.renderer
            .get_or_init(|| Some(FrameRenderer::start(self.cache.clone())))
            .clone()
            .ok_or_else(|| "renderer stopped".to_owned())
    }

    /// The renderer's thread ends (the server is quitting), its GPU let go before this returns (blocking).
    pub fn stop(&self) {
        if let Some(renderer) = self.renderer.get_or_init(|| None) {
            renderer.stop();
        }
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Frames `frames` of `live` as its export draws them, at most `max` px on the long side (0: the edit's own size):
/// each coded effect whose render isn't of its code yet drawn live from its code in it (effects/live.rs, #48), as ever
/// where that can't be. Whether any was drawn live (its code changes without the project's version).
pub async fn frames_with_effects(
    app: &Arc<crate::App>,
    live: &crate::store::Live,
    frames: Vec<i64>,
    max: u32,
) -> Result<(Vec<edit_engine::render::RgbaImage>, bool), String> {
    crate::cloud_media::restore_stills(app, &live.project).await;
    let renderer = app.frames.renderer()?;
    let Some((projects, shown)) = crate::effects::live::projects_for(app, live, &frames).await
    else {
        return Ok((
            renderer
                .render((*live.project).clone(), frames, max)
                .await?,
            false,
        ));
    };
    let mut images = Vec::with_capacity(frames.len());
    for (frame, project) in frames.iter().zip(projects) {
        let project = project.unwrap_or_else(|| (*live.project).clone());
        images.extend(renderer.render(project, vec![*frame], max).await?);
    }
    Ok((images, !shown.live.is_empty()))
}
