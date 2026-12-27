//! Where Edit shows on this computer: in the Dock, in the menu bar, or both (Sphe, Dec 22: for the computers that only
//! serve). One choice, so it can never be in neither. Kept on this computer in `<home>/show_in.json`, not the account.
//!
//!   GET /api/show-in   {show_in}
//!   PUT /api/show-in   {show_in: dock | both | menu-bar} → {show_in}: shown at once
//!
//! On a Mac the icon is the window program's (crates/edit-window/src/menu_bar.rs), told by its long poll (window.rs
//! `show`). With the icon on, closing the window leaves that program running with just the icon. An Edit that started
//! at login (host mode) has no such program yet, so the server opens it, with no window (`--background`).
//!
//! On Linux there's no Dock: anything but `dock` puts the icon in the desktop's tray (StatusNotifierItem over D-Bus,
//! ksni), and it's this server's own. A desktop with no tray shows nothing; one that starts later gets the icon then.

use crate::fields::Fields as _;
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::http::body::Body;
use crate::http::error::{bad, ApiResult};
use crate::App;

/// The places, the first as Edit comes.
pub const PLACES: [&str; 3] = ["dock", "both", "menu-bar"];
pub const DEFAULT: &str = PLACES[0];

/// `name` as one of the places, if it is one.
pub fn place(name: &str) -> Option<&'static str> {
    PLACES.iter().copied().find(|one| *one == name)
}

/// Whether `place` has the icon in the menu bar (Linux: the tray).
pub fn in_menu_bar(place: &str) -> bool {
    place != DEFAULT
}

/// The place picked on this computer.
pub fn read(home: &Path) -> &'static str {
    std::fs::read(home.join("show_in.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| value.string("show_in").and_then(place))
        .unwrap_or(DEFAULT)
}

fn write(home: &Path, place: &str) -> Result<(), String> {
    let path = home.join("show_in.json");
    std::fs::create_dir_all(home)
        .and_then(|()| std::fs::write(&path, format!("{}\n", json!({ "show_in": place }))))
        .map_err(|error| format!("{}: {error}", path.display()))
}

pub fn routes() -> Router<Arc<App>> {
    Router::new().route("/api/show-in", get(current).put(pick))
}

async fn current(State(app): State<Arc<App>>) -> Response {
    Json(json!({ "show_in": read(app.store.home()) })).into_response()
}

async fn pick(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let body = Body::read(request).await?;
    let place = set(&app, &body.string("show_in")?.unwrap_or_default())?;
    Ok(Json(json!({ "show_in": place })).into_response())
}

/// Keeps `asked` and shows Edit there now.
pub fn set(app: &Arc<App>, asked: &str) -> ApiResult<&'static str> {
    let place =
        place(asked).ok_or_else(|| bad(format!("show_in is one of {}", PLACES.join(", "))))?;
    write(app.store.home(), place).map_err(bad)?;
    app.platform.window.set_show(place);
    tokio::spawn(show(Arc::downgrade(app)));
    Ok(place)
}

/// How long after the server starts, or the choice changes, the icon is looked for: a login is still bringing its
/// desktop up, and a window opening of its own accord has it already.
const LOOKS: [Duration; 3] = [
    Duration::from_secs(4),
    Duration::from_secs(26),
    Duration::from_secs(90),
];

/// Opens Edit.app as only its icon, onto this server: its home said, or it would be the icon of `~/.edit`'s Edit.
#[cfg_attr(target_os = "linux", allow(dead_code))]
fn icon_command(bundle: &Path, home: &Path, port: u16) -> Vec<String> {
    let (bundle, home, port) = (
        bundle.to_string_lossy(),
        home.to_string_lossy(),
        port.to_string(),
    );
    [
        "/usr/bin/open",
        "-n",
        "-g",
        &bundle,
        "--args",
        "--background",
        "--home",
        &home,
        "--port",
        &port,
    ]
    .map(str::to_owned)
    .to_vec()
}

/// Puts the icon where it was picked to be. Ends by itself.
pub async fn show(app: Weak<App>) {
    #[cfg(target_os = "linux")]
    {
        let Some(app) = app.upgrade() else { return };
        tray::keep(&app).await;
    }
    #[cfg(not(target_os = "linux"))]
    for wait in LOOKS {
        tokio::time::sleep(wait).await;
        let Some(app) = app.upgrade() else { return };
        // The window's program is there: its poll carries the choice.
        if app.platform.window.attached() || !in_menu_bar(read(app.store.home())) {
            return;
        }
        // Only for the Edit a login starts. One run in a terminal, or a test's, stays out of the menu bar.
        if !std::env::args_os().any(|arg| arg == "--service") {
            return;
        }
        if let Some(bundle) = crate::update::running_bundle() {
            let open = icon_command(&bundle, app.store.home(), app.port());
            let _ = tokio::task::spawn_blocking(move || {
                crate::process::run(&open, Duration::from_secs(20))
            })
            .await;
        }
    }
    #[cfg(target_os = "linux")]
    let _ = LOOKS;
}

#[cfg(target_os = "linux")]
mod tray {
    use std::sync::{Arc, Weak};

    use ksni::menu::StandardItem;
    use ksni::{Handle, MenuItem, ToolTip, Tray, TrayMethods as _};

    use crate::App;

    static HELD: tokio::sync::Mutex<Option<Handle<Icon>>> = tokio::sync::Mutex::const_new(None);

    /// The mark, white on nothing (scripts/icons.ts), as the raw ARGB the tray takes.
    static MARK: &[u8] = include_bytes!("../../../assets/brand/linux/tray.png");

    /// The mark as the tray takes it. White, so its colours are its opacity's.
    pub(super) fn mark() -> Option<ksni::Icon> {
        let mut reader = png::Decoder::new(std::io::Cursor::new(MARK))
            .read_info()
            .ok()?;
        let mut data = vec![0; reader.output_buffer_size()?];
        let shape = reader.next_frame(&mut data).ok()?;
        if shape.color_type != png::ColorType::Rgba || shape.bit_depth != png::BitDepth::Eight {
            return None;
        }
        // RGBA to ARGB.
        for pixel in data.as_chunks_mut::<4>().0 {
            pixel.rotate_right(1);
        }
        Some(ksni::Icon {
            width: i32::try_from(shape.width).ok()?,
            height: i32::try_from(shape.height).ok()?,
            data,
        })
    }

    pub struct Icon(Weak<App>);

    impl Icon {
        /// Edit's window: forward if it's open, else opened as the desktop's launcher does.
        fn open(&self) {
            let Some(app) = self.0.upgrade() else { return };
            if app.platform.window.show_desktop("") {
                return;
            }
            let Some(edit) = crate::launcher::command() else {
                return;
            };
            let port = app.port().to_string();
            let opened = std::process::Command::new(edit)
                .args(["app", "--home"])
                .arg(app.store.home())
                .args(["--port", &port])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
            match opened {
                // Waited for on a thread of its own, so it's reaped.
                Ok(mut child) => {
                    std::thread::spawn(move || child.wait());
                }
                Err(error) => crate::diag::warn("app", &format!("opening Edit's window: {error}")),
            }
        }

        fn quit(&self) {
            if let Some(app) = self.0.upgrade() {
                crate::diag::info("edit", "asked to stop (Quit in the tray)");
                app.platform.window.quit();
                app.platform.ask_stop("somebody quit Edit from the tray");
            }
        }
    }

    impl Tray for Icon {
        fn id(&self) -> String {
            "edit".to_owned()
        }

        fn title(&self) -> String {
            "Edit".to_owned()
        }

        fn tool_tip(&self) -> ToolTip {
            ToolTip {
                title: "Edit".to_owned(),
                ..ToolTip::default()
            }
        }

        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            mark().into_iter().collect()
        }

        fn activate(&mut self, _x: i32, _y: i32) {
            self.open();
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            vec![
                StandardItem {
                    label: "Open Edit".to_owned(),
                    activate: Box::new(|icon: &mut Self| icon.open()),
                    ..StandardItem::default()
                }
                .into(),
                StandardItem {
                    label: "Quit Edit".to_owned(),
                    activate: Box::new(|icon: &mut Self| icon.quit()),
                    ..StandardItem::default()
                }
                .into(),
            ]
        }
    }

    /// The icon in the tray, or out of it, as it's picked.
    pub async fn keep(app: &Arc<App>) {
        let mut held = HELD.lock().await;
        if !super::in_menu_bar(super::read(app.store.home())) {
            if let Some(icon) = held.take() {
                icon.shutdown().await;
            }
            return;
        }
        if held.as_ref().is_some_and(|icon| !icon.is_closed()) {
            return;
        }
        // The desktop's tray may start after Edit does, at a login: the icon goes in when it's there.
        match Icon(Arc::downgrade(app))
            .assume_sni_available(true)
            .spawn()
            .await
        {
            Ok(icon) => *held = Some(icon),
            Err(error) => crate::diag::info("app", &format!("no tray to put Edit in: {error}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_is_kept_and_anything_else_reads_as_the_dock() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(read(home.path()), "dock");
        write(home.path(), "menu-bar").unwrap();
        assert_eq!(read(home.path()), "menu-bar");
        std::fs::write(
            home.path().join("show_in.json"),
            "{\"show_in\":\"nowhere\"}",
        )
        .unwrap();
        assert_eq!(read(home.path()), "dock");
        #[cfg(target_os = "linux")]
        {
            let icon = tray::mark().unwrap();
            assert_eq!((icon.width, icon.height), (64, 64));
            assert_eq!(icon.data.len(), 64 * 64 * 4);
            assert!(icon.data.as_chunks::<4>().0.contains(&[255; 4]));
        }
        assert!(in_menu_bar("both") && in_menu_bar("menu-bar") && !in_menu_bar("dock"));
    }

    /// Without its home, a login's icon for another home's Edit opened onto `~/.edit`'s.
    #[test]
    fn the_icon_a_login_opens_is_its_own_homes() {
        let said = icon_command(
            Path::new("/Applications/Edit.app"),
            Path::new("/tmp/other home"),
            7711,
        );
        let args: Vec<&str> = said.iter().map(String::as_str).collect();
        assert_eq!(
            args.get(3..),
            Some(
                [
                    "/Applications/Edit.app",
                    "--args",
                    "--background",
                    "--home",
                    "/tmp/other home",
                    "--port",
                    "7711"
                ]
                .as_slice()
            )
        );
    }
}
