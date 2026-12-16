//! One Edit window per home, however it's opened (Sphe, Dec 16: the team's Docks showed three or more Edits at
//! once). Nothing stopped a second window: an update replaces Edit.app under the running one, so macOS no longer
//! counts that one as Edit.app and opens another from the Dock, Finder or Spotlight; `edit app` runs the binary
//! directly; and an update or a restart opens the new window with `open -n` while the old one is still going. A
//! second window also took the first for an old server on its port (main.rs `leftover_server`) and, on Quit,
//! killed it.
//!
//! The window holds `<home>/window.lock` for its life and answers on `<home>/window.sock`. A window opened while
//! another holds the home asks that one to come to the front (onto its page, when it was given one) and goes
//! before it's ever a window, so the Dock never shows it. A window opened to replace the one before (an update, a
//! relaunch: `--replacing`, `--relaunched`) waits for that one to let go instead, as does one opened while the
//! other is quitting. Each home has its own: a dev window (`--dev`) and the installed Edit run side by side.
//!
//! Never two in the Dock, not even for a moment (Sphe, Dec 16: the M4 saw a second Edit registered as a Dock app
//! for 0.5 to 1.4 s before it handed over). LaunchServices put a process opened from Edit.app in the Dock as it
//! started, from its Info.plist, whatever the process then did. So every process of Edit.app starts with no Dock
//! tile (`LSUIElement`, crates/edit-window/Info.plist), and a window becomes an ordinary app (tile, menu bar, in
//! front) only once tao finishes launching it, which main.rs reaches only after `claim` here: tao sets the
//! activation policy to regular and activates the app then, and the window is made (and ordered front) after. A
//! window that loses `claim` goes before AppKit is touched at all. A replacement also waits for the window it
//! replaces to be gone, not just to let go (`gone`), so the old one's exit and the new one's start never overlap.
//!
//! Nor while the old one's tile fades (the M4, Dec 16: `edit app` during a Quit showed two icons for up to 401 ms).
//! The Dock keeps a quit app's tile, fading, for about 565 ms after its program ends, and a window opened from a
//! terminal skips the login shell that had hidden that. So a window that quits writes when (`leaving`, in the lock
//! after its pid), and the next one, however it's opened (it always comes through `claim`), becomes a Dock app only
//! `DOCK_FADE` after the one before ended (`Held::out_of_the_dock`, before tao starts). The wait runs beside the slow
//! part of a start (the login shell, the server), and a window opened with no Edit quit just before never waits.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long a window replacing another (or opened while it quits) waits for it to go.
pub const HANDOVER: Duration = Duration::from_secs(30);
/// How long the Dock keeps a quit Edit's tile (fading) after its program ends: 562 to 567 ms on the M4, and room for
/// the window's last teardown after it wrote when it left.
pub const DOCK_FADE: Duration = Duration::from_millis(800);
/// A window that left longer ago than this is out of the Dock: its pid isn't looked at (it may be another's by now).
const LEFT_RECENTLY: Duration = Duration::from_secs(5);
/// How long a window opened after another quit waits for that one's program to be gone (it let go of the home as it
/// exited, so only a parent that hasn't reaped it yet keeps it).
const EXITED_WITHIN: Duration = Duration::from_secs(2);
/// How long the window holding the home has to answer.
const ANSWER_WITHIN: Duration = Duration::from_secs(3);
/// A socket path longer than this doesn't fit `sockaddr_un` on a Mac (104 bytes with its end).
const SOCKET_PATH_MOST: usize = 100;

/// The home's window lock and socket, held until this program ends or lets go (`let_go`).
static HELD: Mutex<Option<(File, PathBuf)>> = Mutex::new(None);

/// This program is the home's window.
pub struct Held {
    lock: File,
    socket: PathBuf,
    listener: Option<UnixListener>,
    /// When the window before is out of the Dock, when it may not be yet.
    dock_free_at: Option<Instant>,
}

/// The window that held the home before: its program, and (one that quit) when it left, in ms since 1970.
#[derive(Debug, Default, PartialEq, Eq)]
struct Before {
    pid: Option<u32>,
    left: Option<u64>,
}

/// What the window holding the home said when asked to come forward.
#[derive(Debug, PartialEq, Eq)]
enum Reply {
    Shown,
    /// It's quitting: the home is free in a moment.
    Closing,
    /// No answer (it's starting, and will read the ask once it's up), or no socket.
    Silent,
}

/// Where the home's window answers: in the home, or (a home whose path is too long for a socket) the temp folder.
fn socket_path(home: &Path) -> PathBuf {
    let inside = home.join("window.sock");
    if inside.as_os_str().len() <= SOCKET_PATH_MOST {
        return inside;
    }
    // FNV-1a: the same in every build, as the window asking may be another build than the one answering.
    let hash = home
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        });
    std::env::temp_dir().join(format!("edit-window-{hash:016x}.sock"))
}

/// Takes the home for this window, or asks the window holding it to come forward (onto `page`, a path of Edit's,
/// when given). `replacing`: this window replaces the one before, which is going: wait for it. None: another window
/// has the home, and this one should go.
///
/// A window waiting for the one before to go (replacing it, or told it's closing) waits only on that one: when
/// another window opened meanwhile takes the home first (the M4, Dec 16: opened twice mid-switch, the one that lost
/// stayed, hidden, for the whole `HANDOVER`, and LaunchServices' opens to it failed with -1712), that one is asked
/// forward and this one goes at once.
pub fn claim(home: &Path, page: Option<&str>, replacing: bool) -> Option<Held> {
    let _ = std::fs::create_dir_all(home);
    let mut until = Instant::now() + if replacing { HANDOVER } else { Duration::ZERO };
    let mut asked = false;
    // The window this one waits on: the one holding the home now (or, replacing, the one that let go).
    let mut waiting_on = holder(home);
    loop {
        if let Some((mut held, before)) = hold(home) {
            held.dock_free_at = dock_free_at(&before, replacing || asked);
            return Some(held);
        }
        let now_holding = holder(home);
        let another = now_holding.is_some() && now_holding != waiting_on;
        if another || Instant::now() >= until {
            if asked && !another {
                return None;
            }
            asked = true;
            waiting_on = now_holding;
            match ask(home, page) {
                Reply::Closing => until = Instant::now() + HANDOVER,
                Reply::Shown | Reply::Silent => return None,
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The program the home's lock names (read without taking it): the window holding the home, or the one before it.
fn holder(home: &Path) -> Option<u32> {
    let said = std::fs::read_to_string(home.join("window.lock")).ok()?;
    read_before(&said)
        .pid
        .filter(|pid| *pid != std::process::id())
}

/// When the window before is out of the Dock: its program gone, then its tile faded. `going`: it's going now (this
/// one replaces it, or was told it's closing). One that left a while ago, or never said, is out already (None).
fn dock_free_at(before: &Before, going: bool) -> Option<Instant> {
    let since_left = before
        .left
        .map(|left| Duration::from_millis(now_ms().saturating_sub(left)))
        .filter(|since| *since < LEFT_RECENTLY);
    if !going && since_left.is_none() {
        return None;
    }
    let within = if going { HANDOVER } else { EXITED_WITHIN };
    let ended = if gone(before.pid, Instant::now() + within) {
        Instant::now()
    } else {
        // Gone before this looked: when it said it left, or (it never said) now, at the latest.
        let now = Instant::now();
        since_left.map_or(now, |since| now.checked_sub(since).unwrap_or(now))
    };
    Some(ended + DOCK_FADE)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |now| u64::try_from(now.as_millis()).unwrap_or(u64::MAX))
}

/// What the lock says of the window that held it: its pid, then `left <ms>` once it quit.
fn read_before(said: &str) -> Before {
    let mut lines = said.lines();
    Before {
        pid: lines.next().and_then(|pid| pid.trim().parse().ok()),
        left: lines
            .next()
            .and_then(|line| line.trim().strip_prefix("left "))
            .and_then(|left| left.parse().ok()),
    }
}

/// The home's lock, when no other window holds it, with its socket bound, and the window that held it before.
fn hold(home: &Path) -> Option<(Held, Before)> {
    let mut lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(home.join("window.lock"))
        .ok()?;
    lock.try_lock().ok()?;
    let mut said = String::new();
    let _ = lock.read_to_string(&mut said);
    let mut before = read_before(&said);
    before.pid = before.pid.filter(|pid| *pid != std::process::id());
    // Which program holds it, for whoever looks (and the window replacing it, to wait for it to go).
    let _ = lock.set_len(0);
    let _ = lock.rewind();
    let _ = writeln!(lock, "{}", std::process::id());
    let socket = socket_path(home);
    // One left by a window that ended without letting go: the lock says it's gone.
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket)
        .map_err(|error| eprintln!("edit: {}: {error}", socket.display()))
        .ok();
    Some((
        Held {
            lock,
            socket,
            listener,
            dock_free_at: None,
        },
        before,
    ))
}

/// Waits (until `by`) for `pid`, the window before, to be gone: one this replaces let go of the home as it opened
/// this one and is still in the Dock until it exits (main.rs `hand_over`, gone within `EXIT_WITHIN`). Whether it
/// was still there when this looked.
fn gone(pid: Option<u32>, by: Instant) -> bool {
    let Some(pid) = pid.and_then(|pid| libc::pid_t::try_from(pid).ok()) else {
        return false;
    };
    // SAFETY: signal 0 only checks the process exists and sends nothing; `pid` is positive, never a group.
    let there = || pid > 0 && unsafe { libc::kill(pid, 0) } == 0;
    let was = there();
    while there() && Instant::now() < by {
        std::thread::sleep(Duration::from_millis(50));
    }
    was
}

/// Asks the window holding the home to come forward.
fn ask(home: &Path, page: Option<&str>) -> Reply {
    let socket = socket_path(home);
    // The window that holds it binds its socket just after taking the lock.
    let mut stream = None;
    for _ in 0..10 {
        if let Ok(connected) = UnixStream::connect(&socket) {
            stream = Some(connected);
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let Some(mut stream) = stream else {
        return Reply::Silent;
    };
    let line = match page {
        Some(page) => format!("show {page}\n"),
        None => "show\n".to_owned(),
    };
    if stream.write_all(line.as_bytes()).is_err() {
        return Reply::Silent;
    }
    let _ = stream.set_read_timeout(Some(ANSWER_WITHIN));
    let mut said = String::new();
    let _ = BufReader::new(stream).read_line(&mut said);
    match said.trim() {
        "shown" => Reply::Shown,
        "closing" => Reply::Closing,
        _ => Reply::Silent,
    }
}

/// The page asked for in an ask's line: `show` (none) or `show <path>`.
fn asked_page(line: &str) -> Option<Option<String>> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line == "show" {
        return Some(None);
    }
    let page = line.strip_prefix("show ")?;
    Some(page.starts_with('/').then(|| page.to_owned()))
}

/// The path (with its query) of `page`, a URL of Edit's, for the window holding the home to show.
pub fn page_path(page: &str) -> Option<String> {
    let url = page.parse::<tauri::Url>().ok()?;
    let mut path = url.path().to_owned();
    if let Some(query) = url.query() {
        path.push('?');
        path.push_str(query);
    }
    (path.starts_with('/') && !path.contains(['\r', '\n'])).then_some(path)
}

impl Held {
    /// Waits until the window before is out of the Dock, so this one's tile never shows beside its fading one. Called
    /// just before tao makes this window a Dock app, after the slow part of starting.
    pub fn out_of_the_dock(&self) {
        if let Some(wait) = self
            .dock_free_at
            .and_then(|at| at.checked_duration_since(Instant::now()))
        {
            std::thread::sleep(wait);
        }
    }

    /// Holds the home until this program ends or lets go, answering windows opened meanwhile: `show(page)` brings
    /// this one forward (onto `page` when one was asked for), false when it's quitting.
    pub fn answer(self, show: impl Fn(Option<String>) -> bool + Send + 'static) {
        if let Ok(mut held) = HELD.lock() {
            *held = Some((self.lock, self.socket));
        }
        let Some(listener) = self.listener else {
            return;
        };
        let _ = std::thread::Builder::new()
            .name("edit-window-asks".to_owned())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    let _ = stream.set_read_timeout(Some(ANSWER_WITHIN));
                    let mut line = String::new();
                    let Ok(reader) = stream.try_clone() else {
                        continue;
                    };
                    let _ = BufReader::new(reader).read_line(&mut line);
                    let Some(page) = asked_page(&line) else {
                        continue;
                    };
                    let reply = if show(page) { "shown\n" } else { "closing\n" };
                    let _ = (&stream).write_all(reply.as_bytes());
                }
            });
    }
}

/// This window is quitting: the lock says when, after its pid, for the next window to stay out of the Dock until its
/// tile has faded (`dock_free_at`). Nothing when it let go already (its replacement holds the lock now).
pub fn leaving() {
    let Ok(held) = HELD.lock() else { return };
    if let Some((lock, _)) = held.as_ref() {
        say_left(lock);
    }
}

fn say_left(mut lock: &File) {
    let _ = lock.set_len(0);
    let _ = lock.rewind();
    let _ = write!(lock, "{}\nleft {}\n", std::process::id(), now_ms());
}

/// Lets go of the home at once (a new window, opened to replace this one, takes it over as this one goes).
pub fn let_go() {
    let held = HELD.lock().ok().and_then(|mut held| held.take());
    if let Some((lock, socket)) = held {
        let _ = std::fs::remove_file(socket);
        drop(lock);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc};

    /// A second window on a home is refused and brings the first forward, onto the page it was given; a window on
    /// another home (the dev window beside the installed Edit) is its own.
    #[test]
    fn a_second_window_brings_the_first_forward_and_goes() {
        let home = tempfile::tempdir().unwrap();
        let first = claim(home.path(), None, false).expect("the first window takes the home");
        let (told, heard) = mpsc::channel();
        first.answer(move |page| {
            let _ = told.send(page);
            true
        });
        assert!(claim(home.path(), None, false).is_none());
        assert_eq!(heard.recv_timeout(Duration::from_secs(5)).unwrap(), None);
        assert!(claim(home.path(), Some("/p/abc?at=3"), false).is_none());
        assert_eq!(
            heard.recv_timeout(Duration::from_secs(5)).unwrap(),
            Some("/p/abc?at=3".to_owned())
        );
        let dev = tempfile::tempdir().unwrap();
        assert!(
            claim(dev.path(), None, false).is_some(),
            "another home is another window's"
        );
        let_go();
    }

    /// A window replacing another (an update, a relaunch) waits for it to let go, then takes the home; one opened
    /// while the other quits does the same.
    #[test]
    fn a_window_replacing_another_waits_for_it() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().to_path_buf();
        let (first, _) = hold(&path).expect("the first window takes the home");
        let going = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            drop(first);
        });
        let started = Instant::now();
        assert!(claim(&path, None, true).is_some());
        assert!(started.elapsed() >= Duration::from_millis(300));
        going.join().unwrap();

        // Quitting: it says so, and the new one waits for it.
        let other = tempfile::tempdir().unwrap();
        let (quitting, _) = hold(other.path()).expect("the first window takes the home");
        let asks = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&asks);
        let socket = quitting.socket.clone();
        let listener = quitting.listener.expect("its socket");
        let lock = quitting.lock;
        let answering = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            counted.fetch_add(1, Ordering::SeqCst);
            (&stream).write_all(b"closing\n").unwrap();
            std::thread::sleep(Duration::from_millis(300));
            let _ = std::fs::remove_file(socket);
            drop(lock);
        });
        assert!(claim(other.path(), None, false).is_some());
        assert_eq!(asks.load(Ordering::SeqCst), 1);
        answering.join().unwrap();
    }

    /// A replacement holds the home once the window before lets go, but stays out of the Dock until that window's
    /// program is gone; a window opened anew doesn't wait on whoever held the home last.
    #[test]
    fn a_replacement_waits_for_the_window_before_to_be_gone() {
        let home = tempfile::tempdir().unwrap();
        let mut before = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        // The window before, after it let go: its program still running.
        std::fs::write(
            home.path().join("window.lock"),
            format!("{}\n", before.id()),
        )
        .unwrap();
        let going = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            before.kill().unwrap();
            before.wait().unwrap();
        });
        let started = Instant::now();
        let held = claim(home.path(), None, true).expect("the replacement takes the home");
        assert!(started.elapsed() >= Duration::from_millis(300));
        going.join().unwrap();
        let said = std::fs::read_to_string(home.path().join("window.lock")).unwrap();
        assert_eq!(said, format!("{}\n", std::process::id()));
        drop(held);

        let fresh = tempfile::tempdir().unwrap();
        let mut running = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        std::fs::write(
            fresh.path().join("window.lock"),
            format!("{}\n", running.id()),
        )
        .unwrap();
        let started = Instant::now();
        assert!(claim(fresh.path(), None, false).is_some());
        assert!(started.elapsed() < Duration::from_millis(300));
        running.kill().unwrap();
        running.wait().unwrap();
    }

    /// A window opened just after another quit becomes a Dock app only once that one's tile has faded, from when it
    /// left; one opened long after, or after a window that never said it left, doesn't wait at all.
    #[test]
    fn a_window_opened_as_another_quits_waits_for_its_tile_to_fade() {
        let home = tempfile::tempdir().unwrap();
        let first = claim(home.path(), None, false).expect("the first window takes the home");
        say_left(&first.lock);
        let said = std::fs::read_to_string(home.path().join("window.lock")).unwrap();
        let before = read_before(&said);
        assert_eq!(before.pid, Some(std::process::id()));
        let left = before.left.expect("it says when it left");
        assert!(now_ms().saturating_sub(left) < 1000, "{said}");
        drop(first);

        // Its program gone (this test's pid is skipped as the window's own), the tile fades from when it left. (The
        // lock taken again in a loop: a `sleep` other tests spawn holds it while it forks, before its exec.)
        let (mut next, before) = (0..100)
            .find_map(|_| {
                hold(home.path()).or_else(|| {
                    std::thread::sleep(Duration::from_millis(50));
                    None
                })
            })
            .expect("the next window takes the home");
        next.dock_free_at = dock_free_at(&before, false);
        let free = next.dock_free_at.expect("it waits for the tile");
        let wait = free.saturating_duration_since(Instant::now());
        let since_left = Duration::from_millis(now_ms().saturating_sub(left));
        assert!(wait <= DOCK_FADE, "{wait:?}");
        assert!(
            wait + since_left + Duration::from_millis(50) >= DOCK_FADE,
            "{wait:?} {since_left:?}"
        );
        next.out_of_the_dock();
        assert!(Instant::now() >= free);
        drop(next);

        // Left long ago: no wait.
        let old = tempfile::tempdir().unwrap();
        let long_ago = now_ms() - 60_000;
        std::fs::write(
            old.path().join("window.lock"),
            format!("1\nleft {long_ago}\n"),
        )
        .unwrap();
        let started = Instant::now();
        let fresh = claim(old.path(), None, false).expect("the window takes the home");
        assert_eq!(fresh.dock_free_at, None);
        fresh.out_of_the_dock();
        assert!(started.elapsed() < Duration::from_millis(300));
    }

    /// A replacement waits for the window before to be gone, then for its tile to fade.
    #[test]
    fn a_replacement_stays_out_of_the_dock_until_the_tile_before_fades() {
        let home = tempfile::tempdir().unwrap();
        let mut before = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        std::fs::write(
            home.path().join("window.lock"),
            format!("{}\n", before.id()),
        )
        .unwrap();
        let going = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            before.kill().unwrap();
            before.wait().unwrap();
        });
        let held = claim(home.path(), None, true).expect("the replacement takes the home");
        let gone_at = Instant::now();
        going.join().unwrap();
        let wait = held
            .dock_free_at
            .expect("it waits for the tile")
            .saturating_duration_since(gone_at);
        assert!(wait > DOCK_FADE - Duration::from_millis(100), "{wait:?}");
    }

    /// Opened as the window holding the home quits, and another window opened meanwhile takes the home first: that
    /// one is asked forward and this one goes at once, never waiting out `HANDOVER` hidden.
    #[test]
    fn a_window_that_loses_the_home_mid_switch_goes_at_once() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().to_path_buf();
        let (quitting, _) = hold(&path).expect("the first window takes the home");
        // Named as another program's: this test's own pid is never a holder.
        quitting.lock.set_len(0).unwrap();
        (&quitting.lock).rewind().unwrap();
        writeln!(&quitting.lock, "2").unwrap();
        let listener = quitting.listener.expect("its socket");
        let (socket, lock) = (quitting.socket, quitting.lock);
        let asks = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&asks);
        let switching = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            (&stream).write_all(b"closing\n").unwrap();
            std::thread::sleep(Duration::from_millis(300));
            let _ = std::fs::remove_file(&socket);
            drop(lock);
            drop(listener);
            // Another window takes the home first (in a loop: a `sleep` other tests spawn may hold it while it forks).
            let (winner, _) = (0..100)
                .find_map(|_| {
                    hold(&path).or_else(|| {
                        std::thread::sleep(Duration::from_millis(20));
                        None
                    })
                })
                .expect("the other window takes the home");
            winner.lock.set_len(0).unwrap();
            (&winner.lock).rewind().unwrap();
            writeln!(&winner.lock, "3").unwrap();
            let listener = winner.listener.expect("its socket");
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            counted.fetch_add(1, Ordering::SeqCst);
            (&stream).write_all(b"shown\n").unwrap();
            line
        });
        let started = Instant::now();
        assert!(claim(home.path(), Some("/p/x"), false).is_none());
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(switching.join().unwrap(), "show /p/x\n");
        assert_eq!(
            asks.load(Ordering::SeqCst),
            1,
            "the winner was asked forward"
        );
    }

    #[test]
    fn the_lock_is_read_strictly() {
        assert_eq!(
            read_before("42\n"),
            Before {
                pid: Some(42),
                left: None
            }
        );
        assert_eq!(
            read_before("42\nleft 1700000000000\n"),
            Before {
                pid: Some(42),
                left: Some(1_700_000_000_000)
            }
        );
        assert_eq!(read_before(""), Before::default());
        assert_eq!(read_before("x\nleft y"), Before::default());
    }

    /// Every process of Edit.app starts out of the Dock: only a window that holds its home becomes an app there.
    #[test]
    fn edit_app_starts_out_of_the_dock() {
        let plist = include_str!("../Info.plist");
        let (_, after) = plist
            .split_once("<key>LSUIElement</key>")
            .expect("LSUIElement");
        assert!(after.trim_start().starts_with("<true/>"));
    }

    #[test]
    fn asks_and_pages_are_read_strictly() {
        assert_eq!(asked_page("show\n"), Some(None));
        assert_eq!(asked_page("show /p/a\n"), Some(Some("/p/a".to_owned())));
        assert_eq!(asked_page("show http://x/"), Some(None));
        assert_eq!(asked_page("quit\n"), None);
        assert_eq!(
            page_path("http://127.0.0.1:7700/p/abc?t=1").as_deref(),
            Some("/p/abc?t=1")
        );
        assert_eq!(page_path("not a url"), None);
        let long = PathBuf::from(format!("/tmp/{}", "h".repeat(120)));
        let socket = socket_path(&long);
        assert!(socket.as_os_str().len() <= SOCKET_PATH_MOST + 40);
        assert_eq!(socket, socket_path(&long), "the same for every window");
    }
}
