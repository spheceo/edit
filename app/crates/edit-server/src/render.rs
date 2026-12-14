//! Frames for the UI and agents, drawn by the engine in this process
//! (`edit_engine::render::FrameRenderer`): started the first time a frame is
//! asked for, on a thread of its own that lets go of the GPU when idle.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use edit_engine::render::FrameRenderer;

pub struct Frames {
    cache: PathBuf,
    renderer: OnceLock<Arc<FrameRenderer>>,
}

impl Frames {
    pub fn new(cache: PathBuf) -> Self {
        Self {
            cache,
            renderer: OnceLock::new(),
        }
    }

    pub fn renderer(&self) -> Arc<FrameRenderer> {
        Arc::clone(
            self.renderer
                .get_or_init(|| FrameRenderer::start(self.cache.clone())),
        )
    }

    /// The renderer's thread ends (the server is quitting).
    pub fn stop(&self) {
        if let Some(renderer) = self.renderer.get() {
            renderer.stop();
        }
    }
}
