//! What the `edit` binary's tests share: a temp home (never `~/.edit`), a mock Edit server on a free local port
//! that records every request and answers as a handler says (JSON, bytes, or a held-open NDJSON stream), and the
//! binary run against them with a deadline.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The token the temp home's running server is marked with.
pub const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// One request the mock was sent.
#[derive(Clone, Debug)]
pub struct Req {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Req {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(one, _)| one.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// The path without its query.
    pub fn route(&self) -> &str {
        self.path.split('?').next().unwrap_or("")
    }

    /// A query parameter, decoded as far as the tests need (`%3A`, `+`).
    pub fn query(&self, name: &str) -> Option<String> {
        let query = self.path.split_once('?')?.1;
        query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(one, _)| *one == name)
            .map(|(_, value)| {
                value
                    .replace('+', " ")
                    .replace("%3A", ":")
                    .replace("%2C", ",")
            })
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap_or(serde_json::Value::Null)
    }
}

/// How the mock answers one request.
pub enum Reply {
    Json(u16, String),
    /// NDJSON lines, each after its pause (ms); then the connection held open for `hold` ms before it closes.
    Stream(Vec<(u64, String)>, u64),
}

pub fn json(value: serde_json::Value) -> Reply {
    Reply::Json(200, value.to_string())
}

pub fn status(code: u16, value: serde_json::Value) -> Reply {
    Reply::Json(code, value.to_string())
}

pub fn stream(lines: &[serde_json::Value]) -> Reply {
    Reply::Stream(lines.iter().map(|line| (20, line.to_string())).collect(), 0)
}

/// A mock Edit on 127.0.0.1: its port and every request it was sent, in order.
pub struct Mock {
    pub port: u16,
    pub seen: Arc<Mutex<Vec<Req>>>,
}

impl Mock {
    pub fn requests(&self) -> Vec<Req> {
        self.seen.lock().unwrap().clone()
    }

    pub fn find(&self, method: &str, route: &str) -> Option<Req> {
        self.requests()
            .into_iter()
            .find(|one| one.method == method && one.route() == route)
    }
}

/// A server answering as `handler` says; `/api/health` answers as Edit unless the handler answers it.
pub fn mock(handler: impl Fn(&Req) -> Option<Reply> + Send + Sync + 'static) -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let handler = Arc::new(handler);
    let kept = seen.clone();
    thread::spawn(move || {
        for connection in listener.incoming() {
            let Ok(mut connection) = connection else {
                continue;
            };
            let (handler, kept) = (handler.clone(), kept.clone());
            thread::spawn(move || {
                let Some(req) = read_request(&mut connection) else {
                    return;
                };
                kept.lock().unwrap().push(req.clone());
                let reply = handler(&req).unwrap_or_else(|| match req.route() {
                    "/api/health" => json(serde_json::json!({ "name": "edit", "machine": "test", "version": "test", "busy": [] })),
                    _ => status(404, serde_json::json!({ "error": format!("no route {} {}", req.method, req.route()) })),
                });
                write_reply(&mut connection, reply);
            });
        }
    });
    Mock { port, seen }
}

fn read_request(connection: &mut TcpStream) -> Option<Req> {
    connection
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 4096];
    let head_end = loop {
        if let Some(at) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break at;
        }
        let read = connection.read(&mut buffer).ok()?;
        if read == 0 {
            return None;
        }
        bytes.extend_from_slice(&buffer[..read]);
    };
    let head = String::from_utf8_lossy(&bytes[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, path) = (first.next()?.to_owned(), first.next()?.to_owned());
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_lowercase(), value.trim().to_owned()))
        .collect();
    let length: usize = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    let mut body = bytes[head_end + 4..].to_vec();
    while body.len() < length {
        let read = connection.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&buffer[..read]);
    }
    Some(Req {
        method,
        path,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn write_reply(connection: &mut TcpStream, reply: Reply) {
    match reply {
        Reply::Json(code, body) => {
            let head = format!("HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
            let _ = connection.write_all(head.as_bytes());
            let _ = connection.write_all(body.as_bytes());
        }
        Reply::Stream(lines, hold) => {
            let _ = connection.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/x-ndjson\r\nconnection: close\r\n\r\n");
            for (pause, line) in lines {
                thread::sleep(Duration::from_millis(pause));
                if connection
                    .write_all(format!("{line}\n").as_bytes())
                    .is_err()
                {
                    return;
                }
                let _ = connection.flush();
            }
            thread::sleep(Duration::from_millis(hold));
        }
    }
    let _ = connection.flush();
    let _ = connection.shutdown(std::net::Shutdown::Both);
}

pub fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
}

/// A temp home whose running server (this test process, alive and not the command's own) is on `port`.
pub fn running_home(port: u16) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("logs")).unwrap();
    let mark = serde_json::json!({ "pid": std::process::id(), "started": now_ms() as f64, "build": "test", "port": port, "token": TOKEN });
    std::fs::write(
        home.path().join("logs").join("running.json"),
        mark.to_string(),
    )
    .unwrap();
    std::fs::write(home.path().join(".api-token"), TOKEN).unwrap();
    home
}

/// A port nothing listens on (bound, then let go).
pub fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// What `edit <args>` did: its exit code, stdout and stderr.
pub struct Ran {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// `edit <args> --port <port> --home <home>`, killed (and failed) if it takes longer than `within`.
pub fn edit_within(home: &Path, port: u16, args: &[&str], within: Duration) -> Ran {
    let mut child = Command::new(env!("CARGO_BIN_EXE_edit"))
        .args(args)
        .args([
            "--port",
            &port.to_string(),
            "--home",
            &home.to_string_lossy(),
        ])
        .env_remove("EDIT_HOME")
        .env("HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let until = Instant::now() + within;
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if Instant::now() > until {
            let _ = child.kill();
            let Output { stdout, stderr, .. } = child.wait_with_output().unwrap();
            panic!(
                "edit {args:?} took longer than {within:?}\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&stdout),
                String::from_utf8_lossy(&stderr)
            );
        }
        thread::sleep(Duration::from_millis(20));
    }
    let Output {
        status,
        stdout,
        stderr,
    } = child.wait_with_output().unwrap();
    Ran {
        code: status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    }
}

pub fn edit(home: &Path, port: u16, args: &[&str]) -> Ran {
    edit_within(home, port, args, Duration::from_secs(20))
}
