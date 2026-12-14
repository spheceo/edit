//! Text and card effects drawn by Edit's compositor, not a browser
//! (`edit_engine::fast_effect`): rendered on the addon's pool and streamed
//! into FFmpeg as the same video an effect page's render is.

use std::path::Path;

use edit_engine::fast_effect::{self, FastEffect};
use napi_derive::napi;

/// What a fast effect's render took.
#[napi(object)]
pub struct FastEffectRendered {
    pub frames: i64,
    /// Seconds, start to finish (encoding included).
    pub seconds: f64,
    /// See-through, so stacked (`Media::stacked_alpha`).
    pub stacked: bool,
}

/// Renders `spec` (a fast effect's JSON: fast_effect.rs) into `out`, an MP4;
/// `hardware` is the video hardware's encoder and its options (tools.ts
/// `hardwareH264`), else libx264. `onProgress` hears 0–1.
#[napi(
    ts_args_type = "spec: string, out: string, hardware?: string[] | null, onProgress?: ((progress: number) => void) | null"
)]
pub async fn render_fast_effect(
    spec: String,
    out: String,
    hardware: Option<Vec<String>>,
    on_progress: Option<crate::Progress>,
) -> napi::Result<FastEffectRendered> {
    crate::blocking("rendering a fast effect", move || {
        let effect = FastEffect::parse(&spec)?;
        let mut renderer = edit_engine::render::new_renderer(effect.width, effect.height)?;
        let rendered = fast_effect::render_to(
            &effect,
            &mut renderer,
            Path::new(&out),
            hardware.as_deref(),
            |share| {
                if let Some(progress) = &on_progress {
                    crate::report(progress, share);
                }
            },
        )?;
        Ok(FastEffectRendered {
            frames: rendered.frames as i64,
            seconds: rendered.seconds,
            stacked: rendered.stacked,
        })
    })
    .await
}
