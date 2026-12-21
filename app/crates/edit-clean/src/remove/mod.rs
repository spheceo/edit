//! Explicit hand boxes, tracked marks and user-selected fills. Automatic repair lives in overlays.

pub mod plan;
pub mod smooth;
mod tracked;

pub use plan::{
    parse_custom_region, parse_override, parse_range_override, parse_time, ComputeDevice,
    CustomRegion, Method, RemovePlan, SmoothOptions, TimeRangeOverride,
};
pub use smooth::{
    smooth_fill_region, smooth_fill_temporal, texture_fill_region, texture_fill_temporal,
    SmoothQueue, SmoothRemover,
};
pub use tracked::TrackedMark;
