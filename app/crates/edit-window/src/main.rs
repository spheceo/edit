//! Edit's desktop window: a native webview (Tauri) onto Edit's server, so the
//! UI, REST, websocket and MCP all work exactly as in a browser. Since S10
//! (MIGRATION.md) the server runs inside this program (src/serving.rs), and
//! this binary is also the server program on a Mac: `edit-window serve …`
//! (and `cloud`, `update`, `support`, `--version`) are edit-server's commands
//! (crates/edit-server/src/commands.rs), which the slim `edit` hands here.
//!
//! - No `--url`: Edit.app opened from Finder, or `edit app`. The server is
//!   started inside this process on the port (7700 unless `--port`) and home
//!   (`--home`, `--dev`, else `EDIT_HOME` or `~/.edit`), unless Edit is already
//!   serving that home. An unrelated listener gets a separate port. It's stopped
//!   in place on Quit (its cloud projects pushed and their locks let go).
//!   `edit stop` stops it and the window closes with it; an update it
//!   installed opens the app again on the new build, onto the same page.
//! - `--url <url>`: a window onto a server elsewhere (a dev server, a remote
//!   one). It quits when its stdin closes, so whatever started it can end it.
//!
//! Quitting leaves nothing of Edit.app running (Nov 4, Sphe on macOS 27: Edit
//! stayed in the Dock as "running in background" after Quit and had to be
//! stopped again). An older Edit.app's server (`Resources/edit serve`, a
//! process of its own) found on the port is taken over and stopped on quit
//! too, instead of reused forever.
//!
//! A window older than its server opens itself again (a server of its own
//! that isn't inside it: one taken over, or the login service's). An update
//! replaces Edit.app and execs that server into the new build, and the
//! window stayed the old binary until Edit was reopened (nightly-76 on Sphe's
//! M4, Nov 16). The window learns its build from its own server's first
//! answer, sends it with the long poll once it's quiet, and told `relaunch`
//! (apps/server/src/window_focus.ts) opens its bundle again at the same path
//! (the new one), onto the same page, letting go of the server for the new
//! window to take over (`leftover_server`). Opened again for a build, it
//! never is again for that build.
//!
//! Host mode (`edit host on`, apps/server/src/host.ts): Edit's server is a
//! login LaunchAgent, and the window only attaches to it. Opened with nothing
//! serving, it asks launchd to start the service (its own server only if that
//! fails); it never takes over or restarts the service's. Closing the window
//! quits this program, so Edit leaves the Dock while the server keeps serving;
//! Quit (Cmd-Q, the Dock's Quit) asks the server to stop too, which exits
//! cleanly and so isn't started again until the next login or `edit start`.
//! Start at login switched on while the window serves: the service waits for
//! this server to go, so Quit asks again whether it's on and stops both.
//! Either way the server can say `quit` (`edit stop`): the window closes and
//! leaves the server, which is stopping itself. `open` (`edit open`) shows a
//! page in front, as a notice's click does.
//!
//! In the menu bar, when that's picked in Settings (src/menu_bar.rs): closing the window then leaves this program
//! with only its icon there. `--background` opens it like that, with no window (the login service does).
//!
//! One window per home (src/single.rs): opened again while one is open, Edit
//! brings that one forward and goes before it's a window. A window opening
//! the new build after an update or a relaunch waits for the old one to let
//! go, and the old one lets go as it opens it and is gone within
//! `EXIT_WITHIN` even if its exit stalls.
//!
//! In the Dock only once it holds its home: Edit.app starts every process as
//! a UI element (`LSUIElement` in Info.plist: no tile, no menu bar), and tao
//! makes this one an ordinary app (activation policy regular, then activated,
//! the window made after and ordered front) as it finishes launching, in
//! `run`, which a home's window reaches only after `single::claim`, the
//! first thing `main` does (before the login shell's environment), so a
//! second Edit is gone in milliseconds. Only `menu_bar` sets the policy
//! after: nothing does before `claim` (AppKit isn't touched until `run`), and
//! the closed window in host mode leaves the Dock by quitting. The picked icon is put
//! in the Dock as the app starts (`dock_icon`), not at the server's answer.
//! Not `LSMultipleInstancesProhibited`: that's one instance across the Mac's
//! user sessions, not within one, and a hand-over needs two for a moment.
//! `edit-window serve` and the helpers in Resources never become apps
//! (edit-webkit sets itself prohibited).

#[cfg(target_os = "macos")]
mod dock_icon;
#[cfg(target_os = "macos")]
mod events;
#[cfg(target_os = "macos")]
mod menu_bar;
#[cfg(target_os = "macos")]
mod notices;
#[cfg(target_os = "macos")]
mod preview;
mod serving;
mod single;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Manager, RunEvent, Url, WebviewUrl, WebviewWindowBuilder};

use edit_server::config::DEFAULT_PORT;

fn fail(message: &str) -> ! {
    eprintln!("edit: {message}");
    std::process::exit(2);
}

fn main() -> ExitCode {
    #[cfg(target_os = "macos")]
    if let Some(exit) = edit_engine::util::media_guard_main() {
        return exit;
    }
    if let Err(why) = edit_server::package::load() {
        eprintln!("edit: {why}");
        return std::process::ExitCode::FAILURE;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The server program's own commands (`edit serve`, `edit update` … hand them here on a Mac).
    if args
        .first()
        .is_some_and(|first| edit_server::commands::COMMANDS.contains(&first.as_str()))
    {
        return edit_server::commands::main(args);
    }
    #[cfg(target_os = "macos")]
    if let Err(error) = edit_engine::util::start_media_guard() {
        eprintln!("edit: couldn't start the media process guard: {error}");
        return ExitCode::FAILURE;
    }
    let flag = |name: &str| {
        args.iter()
            .position(|arg| arg == name)
            .and_then(|index| args.get(index + 1))
            .cloned()
    };
    if let Some(url) = flag("--url") {
        run(&url, None, true, None, false, None, "none", None);
    }
    let port = flag("--port")
        .map(|port| {
            port.parse()
                .unwrap_or_else(|_| fail("--port must be a number"))
        })
        .unwrap_or(DEFAULT_PORT);
    let home = match flag("--home") {
        Some(home) => edit_server::files::expand_home(&home),
        None if args.iter().any(|arg| arg == "--dev") => edit_server::config::dev_home(),
        None => edit_server::config::default_home(),
    };
    // The home for everything in this process that looks for it (the server's token, below), before any thread.
    std::env::set_var("EDIT_HOME", &home);
    // One window per home: one open already is brought forward instead, and this program goes before it's a window.
    let replacing = args.iter().any(|arg| arg == "--replacing") || flag("--relaunched").is_some();
    let asked_page = flag("--page").and_then(|page| single::page_path(&page));
    let background = args.iter().any(|arg| arg == "--background");
    // Only the icon was asked for (a login), and an Edit that's open has it: nobody asked for its window.
    if background && !replacing && single::taken(&home) {
        return ExitCode::SUCCESS;
    }
    // First, before anything slow (the login shell below): a second Edit is gone at once.
    let Some(held) = single::claim(&home, asked_page.as_deref(), replacing) else {
        eprintln!("edit: Edit is already open for {}", home.display());
        return ExitCode::SUCCESS;
    };
    // Opened from Finder: the login shell's PATH and keys for the server inside, before any thread starts (it takes
    // none of the home's: `home` above stands).
    edit_server::config::adopt_shell_env(&home);
    // Host mode (the home's login service) serves, started now if it isn't; the window is only its window.
    let host = host_mode(&home);
    let served = if host {
        service_port(&home, port)
    } else {
        None
    };
    let (server, port) = served.map_or_else(|| serve_here(&home, port), |port| (None, port));
    let base = format!("http://127.0.0.1:{port}/");
    // Opened again (`relaunch`, an update): the page it was on.
    let page = flag("--page")
        .filter(|page| same_origin(page, &base))
        .unwrap_or(base);
    run(
        &page,
        server.map(|server| (server, port)),
        false,
        flag("--relaunched"),
        host,
        Some(held),
        edit_server::app_icon::read(&home),
        Some(Showing {
            place: edit_server::show_in::read(&home),
            background,
        }),
    );
}

/// Reuse only a live server recorded by this home. Let the OS choose a port when another home owns ours.
fn serve_here(home: &Path, port: u16) -> (Option<Server>, u16) {
    if let Some(other) = serving::running_port(home) {
        return (leftover_server(other), other);
    }
    let mut config = edit_server::Config::new(home);
    config.port = if TcpListener::bind(("127.0.0.1", port)).is_ok() {
        port
    } else {
        0
    };
    match serving::start(config) {
        Ok((inside, ending)) => {
            let port = inside.port;
            (Some(Server::Inside(inside, Mutex::new(Some(ending)))), port)
        }
        Err(serving::Refused::HomeHeld) => {
            if let Some(other) = serving::running_port(home) {
                return (None, other);
            }
            fail(&format!(
                "another Edit holds {} and isn't serving it (edit status says more)",
                home.display()
            ))
        }
        Err(serving::Refused::Failed(said)) => fail(&format!("Edit's server didn't start: {said}")),
    }
}

/// Whether `page` is a page of the server at `home`.
fn same_origin(page: &str, home: &str) -> bool {
    match (page.parse::<Url>(), home.parse::<Url>()) {
        (Ok(page), Ok(home)) => page.origin() == home.origin(),
        _ => false,
    }
}

/// Where Edit shows as it starts (crates/edit-server/src/show_in.rs), and whether with no window yet.
struct Showing {
    place: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    background: bool,
}

/// Opens the editor at `url` and runs until the window closes (or, with
/// `watch_stdin`, until stdin closes). `relaunched`: the server's build this
/// window was opened again for. `host`: the server is the login service's, and
/// Quit (not closing the window) stops it. `held`: the home this window is
/// the one window of (none for a `--url` window). `icon`: the Dock's style
/// picked for the home, shown as the app starts ("none": the server says).
/// `showing`: none for a `--url` window, which is always in the Dock.
#[allow(clippy::too_many_arguments)]
fn run(
    url: &str,
    server: Option<(Server, u16)>,
    watch_stdin: bool,
    relaunched: Option<String>,
    host: bool,
    held: Option<single::Held>,
    icon: &'static str,
    showing: Option<Showing>,
) -> ! {
    let url: Url = url.parse().unwrap_or_else(|_| fail("bad URL"));
    // Never two Edits in the Dock: the one before (just quit, or replaced) has to be out of it first (single.rs).
    if let Some(held) = &held {
        held.out_of_the_dock();
    }
    #[cfg(target_os = "macos")]
    events::guard();
    let closing = Arc::new(AtomicBool::new(false));
    // The window closed, or the server said it's stopping: what follows is no Quit to pass on.
    let leaving = Arc::new(AtomicBool::new(false));
    let port = server.as_ref().map(|(_, port)| *port);
    // The server inside: how it ends, watched once the window is up (stopped from outside, or an update's restart).
    let ending = match &server {
        Some((Server::Inside(_, ending), _)) => {
            ending.lock().ok().and_then(|mut ending| ending.take())
        }
        _ => None,
    };
    let inside = ending.is_some();
    let server = Arc::new(Mutex::new(server.map(|(server, _)| server)));
    // Only a server of this app's own is of the window's build: one it took over, or the login service's (this
    // app's too). The one inside is this very build, so it never asks the window to open again.
    let ours = port
        .or_else(|| url.port_or_known_default().filter(|_| host))
        .map(|port| Ours {
            server: Arc::clone(&server),
            closing: Arc::clone(&closing),
            leaving: Arc::clone(&leaving),
            port,
        });
    let build = Build {
        owns: ours.is_some() && !inside,
        mine: None,
        relaunched_for: relaunched,
    };
    let local = url.clone();
    let told = Arc::clone(&leaving);
    let gone = Arc::clone(&leaving);
    let quitting = [Arc::clone(&closing), Arc::clone(&leaving)];
    let builder = tauri::Builder::default();
    // The native preview: the page's viewer drawn by the engine in a layer under it.
    #[cfg(target_os = "macos")]
    let builder =
        builder
            .manage(preview::Previews::default())
            .invoke_handler(tauri::generate_handler![
                preview::preview_open,
                preview::preview_place,
                preview::preview_project,
                preview::preview_patch,
                preview::preview_sources,
                preview::preview_frame,
                preview::preview_play,
                preview::preview_pause,
                preview::preview_position,
                preview::preview_hint,
                preview::preview_rate,
                preview::preview_volume,
                preview::preview_close,
                notices::notices_status,
                notices::notices_allow,
                notices::notices_post,
                notices::notices_test,
            ]);
    let place = showing.as_ref().map(|showing| showing.place);
    // The home this is the window of (`--url`'s is only a window).
    let home = showing
        .as_ref()
        .map(|_| edit_server::config::default_home());
    #[cfg(target_os = "macos")]
    let background = showing
        .as_ref()
        .is_some_and(|showing| showing.background && menu_bar::in_menu_bar(showing.place));
    #[cfg(not(target_os = "macos"))]
    let background = false;
    #[cfg(target_os = "macos")]
    let builder = builder.manage(menu_bar::Place::new(
        place.unwrap_or("dock"),
        url.clone(),
        host,
        Arc::clone(&leaving),
    ));
    let app = builder
        .setup(move |app| {
            if watch_stdin {
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    let mut stdin = std::io::stdin();
                    let mut sink = [0_u8; 4096];
                    while matches!(stdin.read(&mut sink), Ok(read) if read > 0) {}
                    handle.exit(0);
                });
            }
            // The server inside stopped without a Quit: `edit stop` closes the window; an update opens the new build.
            if let Some(ending) = ending {
                let handle = app.handle().clone();
                std::thread::spawn(move || follow_server(&handle, &ending, &gone));
            }
            // Edit opened again while this window is: this one comes forward, unless it's going (closed, quit,
            // or opening its replacement), when the new one waits for it to and opens.
            if let Some(held) = held {
                let handle = app.handle().clone();
                held.answer(move |page| {
                    if quitting.iter().any(|going| going.load(Ordering::SeqCst)) {
                        return false;
                    }
                    match page {
                        Some(page) => show_page(&handle, &page),
                        None => bring_forward(&handle),
                    }
                    true
                });
            }
            // The picked icon as the tile appears, not once the server first answers.
            #[cfg(target_os = "macos")]
            dock_icon::show(app.handle(), icon);
            #[cfg(target_os = "macos")]
            notices::init(app.handle());
            // The decoders' start-up (85–150 ms, once a process) paid while the page loads, not by the first frame.
            #[cfg(target_os = "macos")]
            if !background {
                edit_engine::player::warm_decoders();
            }
            // Brought to the front when the server asks (the browser's sign-in came back), and its notices posted.
            if let (Some(host), Some(port)) = (local.host_str(), local.port_or_known_default()) {
                let handle = app.handle().clone();
                let host = host.to_owned();
                std::thread::spawn(move || {
                    follow_focus(
                        &handle,
                        &host,
                        port,
                        build,
                        ours.as_ref(),
                        &told,
                        icon,
                        place,
                    );
                });
            }
            #[cfg(target_os = "macos")]
            if place.is_some_and(menu_bar::in_menu_bar) {
                menu_bar::icon(app.handle());
                menu_bar::dock(app.handle(), !background);
            }
            if background {
                return Ok(());
            }
            open_window(app.handle(), &local)?;
            #[cfg(target_os = "macos")]
            preview::check(app.handle());
            Ok(())
        })
        .build(tauri::generate_context!())
        .unwrap_or_else(|error| fail(&format!("could not open the window: {error}")));
    let service_port = url.port_or_known_default();
    app.run(
        move |#[cfg_attr(not(target_os = "macos"), allow(unused_variables))] handle, event| {
            match event {
                // With Edit in the menu bar, its window closed isn't Edit closed.
                #[cfg(target_os = "macos")]
                RunEvent::WindowEvent {
                    event: tauri::WindowEvent::CloseRequested { api, .. },
                    ..
                } if menu_bar::stays(handle) => {
                    api.prevent_close();
                    menu_bar::close(handle);
                }
                #[cfg(target_os = "macos")]
                RunEvent::ExitRequested {
                    code: None, api, ..
                } if menu_bar::stays(handle) => api.prevent_exit(),
                // Opened again from Finder or the Dock.
                #[cfg(target_os = "macos")]
                RunEvent::Reopen { .. } => bring_forward(handle),
                // The window's close button (or Cmd-W): not a Quit, so a host-mode server keeps serving.
                RunEvent::WindowEvent {
                    event: tauri::WindowEvent::CloseRequested { .. },
                    ..
                } => leaving.store(true, Ordering::SeqCst),
                RunEvent::Exit => {
                    closing.store(true, Ordering::SeqCst);
                    let running = server.lock().ok().and_then(|mut server| server.take());
                    let quit = !leaving.load(Ordering::SeqCst);
                    // Start at login may have been switched since this window opened.
                    let host_now = quit && home.as_deref().is_some_and(host_mode);
                    let ends = at_exit(quit, running.is_some(), host, host_now);
                    // Before the server it waits for lets go of the home.
                    if ends.service {
                        if let Some(home) = &home {
                            stop_service(home);
                        }
                    }
                    if let Some(running) = running {
                        stop(running);
                    }
                    if ends.ask {
                        if let Some(port) = service_port {
                            ask_stop(port);
                        }
                    }
                    // Last, as close to the end as it gets: the next window waits for this one's tile to fade from then.
                    single::leaving();
                }
                _ => {}
            }
        },
    );
    std::process::exit(0);
}

/// What this program's end stops besides a server of its own, which always goes with it.
#[derive(Debug, Default, PartialEq)]
struct Ends {
    /// The login service's server this window was opened onto is asked to stop (cleanly, so launchd leaves it).
    ask: bool,
    /// The login service itself, switched on since: it waits to take over from the server that's going, and a crash
    /// restart would bring it back. Loaded again as Edit is next opened, or at the next login.
    service: bool,
}

/// `quit`: Quit, not the window closed, a relaunch or a server stopping itself, which leave the service to serve on.
/// `own`: the window has a server of its own. `opened_on`: host mode was on as it opened; `host_now`: it is now.
fn at_exit(quit: bool, own: bool, opened_on: bool, host_now: bool) -> Ends {
    let attached = opened_on && !own;
    Ends {
        ask: quit && attached,
        service: quit && !attached && host_now,
    }
}

/// Edit's window, on `local`. On the main thread, or before the app runs.
fn open_window(handle: &AppHandle, local: &Url) -> tauri::Result<()> {
    let stays_inside = local.clone();
    let window = WebviewWindowBuilder::new(handle, "main", WebviewUrl::External(local.clone()))
        .title("Edit");
    // macOS only (Tauri has neither elsewhere; Linux keeps its own title bar).
    #[cfg(target_os = "macos")]
    let window = window
        // The page shows its own title; the bar keeps just the traffic lights.
        .hidden_title(true)
        // A see-through bar over the window's colour: black, as Home is
        // (Sphe, Nov 3: the bar "needs to be black like the background").
        .title_bar_style(tauri::TitleBarStyle::Transparent);
    window
        .background_color(tauri::webview::Color(0, 0, 0, 255))
        .inner_size(1440.0, 900.0)
        .min_inner_size(960.0, 600.0)
        // Opens filling the screen (zoomed, not macOS full screen: the
        // menu bar and Dock stay); the size above is what un-zooming gives.
        .maximized(true)
        // Let the page take file drops itself (the timeline uploads them).
        .disable_drag_drop_handler()
        // Links out (articles, sources) belong in the browser, not the editor's window.
        .on_navigation(move |url| {
            let inside = url.origin() == stays_inside.origin();
            if !inside {
                open_in_browser(url);
            }
            inside
        })
        .on_new_window(|url, _| {
            open_in_browser(&url);
            NewWindowResponse::Deny
        })
        .build()?;
    Ok(())
}

/// Waits for the server inside to end without a Quit: stopped from outside (`edit stop`), the window closes with
/// it; an update installed, the new build is opened onto the page this window shows, and this one closes.
fn follow_server(
    handle: &AppHandle,
    ending: &mpsc::Receiver<serving::Ended>,
    leaving: &AtomicBool,
) {
    match ending.recv() {
        Ok(serving::Ended::Stopped) => {
            leaving.store(true, Ordering::SeqCst);
            handle.exit(0);
        }
        Ok(serving::Ended::Restart(exe)) => {
            if open_again(handle, &exe) {
                hand_over();
            } else {
                eprintln!("edit: updated; open Edit again to run the new build");
            }
            leaving.store(true, Ordering::SeqCst);
            handle.exit(0);
        }
        Ok(serving::Ended::Quit) | Err(_) => {}
    }
}

/// How long a window that opened its replacement has to be gone: its exit stalling (a teardown that hangs) would
/// leave two Edits in the Dock.
const EXIT_WITHIN: Duration = Duration::from_secs(10);

/// Lets the replacement just opened have the home at once, and makes sure this program is gone soon after (the
/// replacement waits for that before it's in the Dock: single.rs `gone`).
fn hand_over() {
    single::let_go();
    std::thread::spawn(|| {
        std::thread::sleep(EXIT_WITHIN);
        std::process::exit(0);
    });
}

/// The arguments a window opened again is given: this one's, onto `page`, replacing this one (it waits for this
/// one to let go of the home rather than bringing it forward).
fn again_args(args: impl Iterator<Item = String>, page: Option<&str>) -> Vec<String> {
    let mut again: Vec<String> = args
        .scan(false, |skip, arg| {
            let keep = !*skip
                && !matches!(
                    arg.as_str(),
                    "--page" | "--relaunched" | "--replacing" | "--background"
                );
            *skip = arg == "--page" || arg == "--relaunched";
            Some(keep.then_some(arg))
        })
        .flatten()
        .collect();
    if let Some(page) = page {
        again.extend(["--page".to_owned(), page.to_owned()]);
    }
    again.push("--replacing".to_owned());
    again
}

/// Opens this app again as `exe` (an update's new build) with this window's arguments, onto the page it shows:
/// Edit.app through `open -n` (LaunchServices, so the Dock follows it), a bare binary as a process of its own.
fn open_again(handle: &AppHandle, exe: &Path) -> bool {
    let window = handle.get_webview_window("main");
    let page = window.as_ref().and_then(|window| window.url().ok());
    let mut args = again_args(std::env::args().skip(1), page.as_ref().map(Url::as_str));
    if window.is_none() {
        args.push("--background".to_owned());
    }
    let bundle = exe.ancestors().nth(3).filter(|bundle| {
        cfg!(target_os = "macos") && bundle.extension().is_some_and(|ext| ext == "app")
    });
    let mut command = match bundle {
        Some(bundle) => {
            let mut open = Command::new("/usr/bin/open");
            open.arg("-n").arg(bundle).arg("--args").args(&args);
            open
        }
        None => {
            let mut again = Command::new(exe);
            again.args(&args);
            #[cfg(unix)]
            std::os::unix::process::CommandExt::process_group(&mut again, 0);
            again
        }
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

/// A notification to post (the server's notices.ts): a click opens `path`.
#[derive(serde::Deserialize, Debug, Clone, PartialEq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct Notice {
    key: String,
    title: String,
    body: String,
    path: String,
}

/// One poll's answer: whether to come to the front, notices to post, the
/// server's build, whether this window should open itself again, and the
/// Dock's badge and icon when they aren't the ones shown (finished things not
/// looked at yet; the icon style picked in Settings).
#[derive(serde::Deserialize, Debug, Default, PartialEq)]
struct Answer {
    #[serde(default)]
    focus: bool,
    #[serde(default)]
    notices: Vec<Notice>,
    #[serde(default)]
    build: Option<String>,
    #[serde(default)]
    relaunch: bool,
    #[serde(default)]
    badge: Option<i64>,
    #[serde(default)]
    icon: Option<String>,
    /// Where Edit shows, when it isn't where this window does (src/menu_bar.rs).
    #[serde(default)]
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    show: Option<String>,
    /// A page to show in front (`edit open`).
    #[serde(default)]
    open: Option<String>,
    /// The server is stopping (`edit stop`): close, and leave it be.
    #[serde(default)]
    quit: bool,
}

/// What the window knows of its build, to open itself again when its server's isn't it.
#[derive(Debug, Default, PartialEq)]
struct Build {
    /// Whether the server is this app's own (started here or taken over): only then is its build the window's.
    owns: bool,
    /// The window's build: its own server's, as the first answer to say one had it.
    mine: Option<String>,
    /// The server's build this window was opened again for (`--relaunched`): never again for it.
    relaunched_for: Option<String>,
}

impl Build {
    /// Learns the window's build from the first answer that says the server's.
    fn heard(&mut self, answer: &Answer) {
        if self.owns && self.mine.is_none() {
            self.mine.clone_from(&answer.build);
        }
    }

    /// The build to ask with: the window's, once it's quiet (a server that finds it differs answers
    /// `relaunch` at once). None when it isn't quiet, or the window doesn't know its own.
    fn to_send(&self, quiet: bool) -> Option<&str> {
        let mine = self.mine.as_deref().filter(|_| self.owns && quiet)?;
        mine.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            .then_some(mine)
    }

    /// The server's build to open this window again for, when the answer says to: one the window
    /// isn't, and wasn't opened again for already.
    fn relaunch_for<'a>(&self, answer: &'a Answer) -> Option<&'a str> {
        let server = answer.build.as_deref()?;
        (answer.relaunch
            && self.owns
            && self.mine.as_deref().is_some_and(|mine| mine != server)
            && self.relaunched_for.as_deref() != Some(server))
        .then_some(server)
    }
}

/// The server this window runs (or took over, or the login service's), for `relaunch` to leave running.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct Ours {
    server: Arc<Mutex<Option<Server>>>,
    closing: Arc<AtomicBool>,
    /// Set as this window goes without a Quit (opened again): a host-mode server isn't asked to stop.
    leaving: Arc<AtomicBool>,
    port: u16,
}

/// Input untouched this long (or the window not in front), and nothing playing: a quiet moment to
/// open the window again in.
const QUIET: Duration = Duration::from_secs(20);

/// Whether nobody is using the window now: nothing playing, and it isn't in front or the Mac's
/// input has been idle `QUIET`.
fn quiet(handle: &AppHandle) -> bool {
    #[cfg(target_os = "macos")]
    if preview::playing() {
        return false;
    }
    let front = handle
        .get_webview_window("main")
        .and_then(|window| window.is_focused().ok())
        .unwrap_or(false);
    !front || idle() >= QUIET
}

/// How long since the last key, click or mouse move anywhere in this Mac's session.
#[cfg(target_os = "macos")]
fn idle() -> Duration {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(state: i32, kind: u32) -> f64;
    }
    // kCGEventSourceStateCombinedSessionState, kCGAnyInputEventType.
    // SAFETY: reads the session's input clock; it takes and returns plain numbers.
    let seconds = unsafe { CGEventSourceSecondsSinceLastEventType(0, u32::MAX) };
    Duration::try_from_secs_f64(seconds).unwrap_or_default()
}

#[cfg(not(target_os = "macos"))]
fn idle() -> Duration {
    Duration::ZERO
}

/// Opens Edit.app again from its bundle's path (after an update, the new one) onto the page this
/// window shows, and quits this window, leaving the server running for the new one to take over.
/// In front only if this window was. False when the new one couldn't be opened (this one stays).
#[cfg(target_os = "macos")]
fn relaunch(handle: &AppHandle, ours: &Ours, build: &str) -> bool {
    let Some(bundle) = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .ok()
        .and_then(|exe| exe.ancestors().nth(3).map(PathBuf::from))
        .filter(|bundle| bundle.extension().is_some_and(|ext| ext == "app"))
    else {
        return false;
    };
    let window = handle.get_webview_window("main");
    let page = window.as_ref().and_then(|window| window.url().ok());
    let front = window
        .as_ref()
        .and_then(|window| window.is_focused().ok())
        .unwrap_or(false);
    let mut open = Command::new("/usr/bin/open");
    open.arg("-n");
    if !front {
        open.arg("-g");
    }
    let port = ours.port.to_string();
    // Its home too: without it, another home's window came back as `~/.edit`'s.
    open.arg(&bundle)
        .arg("--args")
        .arg("--home")
        .arg(edit_server::config::default_home())
        .args(["--port", &port, "--relaunched", build]);
    if let Some(page) = &page {
        open.args(["--page", page.as_str()]);
    }
    if window.is_none() {
        open.arg("--background");
    }
    if !open.status().is_ok_and(|status| status.success()) {
        eprintln!("edit: couldn't open {} again", bundle.display());
        return false;
    }
    // Not stopped on the way out: the new window takes it over.
    ours.closing.store(true, Ordering::SeqCst);
    ours.leaving.store(true, Ordering::SeqCst);
    let left = ours.server.lock().ok().and_then(|mut server| server.take());
    drop(left);
    hand_over();
    handle.exit(0);
    true
}

#[cfg(not(target_os = "macos"))]
fn relaunch(_handle: &AppHandle, _ours: &Ours, _build: &str) -> bool {
    false
}

/// Asks the server, again and again, whether the window should come to the
/// front (`GET /api/window/next`, a long poll: `{"focus":true}` when it should,
/// `{"focus":false}` after ~25 s to ask again), and brings it forward when
/// told; notices that came with the answer are posted (src/notices.rs), the
/// Dock's badge set to the count it says (0 clears it), and its icon to the
/// style it says (src/dock_icon.rs).
/// A server without the route (older) or not answering is asked again later.
/// Told to `relaunch` at a quiet moment, it opens the window again.
/// `place`: where Edit shows (none for a `--url` window, which isn't told).
#[allow(clippy::too_many_arguments)]
fn follow_focus(
    handle: &AppHandle,
    host: &str,
    port: u16,
    mut build: Build,
    ours: Option<&Ours>,
    leaving: &AtomicBool,
    shown: &str,
    place: Option<&str>,
) {
    let mut badge = 0;
    // The style shown as the app started ("none": none yet, and the first answer says the one picked).
    let mut icon = shown.to_owned();
    let mut place = place.map(str::to_owned);
    loop {
        let asking = build.to_send(quiet(handle)).map(str::to_owned);
        match ask_focus(
            host,
            port,
            asking.as_deref(),
            badge,
            &icon,
            place.as_deref(),
        ) {
            Ok(answer) => {
                if answer.quit {
                    // The server is stopping itself: never stopped from here (the one inside is waited for on exit).
                    leaving.store(true, Ordering::SeqCst);
                    if let Some(ours) = ours {
                        ours.closing.store(true, Ordering::SeqCst);
                        if let Ok(mut server) = ours.server.lock() {
                            if matches!(server.as_ref(), Some(Server::Leftover(_))) {
                                server.take();
                            }
                        }
                    }
                    handle.exit(0);
                    return;
                }
                if let Some(path) = answer.open.as_deref().filter(|path| path.starts_with('/')) {
                    show_page(handle, path);
                }
                build.heard(&answer);
                if let (Some(server), Some(ours)) = (build.relaunch_for(&answer), ours) {
                    if quiet(handle) {
                        if relaunch(handle, ours, server) {
                            return;
                        }
                        // Not opened: not tried again for this build.
                        build.relaunched_for = Some(server.to_owned());
                    }
                }
                if answer.focus {
                    bring_forward(handle);
                }
                #[cfg(target_os = "macos")]
                for notice in &answer.notices {
                    notices::post(notice);
                }
                // Taken as shown even when it couldn't be, so the server isn't asked again at once.
                if let Some(count) = answer.badge {
                    if let Some(window) = handle.get_webview_window("main") {
                        let _ = window.set_badge_count((count > 0).then_some(count));
                    }
                    badge = count;
                }
                if let Some(style) = answer.icon {
                    #[cfg(target_os = "macos")]
                    dock_icon::show(handle, &style);
                    icon = style;
                }
                if let Some(show) = answer.show.filter(|_| place.is_some()) {
                    #[cfg(target_os = "macos")]
                    menu_bar::pick(handle, &show);
                    place = Some(show);
                }
            }
            Err(()) => std::thread::sleep(Duration::from_secs(5)),
        }
    }
}

/// One long poll: whether the server wants the window in front, and what to post. `build`: the
/// window's, sent once it's quiet; `badge`: the count its Dock badge shows; `icon`: the style its Dock shows;
/// `place`: where Edit shows.
fn ask_focus(
    host: &str,
    port: u16,
    build: Option<&str>,
    badge: i64,
    icon: &str,
    place: Option<&str>,
) -> Result<Answer, ()> {
    let mut stream = TcpStream::connect((host, port)).map_err(|_| ())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(40)))
        .map_err(|_| ())?;
    // A style is a plain word (app_icon.rs); anything else isn't sent.
    let icon = if icon.chars().all(|c| c.is_ascii_lowercase() || c == '-') {
        icon
    } else {
        "none"
    };
    let mut query = build.map_or(format!("?badge={badge}&icon={icon}"), |build| {
        format!("?build={build}&badge={badge}&icon={icon}")
    });
    if let Some(place) = place {
        query.push_str(&format!("&show={place}"));
    }
    write!(
        stream,
        "GET /api/window/next{query} HTTP/1.1\r\nHost: {host}:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    )
    .map_err(|_| ())?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).map_err(|_| ())?;
    if !answer.starts_with("HTTP/1.1 200") {
        return Err(());
    }
    let body = answer.split_once("\r\n\r\n").map_or("", |(_, body)| body);
    // An answer that isn't the JSON expected still says whether to come forward.
    Ok(
        serde_json::from_str(body.trim()).unwrap_or_else(|_| Answer {
            focus: answer.contains("\"focus\":true"),
            ..Answer::default()
        }),
    )
}

fn open_in_browser(url: &Url) {
    if matches!(url.scheme(), "http" | "https" | "mailto") {
        let _ = Command::new("open").arg(url.as_str()).spawn();
    }
}

/// Brings the window to the front, out of the Dock if it was minimized; opened again if Edit is only in the menu bar.
fn bring_forward(handle: &AppHandle) {
    #[cfg(target_os = "macos")]
    if handle.state::<menu_bar::Place>().wanted_again() {
        return;
    }
    #[cfg(target_os = "macos")]
    if handle.get_webview_window("main").is_none() {
        let handle = handle.clone();
        let _ = handle.clone().run_on_main_thread(move || {
            if handle.get_webview_window("main").is_none() {
                menu_bar::dock(&handle, true);
                if let Some(page) = handle.state::<menu_bar::Place>().page() {
                    if let Err(error) = open_window(&handle, &page) {
                        eprintln!("edit: couldn't open the window: {error}");
                    }
                }
            }
            if let Some(window) = handle.get_webview_window("main") {
                let _ = window.set_focus();
            }
        });
        return;
    }
    if let Some(window) = handle.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// Brings the window forward on `path`, as a notice's click does (the page follows `edit:open`).
fn show_page(handle: &AppHandle, path: &str) {
    #[cfg(target_os = "macos")]
    let open = handle
        .get_webview_window("main")
        .filter(|_| !handle.state::<menu_bar::Place>().wanted_again());
    #[cfg(not(target_os = "macos"))]
    let open = handle.get_webview_window("main");
    let Some(window) = open else {
        // Closed (or closing), with Edit in the menu bar: opened on that page.
        #[cfg(target_os = "macos")]
        {
            let place = handle.state::<menu_bar::Place>();
            if let Some(page) = place.page().and_then(|page| page.join(path).ok()) {
                place.set_page(page);
                bring_forward(handle);
            }
        }
        return;
    };
    bring_forward(handle);
    if let Ok(detail) = serde_json::to_string(path) {
        let _ = window.eval(format!(
            "window.dispatchEvent(new CustomEvent('edit:open', {{ detail: {detail} }}))"
        ));
    }
}

/// The login service might have been set up over SSH, before a desktop login.
#[cfg(target_os = "macos")]
fn host_mode(home: &Path) -> bool {
    edit_cli::host::host_on(&home.to_string_lossy())
}

#[cfg(not(target_os = "macos"))]
fn host_mode(_home: &Path) -> bool {
    false
}

/// Stops the home's login service until it's started again (Edit opened, or the next login).
#[cfg(target_os = "macos")]
fn stop_service(home: &Path) {
    if !edit_cli::host::stop_service(&home.to_string_lossy()) {
        eprintln!("edit: launchd couldn't stop Edit's login service");
    }
}

#[cfg(not(target_os = "macos"))]
fn stop_service(_home: &Path) {}

/// The port the home's login service serves on: already, or started now (once it answers). None when launchd
/// couldn't start it, it didn't answer in 30 s, or something else has `port`.
#[cfg(target_os = "macos")]
fn service_port(home: &Path, port: u16) -> Option<u16> {
    if let Some(serving) = serving::running_port(home) {
        return Some(serving);
    }
    if TcpListener::bind(("127.0.0.1", port)).is_err() {
        return None;
    }
    if !edit_cli::host::start_service(&home.to_string_lossy()) {
        eprintln!("edit: launchd couldn't start Edit's login service; starting the server here");
        return None;
    }
    let asked = Instant::now();
    while asked.elapsed() < Duration::from_secs(30) {
        if let Some(serving) = serving::running_port(home) {
            return Some(serving);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

#[cfg(not(target_os = "macos"))]
fn service_port(_home: &Path, _port: u16) -> Option<u16> {
    None
}

/// Reads Edit's per-run API token from `<home>/logs/running.json`, if present for `port`.
fn read_api_token(port: u16) -> Option<String> {
    let home = std::env::var_os("EDIT_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".edit")))?;
    let raw = std::fs::read_to_string(home.join("logs").join("running.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    if value
        .get("port")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|mark_port| mark_port != u64::from(port))
    {
        return None;
    }
    value
        .get("token")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Asks the server on `port` to stop (`POST /api/host/stop`): Quit in host mode.
fn ask_stop(port: u16) {
    let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) else {
        return;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let token_header = read_api_token(port)
        .map(|token| format!("X-Edit-Token: {token}\r\n"))
        .unwrap_or_default();
    let _ = write!(
        stream,
        "POST /api/host/stop HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{token_header}Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
    // Its answer, so the ask was read before this program goes.
    let mut answer = [0_u8; 512];
    let _ = stream.read(&mut answer);
}

/// The server behind the window: the one inside this process (and how it will end, until watched), or one this same
/// app left running before (taken over, so quitting stops it).
enum Server {
    Inside(
        serving::Inside,
        Mutex<Option<mpsc::Receiver<serving::Ended>>>,
    ),
    Leftover(u32),
}

/// This app's server programs, as a process on the port would be running them: this very binary (`edit-window
/// serve`, what `Resources/edit serve` becomes) and, from an Edit.app before S10, `Contents/Resources/edit`.
fn own_programs() -> Vec<PathBuf> {
    let Ok(exe) = std::env::current_exe().and_then(std::fs::canonicalize) else {
        return Vec::new();
    };
    let mut programs = vec![exe.clone()];
    if let Some(contents) = exe.parent().and_then(Path::parent) {
        if let Ok(edit) = std::fs::canonicalize(contents.join("Resources").join("edit")) {
            programs.push(edit);
        }
    }
    programs
}

/// A server on `port` that is this app's own, left running by an earlier
/// window (it crashed, was killed, or opened the app again after an update):
/// taken over, so quitting stops it. Anything else on the port (`edit serve`
/// in a terminal, a dev server) is only opened onto, never stopped, and so is
/// another window serving inside itself (another home's: the dev window's
/// beside the installed one), which is the same program but no leftover.
fn leftover_server(port: u16) -> Option<Server> {
    let ours = own_programs();
    let listening = Command::new("/usr/sbin/lsof")
        .args(["-nP", "-t", &format!("-iTCP:{port}"), "-sTCP:LISTEN"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&listening.stdout)
        .lines()
        .filter_map(|line| line.trim().parse::<u32>().ok())
        .find(|pid| program_of(*pid).is_some_and(|program| ours.contains(&program)) && serves(*pid))
        .map(Server::Leftover)
}

/// Whether process `pid` runs the server program's `serve` (not a window).
fn serves(pid: u32) -> bool {
    Command::new("/bin/ps")
        .args(["-o", "args=", "-p", &pid.to_string()])
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|shown| serving_command(&String::from_utf8_lossy(&shown.stdout)))
}

/// Whether a command line (`ps`'s) is a server's: `… serve [--port N …]`.
fn serving_command(line: &str) -> bool {
    line.split_whitespace().any(|word| word == "serve")
}

/// The program process `pid` runs, as `ps` names it (macOS: its full path).
fn program_of(pid: u32) -> Option<PathBuf> {
    let shown = Command::new("/bin/ps")
        .args(["-o", "comm=", "-p", &pid.to_string()])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let path = String::from_utf8_lossy(&shown.stdout).trim().to_owned();
    if path.is_empty() {
        return None;
    }
    std::fs::canonicalize(path).ok()
}

/// How long a server taken over has after Quit to push its cloud projects and
/// let their locks go (it bounds its own shutdown below this; what it couldn't
/// push stays marked and goes up at the next start).
const QUIT_GRACE: Duration = Duration::from_secs(6);

/// Stops the server: the one inside in place (its cloud projects pushed and
/// their locks let go, what it started stopped with it); one taken over as
/// Ctrl-C would, then whatever is left of its process group (Claude, map
/// pages, FFmpeg) killed, so nothing of Edit runs on after Quit.
fn stop(server: Server) {
    match server {
        Server::Inside(inside, _) => inside.stop(),
        Server::Leftover(pid) => {
            // Once the leader exits getpgid can no longer identify its group,
            // even while helpers that inherited the group are still running.
            let own_group = leads_group(pid);
            signal(pid, false, Signal::Interrupt);
            let started = Instant::now();
            while started.elapsed() < QUIT_GRACE && alive(pid) {
                std::thread::sleep(Duration::from_millis(50));
            }
            if own_group || alive(pid) {
                signal(pid, own_group, Signal::Kill);
            }
        }
    }
}

enum Signal {
    Interrupt,
    Kill,
}

/// Sends `signal` to process `pid`, or to its whole process group.
#[cfg(unix)]
fn signal(pid: u32, group: bool, signal: Signal) {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return;
    };
    let number = match signal {
        Signal::Interrupt => libc::SIGINT,
        Signal::Kill => libc::SIGKILL,
    };
    // SAFETY: kill only sends a signal; a process or group that's gone answers ESRCH.
    unsafe {
        libc::kill(if group { -pid } else { pid }, number);
    }
}

#[cfg(not(unix))]
fn signal(_pid: u32, _group: bool, _signal: Signal) {}

/// Whether process `pid` is still running.
#[cfg(unix)]
fn alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 checks the process exists and sends nothing.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    // A Linux container's init can leave exited helpers unreaped. Signal 0
    // still finds those PIDs even though there is nothing left to stop.
    #[cfg(target_os = "linux")]
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        if stat
            .rsplit_once(") ")
            .is_some_and(|(_, state)| state.starts_with('Z'))
        {
            return false;
        }
    }
    true
}

#[cfg(not(unix))]
fn alive(_pid: u32) -> bool {
    false
}

/// Whether process `pid` leads its own process group.
#[cfg(unix)]
fn leads_group(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: getpgid only reads the process's group id.
    unsafe { libc::getpgid(pid) == pid }
}

#[cfg(not(unix))]
fn leads_group(_pid: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::{
        again_args, alive, ask_focus, at_exit, same_origin, serve_here, serving, serving_command,
        stop, Answer, Build, Ends, Notice, Server,
    };
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::process::{Command, Stdio};

    // Registering the Rust command isn't enough. A remote project is still shown
    // by the local editor, and only its window should be able to post notices.
    #[test]
    fn remote_notifications_are_allowed_from_the_local_window() {
        // Keep the real permissions without embedding a second Info.plist on macOS.
        let mut context: tauri::Context<tauri::Wry> = tauri::generate_context!(test = true);
        let authority = context.runtime_authority_mut();
        let allowed = |window, address| {
            let origin = tauri::ipc::Origin::Remote {
                url: tauri::Url::parse(address).unwrap(),
            };
            authority
                .resolve_access("notices_post", window, window, &origin)
                .is_some()
        };
        assert!(allowed(
            "main",
            "http://127.0.0.1:7700/p/id?machine=studio-1"
        ));
        assert!(allowed("main", "http://localhost:7700/"));
        assert!(!allowed("other", "http://localhost:7700/"));
        assert!(!allowed("main", "https://edit.spheceo.com/"));
    }

    /// Quit leaves nothing running: a server that exits on Ctrl-C but left
    /// something it started behind (Nov 4, "running in background" on macOS 27)
    /// takes that with it.
    #[cfg(unix)]
    #[test]
    fn quitting_stops_what_the_server_started() {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "trap 'exit 0' INT; sleep 30 & echo $!; wait"])
            .stdout(Stdio::piped());
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = command.spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let left: u32 = line.trim().parse().unwrap();
        assert!(alive(left));
        // Taken over from an earlier window: it leads its own group, which goes with it.
        let leader = child.id();
        std::thread::spawn(move || child.wait());
        stop(Server::Leftover(leader));
        // Killed, then reaped by launchd once orphaned: give it a moment.
        let started = std::time::Instant::now();
        while alive(left) && started.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(!alive(left));
    }

    /// A server answering one request with `answer`; what it was asked comes back.
    fn serve_once(answer: &'static str) -> (u16, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            // The whole request first, as a server does: closing with some of
            // it unread resets the connection under the answer.
            let mut request = Vec::new();
            let mut chunk = [0_u8; 1024];
            while !request.windows(4).any(|end| end == b"\r\n\r\n") {
                let read = stream.read(&mut chunk).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..read]);
            }
            stream.write_all(answer.as_bytes()).unwrap();
            String::from_utf8_lossy(&request).into_owned()
        });
        (port, asked)
    }

    #[test]
    fn the_window_comes_forward_only_when_the_server_says_so() {
        let (port, asked) =
            serve_once("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\r\n{\"focus\":true}");
        assert_eq!(
            ask_focus("127.0.0.1", port, None, 0, "none", None).map(|answer| answer.focus),
            Ok(true)
        );
        assert!(asked
            .join()
            .unwrap()
            .starts_with("GET /api/window/next?badge=0&icon=none HTTP/1.1\r\n"));
        let (port, _) = serve_once("HTTP/1.1 200 OK\r\n\r\n{\"focus\":false}");
        assert_eq!(
            ask_focus("127.0.0.1", port, None, 0, "none", None),
            Ok(Answer::default())
        );
        // Notices to post come with the answer.
        let (port, _) = serve_once("HTTP/1.1 200 OK\r\n\r\n{\"focus\":false,\"notices\":[{\"key\":\"k\",\"title\":\"First draft is ready\",\"body\":\"Mom\",\"path\":\"/scripts/a\"}]}");
        assert_eq!(
            ask_focus("127.0.0.1", port, None, 0, "none", None).map(|answer| answer.notices),
            Ok(vec![Notice {
                key: "k".into(),
                title: "First draft is ready".into(),
                body: "Mom".into(),
                path: "/scripts/a".into()
            }])
        );
        // An older server without the route: asked again later.
        let (port, _) = serve_once("HTTP/1.1 404 Not Found\r\n\r\nnot found");
        assert_eq!(ask_focus("127.0.0.1", port, None, 0, "none", None), Err(()));
    }

    /// The window sends its build, badge and icon with the poll, and hears the server's.
    #[test]
    fn the_poll_carries_both_builds() {
        let (port, asked) = serve_once(
            "HTTP/1.1 200 OK\r\n\r\n{\"focus\":false,\"notices\":[],\"relaunch\":true,\"build\":\"nightly-77\",\"badge\":2,\"icon\":\"dark\"}",
        );
        let answer = ask_focus(
            "127.0.0.1",
            port,
            Some("nightly-76"),
            0,
            "none",
            Some("dock"),
        )
        .unwrap();
        assert!(asked.join().unwrap().starts_with(
            "GET /api/window/next?build=nightly-76&badge=0&icon=none&show=dock HTTP/1.1\r\n"
        ));
        assert_eq!(
            (
                answer.relaunch,
                answer.build.as_deref(),
                answer.badge,
                answer.icon.as_deref()
            ),
            (true, Some("nightly-77"), Some(2), Some("dark"))
        );
    }

    /// `edit open` and `edit stop` come with the poll too.
    #[test]
    fn the_poll_carries_a_page_to_show_and_a_stop() {
        let (port, _) = serve_once(
            "HTTP/1.1 200 OK\r\n\r\n{\"focus\":true,\"notices\":[],\"open\":\"/p/abc\"}",
        );
        let answer = ask_focus("127.0.0.1", port, None, 0, "none", None).unwrap();
        assert_eq!(
            (answer.focus, answer.open.as_deref(), answer.quit),
            (true, Some("/p/abc"), false)
        );
        let (port, _) = serve_once("HTTP/1.1 200 OK\r\n\r\n{\"focus\":false,\"quit\":true}");
        assert!(
            ask_focus("127.0.0.1", port, None, 0, "none", None)
                .unwrap()
                .quit
        );
    }

    fn told(relaunch: bool, build: &str) -> Answer {
        Answer {
            relaunch,
            build: Some(build.to_owned()),
            ..Answer::default()
        }
    }

    /// The window's build is its own server's first answer's; it's sent only once quiet; a server
    /// of another build that says so opens the window again, once per build, and never a window
    /// onto a server that isn't its own.
    #[test]
    fn the_window_opens_again_only_for_a_newer_server_of_its_own() {
        let mut build = Build {
            owns: true,
            ..Build::default()
        };
        assert_eq!(build.to_send(true), None, "its build isn't known yet");
        build.heard(&told(false, "nightly-76"));
        build.heard(&told(false, "nightly-77"));
        assert_eq!(build.mine.as_deref(), Some("nightly-76"), "learnt once");
        assert_eq!(build.to_send(false), None, "not while it's used");
        assert_eq!(build.to_send(true), Some("nightly-76"));
        assert_eq!(build.relaunch_for(&told(false, "nightly-77")), None);
        assert_eq!(build.relaunch_for(&told(true, "nightly-76")), None);
        assert_eq!(
            build.relaunch_for(&told(true, "nightly-77")),
            Some("nightly-77")
        );
        // Opened again for 77: never again for it, but for the next.
        let mut again = Build {
            owns: true,
            relaunched_for: Some("nightly-77".to_owned()),
            ..Build::default()
        };
        again.heard(&told(false, "nightly-76"));
        assert_eq!(again.relaunch_for(&told(true, "nightly-77")), None);
        assert_eq!(
            again.relaunch_for(&told(true, "nightly-78")),
            Some("nightly-78")
        );
        // A server not its own (a terminal's, `edit app`'s) is never its build.
        let mut foreign = Build::default();
        foreign.heard(&told(false, "nightly-76"));
        assert_eq!((foreign.mine.as_ref(), foreign.to_send(true)), (None, None));
        assert_eq!(foreign.relaunch_for(&told(true, "nightly-77")), None);
        // A build that isn't a tag's isn't put in the URL.
        let odd = Build {
            owns: true,
            mine: Some("v0 0&x".to_owned()),
            ..Build::default()
        };
        assert_eq!(odd.to_send(true), None);
    }

    #[test]
    fn quit_leaves_nothing_serving_however_start_at_login_was_switched() {
        let nothing = Ends::default();
        let service = Ends {
            service: true,
            ..Ends::default()
        };
        let ask = Ends {
            ask: true,
            ..Ends::default()
        };
        // Its own server, Start at login off, then switched on; and on from the start, but launchd couldn't start it.
        assert_eq!(at_exit(true, true, false, false), nothing);
        assert_eq!(at_exit(true, true, false, true), service);
        assert_eq!(at_exit(true, true, true, true), service);
        // On from the start: its server asked, as ever, switched off since or not.
        assert_eq!(at_exit(true, false, true, true), ask);
        assert_eq!(at_exit(true, false, true, false), ask);
        // On, then off again: only its own server, which always stops.
        assert_eq!(at_exit(true, true, true, false), nothing);
        // Closed or opened again, not quit: the service serves on.
        for own in [true, false] {
            for opened_on in [true, false] {
                assert_eq!(at_exit(false, own, opened_on, true), nothing);
            }
        }
    }

    /// A window opened again after an update replaces this one: its page, no older page or build, and
    /// `--replacing` once, so it waits for this one to go rather than bringing it forward.
    #[test]
    fn a_window_opened_again_replaces_this_one() {
        let args = [
            "--port",
            "7710",
            "--page",
            "http://127.0.0.1:7710/old",
            "--relaunched",
            "nightly-140",
            "--replacing",
            "--dev",
        ]
        .map(str::to_owned);
        assert_eq!(
            again_args(args.into_iter(), Some("http://127.0.0.1:7710/p/a")),
            [
                "--port",
                "7710",
                "--dev",
                "--page",
                "http://127.0.0.1:7710/p/a",
                "--replacing"
            ]
        );
        assert_eq!(again_args(std::iter::empty(), None), ["--replacing"]);
    }

    /// Only a server program's `serve` on the port is taken over, never another window serving inside itself.
    #[test]
    fn only_a_serve_is_a_leftover() {
        assert!(serving_command(
            "/Applications/Edit.app/Contents/MacOS/edit-window serve --port 7700"
        ));
        assert!(serving_command(
            "/Users/a/Applications/Edit.app/Contents/Resources/edit serve --port 7700"
        ));
        assert!(!serving_command(
            "/Applications/Edit.app/Contents/MacOS/edit-window --port 7700 --relaunched nightly-141 --page http://127.0.0.1:7700/"
        ));
        assert!(!serving_command(
            "/Applications/Edit.app/Contents/MacOS/edit-window --dev"
        ));
    }

    #[test]
    fn a_dev_window_skips_another_homes_listener() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let home = tempfile::tempdir().unwrap();
        let (server, actual) = serve_here(home.path(), port);
        assert_ne!(actual, port);
        assert_eq!(serving::running_port(home.path()), Some(actual));
        stop(server.unwrap());
    }

    #[test]
    fn a_relaunch_opens_its_own_servers_pages_only() {
        let home = "http://127.0.0.1:7700/";
        assert!(same_origin("http://127.0.0.1:7700/projects/abc?x=1", home));
        assert!(!same_origin("http://127.0.0.1:7701/projects/abc", home));
        assert!(!same_origin("https://example.com/", home));
        assert!(!same_origin("not a url", home));
    }
}
