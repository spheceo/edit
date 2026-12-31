//! Edit's native engine: the work that stays in Rust whoever serves the
//! editor. Frame renders and exports (`render`, `export`, `mix`), probing and
//! preview making (`media`), sound measurement (`loudness`), tracking
//! (`track`, `motion`), gunfire (`gunfire`), face detection (`faces`), redaction checks
//! (`censor`), camera angles (`seats`), the desktop profile's pictures
//! (`desktop`) and, on macOS, AVFoundation/ImageIO/Vision (`mac_media`).
//!
//! It knows nothing of the server: no store, no events, no HTTP. The host
//! says where FFmpeg, the cache and the media folders are (`util`) and takes
//! its log lines (`log`). Its host is the native addon (`crates/edit-native`)
//! under the Bun server.

#[cfg(any(target_os = "macos", test))]
mod behind;
pub mod censor;
pub mod chunks;
pub mod clean;
pub(crate) mod cpu_compose;
pub mod effect;
pub mod excerpts;
pub mod export;
#[cfg(not(target_os = "macos"))]
pub mod face_model;
pub mod faces;
pub mod fast_effect;
pub mod find_sound;
pub mod gpu;
pub mod growing;
pub mod gunfire;
pub mod lanes;
pub mod log;
pub mod loudness;
#[cfg(target_os = "macos")]
pub mod mac_media;
pub mod master_encode;
pub mod media;
pub mod mix;
pub mod motion;
mod nut;
pub mod pcm;
pub mod pipe_writer;
#[cfg(target_os = "macos")]
pub mod player;
#[cfg(any(target_os = "macos", test))]
mod preroll;
pub mod probe;
pub mod render;
mod samples;
pub mod screen_text;
pub mod seats;
pub mod sheet;
pub mod tempo;
#[cfg(not(target_os = "macos"))]
pub mod text_model;
pub mod track;
pub mod twin;
pub mod util;
