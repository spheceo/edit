//! The Dock's icon while Edit runs: the style picked in Settings (crates/edit-server/src/app_icon.rs), told by the
//! long poll's `icon` (main.rs `follow_focus`). Default is Edit.app's own icon, the live glass of its Assets.car on
//! macOS 26 (icon.icns before), so it's shown by giving the Dock no picture of ours; the other three are their glass
//! rendered on a Mac (assets/brand/glass, scripts/icons.ts `--mac`), set as the application's icon image.
//!
//! Only while Edit runs: Edit.app itself is never changed (a custom icon written into a signed bundle breaks its
//! seal, and with it the Keychain's trust in Edit). Closed, the Dock shows Default.

use std::sync::atomic::{AtomicBool, Ordering};

use objc2::{AllocAnyThread, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSImage};
use objc2_foundation::NSData;
use tauri::AppHandle;

/// The styles other than Default, with their glass (in app_icon.rs `STYLES`' order).
static GLASS: [(&str, &[u8]); 3] = [
    (
        "dark",
        include_bytes!("../../../assets/brand/glass/dark.png"),
    ),
    (
        "light",
        include_bytes!("../../../assets/brand/glass/light.png"),
    ),
    (
        "colour-light",
        include_bytes!("../../../assets/brand/glass/colour-light.png"),
    ),
];

/// Whether a picture of ours is in the Dock (Default at start leaves the app's own untouched: a source build's is
/// Tauri's).
static SET: AtomicBool = AtomicBool::new(false);

/// Shows `style` in the Dock, on the main thread.
pub fn show(handle: &AppHandle, style: &str) {
    let picture = GLASS
        .iter()
        .find(|(name, _)| *name == style)
        .map(|(_, bytes)| *bytes);
    if picture.is_none() && !SET.load(Ordering::SeqCst) {
        return;
    }
    let _ = handle.run_on_main_thread(move || {
        let Some(main) = MainThreadMarker::new() else {
            return;
        };
        let image = picture.and_then(|bytes| {
            let data = NSData::with_bytes(bytes);
            NSImage::initWithData(NSImage::alloc(), &data)
        });
        let app = NSApplication::sharedApplication(main);
        // SAFETY: on the main thread, with an image we own (or none: the bundle's icon again).
        unsafe { app.setApplicationIconImage(image.as_deref()) };
        SET.store(image.is_some(), Ordering::SeqCst);
    });
}
