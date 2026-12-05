//! Removing overlays. Each kind of overlay has its own method, in its own module:
//!
//! - `overlay`: logos and watermarks that stay put for the whole video. See-through ones are
//!   undone with math; solid ones are filled from the pixels around them.
//! - `subtitles`: text that comes and goes, on a static camera. Filled from the scene just
//!   before and just after it, lined up with how things moved; `subtitles::plate` finds the
//!   solid box some sit on.
//! - `smooth`: instant pure-math feathered smooth fill (pull-push pyramid + temporal
//!   stabilization) for moving/daylight scenes where view borrowing or neural inpainting isn't
//!   wanted.
//! - `still`: what `Method::Auto` tries first: the real scene kept from before an overlay came on,
//!   or a fill made once and reused while the shot holds still.
//! - `plan`: shared removal strategy types (`Method`, `SmoothOptions`, `TimeRangeOverride`,
//!   `RemovePlan`) used identically by the SDK and CLI.
//! - `tracked`: a see-through mark that moves, under hand boxes: learned across them and undone.
//! - `fill`: ways to fill a hole, shared by the methods above.

mod fill;
mod overlay;
pub mod plan;
pub mod smooth;
pub(crate) mod still;
mod subtitles;
mod tracked;

pub use overlay::Remover;
pub use plan::{
    parse_custom_region, parse_override, parse_range_override, parse_time, ComputeDevice,
    CustomRegion, Method, RemovePlan, SmoothOptions, TimeRangeOverride,
};
pub use smooth::{
    smooth_fill_region, smooth_fill_temporal, texture_fill_region, texture_fill_temporal,
    SmoothQueue, SmoothRemover,
};
pub use subtitles::Subtitles;
pub use tracked::TrackedMark;
