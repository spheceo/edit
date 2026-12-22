//! Edit in the menu bar, as picked in Settings (crates/edit-server/src/show_in.rs), told by the long poll's `show`
//! (main.rs `follow_focus`): in the Dock, in the menu bar, or both.
//!
//! With the icon in the menu bar, closing the window leaves this program running with only the icon: the page and its
//! preview are let go of (so it costs next to nothing on a computer that only serves), and the Dock's tile goes until
//! the window is opened again, onto the page it was on. Its menu is Open Edit and Quit Edit (the same as Cmd-Q).
//! `--background` starts it like that, with no window: the server's login service does, when it's picked.
//!
//! Picked `menu-bar`, Edit is never in the Dock (activation policy accessory), its window open or not.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSMenu};
use tauri::menu::MenuBuilder;
use tauri::tray::TrayIconBuilder;
use tauri::{ActivationPolicy, AppHandle, Manager, Url};

const TRAY: &str = "edit";

/// Where Edit shows, and what opening its window again needs.
pub struct Place {
    show: Mutex<String>,
    /// The page the window was on as it closed, or the one it opens on.
    page: Mutex<Url>,
    /// The server is the login service's: without the icon or a window, nothing here is needed.
    host: bool,
    leaving: Arc<AtomicBool>,
    /// The window is being closed (its preview taken down first).
    closing: AtomicBool,
    /// Asked for again while it was: opened anew once it's gone.
    again: AtomicBool,
}

impl Place {
    pub fn new(show: &str, page: Url, host: bool, leaving: Arc<AtomicBool>) -> Self {
        Self {
            show: Mutex::new(show.to_owned()),
            page: Mutex::new(page),
            host,
            leaving,
            closing: AtomicBool::new(false),
            again: AtomicBool::new(false),
        }
    }

    fn picked(&self) -> String {
        self.show
            .lock()
            .map_or_else(|_| "dock".to_owned(), |show| show.clone())
    }

    /// Whether the window is on its way out, noting that it's wanted again.
    pub fn wanted_again(&self) -> bool {
        let closing = self.closing.load(Ordering::SeqCst);
        if closing {
            self.again.store(true, Ordering::SeqCst);
        }
        closing
    }

    pub fn page(&self) -> Option<Url> {
        self.page.lock().ok().map(|page| page.clone())
    }

    pub fn set_page(&self, page: Url) {
        if let Ok(mut held) = self.page.lock() {
            *held = page;
        }
    }
}

/// Whether the icon is picked for the menu bar, so Edit goes on with its window closed.
pub fn stays(handle: &AppHandle) -> bool {
    in_menu_bar(&handle.state::<Place>().picked())
}

pub fn in_menu_bar(show: &str) -> bool {
    matches!(show, "both" | "menu-bar")
}

/// Whether Edit has a Dock tile: never when it's only in the menu bar, and in both only while its window is open.
fn in_dock(show: &str, window: bool) -> bool {
    match show {
        "menu-bar" => false,
        "both" => window,
        _ => true,
    }
}

/// The Dock's tile there or not, for a window that's open (or opening) or not. On the main thread.
pub fn dock(handle: &AppHandle, window: bool) {
    let tile = in_dock(&handle.state::<Place>().picked(), window);
    let had = has_tile();
    let _ = handle.set_activation_policy(if tile {
        ActivationPolicy::Regular
    } else {
        ActivationPolicy::Accessory
    });
    if tile && !had {
        own_menus();
    }
}

/// Whether macOS has this program as an ordinary app, with a Dock tile and menus of its own.
fn has_tile() -> bool {
    MainThreadMarker::new().is_none_or(|main| {
        NSApplication::sharedApplication(main).activationPolicy()
            == NSApplicationActivationPolicy::Regular
    })
}

/// Edit's own menus at the top of the screen. macOS draws them as an app comes to the front, so one that was in front
/// already as it got its Dock tile kept the last app's there until it was left and come back to. Hiding the bar and
/// showing it again, in one go, draws it anew without taking the keyboard from anything.
fn own_menus() {
    if let Some(main) = MainThreadMarker::new() {
        NSMenu::setMenuBarVisible(false, main);
        NSMenu::setMenuBarVisible(true, main);
    }
}

/// Edit shown where `show` says from now on.
pub fn pick(handle: &AppHandle, show: &str) {
    if let Ok(mut held) = handle.state::<Place>().show.lock() {
        show.clone_into(&mut held);
    }
    let here = handle.clone();
    let _ = handle.run_on_main_thread(move || {
        let place = here.state::<Place>();
        let window = here.get_webview_window("main");
        if stays(&here) {
            icon(&here);
            dock(&here, window.is_some());
            // A change of policy puts the app behind the others.
            if let Some(window) = window.filter(|window| window.is_visible().unwrap_or(false)) {
                let _ = window.set_focus();
            }
            return;
        }
        here.remove_tray_by_id(TRAY);
        if window.is_none() && place.host {
            // Only the icon was left of this program, and it's gone: the login service serves on.
            place.leaving.store(true, Ordering::SeqCst);
            here.exit(0);
            return;
        }
        dock(&here, true);
        crate::bring_forward(&here);
    });
}

/// The icon in the menu bar, once. On the main thread.
pub fn icon(handle: &AppHandle) {
    if handle.tray_by_id(TRAY).is_some() {
        return;
    }
    let made = MenuBuilder::new(handle)
        .text("open", "Open Edit")
        .separator()
        .text("quit", "Quit Edit")
        .build()
        .and_then(|menu| {
            TrayIconBuilder::with_id(TRAY)
                .icon(tauri::include_image!("icons/menu-bar.png"))
                .icon_as_template(true)
                .tooltip("Edit")
                .menu(&menu)
                .on_menu_event(|handle, event| match event.id().as_ref() {
                    "open" => crate::bring_forward(handle),
                    "quit" => handle.exit(0),
                    _ => {}
                })
                .build(handle)
        });
    if let Err(error) = made {
        eprintln!("edit: couldn't put Edit in the menu bar: {error}");
    }
}

/// Closes the window and leaves the icon: its preview's player stopped first, then the page let go of.
pub fn close(handle: &AppHandle) {
    let place = handle.state::<Place>();
    let Some(window) = handle.get_webview_window("main") else {
        return;
    };
    if place.closing.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Ok(page) = window.url() {
        place.set_page(page);
    }
    // Gone at once to the person; what's behind it a moment after.
    let _ = window.hide();
    dock(handle, false);
    let handle = handle.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = crate::preview::preview_close(window.clone(), handle.state()).await {
            eprintln!("edit: the preview, closing the window: {error}");
        }
        let _ = window.destroy();
        // Gone from the app only once the main thread has let go of it: opened again before that, nothing opened.
        let since = std::time::Instant::now();
        while handle.get_webview_window("main").is_some() && since.elapsed().as_secs() < 5 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let place = handle.state::<Place>();
        place.closing.store(false, Ordering::SeqCst);
        if place.again.swap(false, Ordering::SeqCst) {
            crate::bring_forward(&handle);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_is_always_somewhere() {
        for (show, open, closed) in [
            ("dock", true, true),
            ("both", true, false),
            ("menu-bar", false, false),
            ("none", true, true),
        ] {
            assert_eq!(in_dock(show, true), open, "{show}, its window open");
            assert_eq!(in_dock(show, false), closed, "{show}, its window closed");
            assert!(in_dock(show, false) || in_menu_bar(show), "{show}");
        }
    }
}
