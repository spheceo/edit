//! Edit's project model and timeline evaluation.
//!
//! This crate compiles natively (server, export, agent tools) and to WASM
//! (browser preview), so both sides evaluate a frame with exactly the same code.

mod cleaned;
mod eval;
mod model;
pub mod patch;
mod sections;
mod timeline;
mod voice;

pub use cleaned::{inside as clean_inside, through as clean_through, SLACK as CLEAN_SLACK};
pub use eval::*;
pub use model::*;
pub use sections::*;
pub use timeline::*;
pub use voice::*;
