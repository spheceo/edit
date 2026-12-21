//! Each command's own module, as cli.ts has a `cli_<name>.ts` for each (dispatch.rs routes to them).

pub mod act;
pub mod agents;
pub mod cache;
pub mod captions;
pub mod card;
pub mod clean;
pub mod clips;
pub mod devices;
pub mod done;
pub mod feed;
pub mod feedback;
pub mod footage;
pub mod host;
pub mod make;
pub mod misc;
pub mod new;
pub mod program;
pub mod review;
pub mod script;
pub mod teaching;
pub mod thumbs;
pub mod tool;
pub mod trace;
mod transfer;
