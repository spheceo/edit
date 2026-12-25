//! The server inside the window (MIGRATION.md S10): `edit_server::serve` on a Tokio runtime of its own thread, in
//! this process, so Edit.app is one program. There's no child server to start, watch, restart or kill: it can't die
//! apart from the window, and Quit stops it in place (its cloud projects pushed and their locks let go, bounded).
//!
//! It ends one of three ways: the window quits (`Ended::Quit`); it's told to stop from outside (`edit stop`, Quit in
//! host mode's other window: `Ended::Stopped`, and the window closes with it); or an update was installed
//! (`Ended::Restart`: the window opens the new build, which takes the port and the home over).
//!
//! The home's `server.lock` is waited on for a while before starting: the window an update or a relaunch replaces
//! lets go of it only as it exits. Held for longer, another Edit serves this home (on another port).

use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// How long a server stopping on Quit has to push its cloud projects and let their locks go (what it couldn't push
/// stays marked and goes up at the next start). A restart gets longer while a paid request is unanswered
/// (`Server::stop_within`).
const STOP_WITHIN: Duration = Duration::from_secs(6);
/// How long the home's lock is waited for: a window being replaced (an update, a relaunch) lets go as it exits.
const LOCK_WAIT: Duration = Duration::from_secs(15);
/// How long the server has to open the home and take the port.
const START_WAIT: Duration = Duration::from_secs(120);

/// How the server inside ended.
#[derive(Debug, PartialEq)]
pub enum Ended {
    /// The window asked it to stop (Quit).
    Quit,
    /// It was told to stop from outside (`edit stop`): the window closes too.
    Stopped,
    /// An update was installed: this app starts again as `exe`.
    Restart(PathBuf),
}

/// Why the server couldn't start here.
#[derive(Debug)]
pub enum Refused {
    /// Another Edit holds the home (and serves it on another port, or is still letting go).
    HomeHeld,
    /// Anything else, in words.
    Failed(String),
}

/// The server running inside this process.
pub struct Inside {
    pub port: u16,
    stop: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    finished: Arc<(Mutex<bool>, Condvar)>,
}

/// Sets `finished` when the server's thread ends, however it ends.
struct Finish(Arc<(Mutex<bool>, Condvar)>);

impl Drop for Finish {
    fn drop(&mut self) {
        let (done, told) = &*self.0;
        if let Ok(mut done) = done.lock() {
            *done = true;
        }
        told.notify_all();
    }
}

/// Starts the server for `config` on a thread of its own: once it answers, the server and how it will end.
pub fn start(config: edit_server::Config) -> Result<(Inside, mpsc::Receiver<Ended>), Refused> {
    let (started, answer) = mpsc::channel::<Result<u16, Refused>>();
    let (ended, ending) = mpsc::channel::<Ended>();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let finished = Arc::new((Mutex::new(false), Condvar::new()));
    let finish = Finish(Arc::clone(&finished));
    std::thread::Builder::new()
        .name("edit-server".to_owned())
        .spawn(move || {
            let _finish = finish;
            if let Some(how) = serve(config, &started, stopped) {
                let _ = ended.send(how);
            }
        })
        .map_err(|error| Refused::Failed(format!("couldn't start the server: {error}")))?;
    let port = answer.recv_timeout(START_WAIT).map_err(|_| {
        Refused::Failed(format!(
            "the server didn't start within {} s",
            START_WAIT.as_secs()
        ))
    })??;
    Ok((
        Inside {
            port,
            stop: Mutex::new(Some(stop)),
            finished,
        },
        ending,
    ))
}

/// The server's thread: the home held, a runtime made, the server served until it's told to stop or stops itself.
fn serve(
    config: edit_server::Config,
    started: &mpsc::Sender<Result<u16, Refused>>,
    stopped: tokio::sync::oneshot::Receiver<()>,
) -> Option<Ended> {
    let Some(held) = hold(&config.home) else {
        let _ = started.send(Err(Refused::HomeHeld));
        return None;
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("edit-server")
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = started.send(Err(Refused::Failed(error.to_string())));
            return None;
        }
    };
    let asked_outside = runtime.block_on(async move {
        let server = match edit_server::serve(config).await {
            Ok(server) => server,
            Err(error) => {
                let _ = started.send(Err(Refused::Failed(error.to_string())));
                return None;
            }
        };
        let _ = started.send(Ok(server.addr.port()));
        let app = Arc::clone(&server.app);
        let outside = tokio::select! {
            _ = stopped => false,
            () = app.platform.stop_asked() => true,
        };
        let within = server.stop_within(STOP_WITHIN);
        if tokio::time::timeout(within, server.stop()).await.is_err() {
            eprintln!(
                "edit: the server took more than {} s to stop; quitting anyway",
                within.as_secs()
            );
        }
        Some(outside)
    })?;
    // Work still on the runtime (a stream that never ends) is let go of, not waited for.
    runtime.shutdown_timeout(Duration::from_secs(2));
    drop(held);
    Some(match (asked_outside, edit_server::update::take_restart()) {
        (_, Some(exe)) => Ended::Restart(exe),
        (true, None) => Ended::Stopped,
        (false, None) => Ended::Quit,
    })
}

/// The home's `server.lock`, waited for while another process lets go of it.
fn hold(home: &Path) -> Option<std::fs::File> {
    let _ = std::fs::create_dir_all(home);
    let asked = Instant::now();
    loop {
        if let Some(held) = edit_server::config::hold_lock(home) {
            return Some(held);
        }
        if asked.elapsed() > LOCK_WAIT {
            return None;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

impl Inside {
    /// Asks the server to stop and waits for it to have stopped (a few seconds at most). Done once; later calls wait.
    pub fn stop(&self) {
        if let Some(stop) = self.stop.lock().ok().and_then(|mut stop| stop.take()) {
            let _ = stop.send(());
        }
        let (done, told) = &*self.finished;
        let until = Instant::now() + STOP_WITHIN + Duration::from_secs(4);
        let Ok(mut finished) = done.lock() else {
            return;
        };
        while !*finished {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            match told.wait_timeout(finished, left) {
                Ok((guard, _)) => finished = guard,
                Err(_) => return,
            }
        }
    }
}

/// The port Edit serves `home` on now, by its running mark (`logs/running.json`): the other Edit holding it.
pub fn running_port(home: &Path) -> Option<u16> {
    let raw = std::fs::read_to_string(home.join("logs").join("running.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let pid = u32::try_from(value.get("pid")?.as_u64()?).ok()?;
    if pid == 0 || !super::alive(pid) {
        return None;
    }
    value
        .get("port")
        .and_then(serde_json::Value::as_u64)
        .and_then(|port| u16::try_from(port).ok())
        .filter(|port| std::net::TcpStream::connect(("127.0.0.1", *port)).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The window's server: started on a temporary home, answering, then stopped by Quit with its lock let go.
    #[test]
    fn the_server_inside_starts_answers_and_stops() {
        let home = tempfile::tempdir().unwrap();
        let web = tempfile::tempdir().unwrap();
        std::fs::write(web.path().join("index.html"), "<!doctype html>").unwrap();
        let mut config = edit_server::Config::new(home.path());
        config.port = 0;
        config.web = Some(web.path().to_path_buf());
        let (inside, ending) = start(config).unwrap();
        assert!(inside.port > 0);
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", inside.port)).unwrap();
        std::io::Write::write_all(
            &mut stream,
            b"GET /api/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .unwrap();
        let mut answer = String::new();
        std::io::Read::read_to_string(&mut stream, &mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert_eq!(running_port(home.path()), Some(inside.port));
        inside.stop();
        assert_eq!(ending.recv().unwrap(), Ended::Quit);
        // Waited for, as a new window does: a program another test starts holds it too until it's running.
        assert!(hold(home.path()).is_some());
        assert_eq!(running_port(home.path()), None, "its mark is gone");
    }

    /// A request on `port` left open, once it's in flight: its first `upto` bytes read when given.
    fn held(port: u16, request: &str, upto: usize) -> std::net::TcpStream {
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        std::io::Write::write_all(&mut stream, request.as_bytes()).unwrap();
        let mut first = vec![0_u8; upto];
        std::io::Read::read_exact(&mut stream, &mut first).unwrap();
        stream
    }

    /// Quit with the window's own long poll, the page's socket and an `edit` command's stream open stops at once: a
    /// process left a few seconds after Quit is still Edit to macOS, which hands it an open meant for a new one.
    #[test]
    fn quit_stops_at_once_with_streams_open() {
        let home = tempfile::tempdir().unwrap();
        let web = tempfile::tempdir().unwrap();
        std::fs::write(web.path().join("index.html"), "<!doctype html>").unwrap();
        let mut config = edit_server::Config::new(home.path());
        config.port = 0;
        config.web = Some(web.path().to_path_buf());
        let (inside, ending) = start(config).unwrap();
        let port = inside.port;
        let _poll = held(
            port,
            "GET /api/window/next HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            0,
        );
        let _socket = held(
            port,
            "GET /api/ws HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
            12,
        );
        let _events = held(
            port,
            "GET /api/events?follow=1 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            12,
        );
        std::thread::sleep(Duration::from_millis(300));
        let quit = Instant::now();
        inside.stop();
        assert_eq!(ending.recv().unwrap(), Ended::Quit);
        assert!(
            quit.elapsed() < Duration::from_secs(1),
            "stopped in {:?}",
            quit.elapsed()
        );
    }
}
