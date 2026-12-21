//! An effect's page in WebKit (webkit_page.ts): this Mac's own (scripts/edit-webkit.swift), or WebKitGTK on Linux
//! (scripts/edit-webkit-linux.c), both speaking one protocol, JSON lines on stdin and stdout:
//!
//! ```text
//! → {"id":1,"op":"eval","expression":"1"}                 ← {"id":1,"value":1}
//! → {"id":2,"op":"resize","width":W,"height":H}           ← {"id":2,"ok":true}
//! → {"id":3,"op":"load","url":"http://…/scene.html"}      ← {"id":3,"ok":true}       (answered once it's loaded)
//! → {"id":4,"op":"shot","x":0,"y":0,"width":W,"height":H,"scale":1}  ← {"id":4,"data":"<base64 PNG>"}
//! → {"id":5,"op":"frames","indexes":[…],"fps":30,"dir":"…","seekMs":60000}
//!   ← {"id":5,"frame":0,"bytes":…,"alpha":true,"seek_ms":…,"shot_ms":…,"write_ms":…} per frame, then {"id":5,"ok":true}
//! → {"id":6,"op":"encode","indexes":[…],"fps":30,"rate":"30","out":"…mp4","stacked":false,"bitrate":…,"gop":15,"seekMs":…}
//!   ← a line a frame as above, then {"id":6,"ok":true,"restack":false}     (a Mac's: VideoToolbox in the helper)
//! → {"id":7,"op":"alpha"}                                  ← {"id":7,"alpha":false}
//! → {"id":8,"op":"stream-rgba","indexes":[…],"fps":30,"fifo":"…","seekMs":60000,"stopOnAlpha":1}
//!   ← a line a frame, then {"id":8,"ok":true} or {"id":8,"restack":true}    (Linux: straight RGBA in order)
//! ← {"event":"load"}                                        (the page loaded: Chrome's Page.loadEventFired)
//! ```
//!
//! Started as `[helper, width, height]`; it has answered `eval "1"` within 30 s or it didn't start. A render's frames
//! are given up on, the helper closed, once none has come for its seek's limit and 30 s more.
//!
//! The helper: beside Edit's executable (`edit-webkit`, `../Resources/edit-webkit`), or a dev run's
//! `app/target/webkit/edit-webkit`, built by `scripts/build-webkit.sh` when its sources are newer.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{json, Value};

use super::slots::Lease;
use super::Opening;
use crate::process::Group;

/// How long past its own per-seek limit a page drawing a render's frames may go without one.
pub const QUIET: Duration = Duration::from_secs(30);
/// How long a new helper has to answer its first `eval`.
const STARTS_WITHIN: Duration = Duration::from_secs(30);

/// The helper's path and, in a dev run whose sources changed, the command that builds it first.
pub fn find() -> Option<(PathBuf, Option<Vec<String>>)> {
    if !cfg!(any(target_os = "macos", target_os = "linux")) {
        return None;
    }
    if let Some(beside) = std::env::current_exe()
        .ok()
        .and_then(|exe| std::fs::canonicalize(exe).ok())
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        for candidate in [
            beside.join("edit-webkit"),
            beside.join("../Resources").join("edit-webkit"),
        ] {
            if candidate.is_file() {
                return Some((candidate, None));
            }
        }
    }
    let app = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let sources: &[&str] = if cfg!(target_os = "macos") {
        &["scripts/edit-webkit.swift"]
    } else {
        &[
            "scripts/edit-webkit-linux.c",
            "scripts/edit-webkit-linux.js",
        ]
    };
    if !sources.iter().all(|source| app.join(source).is_file()) {
        return None;
    }
    let path = app.join("target/webkit/edit-webkit");
    let changed = |path: &Path| {
        std::fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok()
    };
    let stale = !path.is_file()
        || sources
            .iter()
            .any(|source| changed(&app.join(source)) > changed(&path));
    let build = stale.then(|| {
        vec![
            app.join("scripts/build-webkit.sh")
                .to_string_lossy()
                .into_owned(),
            path.to_string_lossy().into_owned(),
        ]
    });
    Some((path, build))
}

/// The helper ready to run (built first when its sources changed), or None (blocking).
pub fn prepare(path: &Path, build: Option<&[String]>) -> Option<PathBuf> {
    if let Some(build) = build {
        match crate::process::run(build, Duration::from_secs(600)) {
            Ok(done) if done.status.success() => {}
            Ok(done) => crate::diag::warn(
                "webkit",
                &format!(
                    "edit-webkit didn't build: {}",
                    crate::process::last_line(&done.stderr_text(), "it failed")
                ),
            ),
            Err(error) => {
                crate::diag::warn("webkit", &format!("edit-webkit didn't build: {error}"))
            }
        }
    }
    path.is_file().then(|| path.to_path_buf())
}

type Pending = Arc<Mutex<HashMap<u64, mpsc::Sender<Value>>>>;

/// A frame's times as the helper tells them (ms).
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameTimes {
    pub seek_ms: Option<f64>,
    pub shot_ms: Option<f64>,
    pub write_ms: Option<f64>,
}

/// One frame of a render as the helper says it landed.
#[derive(Clone, Copy, Debug)]
pub struct Landed {
    pub index: u64,
    pub bytes: u64,
    pub alpha: Option<bool>,
    pub times: FrameTimes,
}

/// One edit-webkit and its page.
pub struct WebKitPage {
    what: String,
    width: u32,
    height: u32,
    stdin: Mutex<Option<ChildStdin>>,
    pending: Pending,
    next: AtomicU64,
    gone: Arc<AtomicBool>,
    pub loads: Arc<super::chrome::Loads>,
    group: Mutex<Option<Group>>,
    pub(super) held: Arc<Mutex<Option<super::Held>>>,
}

/// The page in a new edit-webkit at `opening`'s size (blocking); `card`: its slot of the machine's card; `cpu`: drawn
/// without the card (Linux's helper).
pub fn open(
    binary: &Path,
    opening: &Opening,
    lease: Lease,
    card: Option<edit_engine::gpu::Slot>,
    cpu: bool,
) -> Result<WebKitPage, String> {
    let mut argv = vec![
        binary.to_string_lossy().into_owned(),
        opening.width.to_string(),
        opening.height.to_string(),
    ];
    if cpu {
        argv.push("cpu".to_owned());
    }
    let mut command = Group::command(&argv).map_err(|error| error.to_string())?;
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut group = Group::spawn(command)
        .map_err(|error| format!("{}: WebKit didn't start ({error})", opening.what))?;
    let stdin = group.child().stdin.take();
    let stdout = group.child().stdout.take();
    let page = WebKitPage {
        what: opening.what.clone(),
        width: opening.width,
        height: opening.height,
        stdin: Mutex::new(stdin),
        pending: Arc::new(Mutex::new(HashMap::new())),
        next: AtomicU64::new(0),
        gone: Arc::new(AtomicBool::new(false)),
        loads: Arc::new(super::chrome::Loads::default()),
        group: Mutex::new(Some(group)),
        held: Arc::new(Mutex::new(Some((lease, card)))),
    };
    if let Some(stdout) = stdout {
        page.read_from(stdout);
    }
    // Started: the page answers before anything is asked of it.
    if let Err(error) = page.evaluate("1", STARTS_WITHIN) {
        page.close();
        return Err(format!("{}: WebKit didn't start ({error})", opening.what));
    }
    Ok(page)
}

impl WebKitPage {
    fn read_from(&self, stdout: std::process::ChildStdout) {
        let pending = Arc::clone(&self.pending);
        let gone = Arc::clone(&self.gone);
        let loads = Arc::clone(&self.loads);
        let held = Arc::clone(&self.held);
        let spawned = std::thread::Builder::new()
            .name("edit-webkit-out".into())
            .spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines() {
                    let Ok(line) = line else {
                        break;
                    };
                    let Ok(message) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if let Some(event) = message.get("event").and_then(Value::as_str) {
                        if event == "load" {
                            loads.landed();
                        }
                        continue;
                    }
                    if let Some(id) = message.get("id").and_then(Value::as_u64) {
                        let asker = pending.lock().get(&id).cloned();
                        if let Some(asker) = asker {
                            let _ = asker.send(message);
                        }
                    }
                }
                gone.store(true, Ordering::Release);
                pending.lock().clear();
                held.lock().take();
            });
        if spawned.is_err() {
            self.gone.store(true, Ordering::Release);
        }
    }

    /// One command; every line answered to it is handed to `each` until it says it's the last (`true`), which is the
    /// answer. `wait`: how long between lines before it's given up on (None: for ever, the caller's own limit).
    fn ask(
        &self,
        command: Value,
        wait: Option<Duration>,
        mut each: impl FnMut(&Value) -> bool,
    ) -> Result<Value, AskError> {
        if self.closed() {
            return Err(AskError::Gone(format!("{}: WebKit closed", self.what)));
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (answer, answered) = mpsc::channel();
        self.pending.lock().insert(id, answer);
        let op = command
            .get("op")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let mut message = command;
        if let Some(object) = message.as_object_mut() {
            object.insert("id".into(), json!(id));
        }
        let line = format!("{message}\n");
        let wrote = match self.stdin.lock().as_mut() {
            Some(stdin) => stdin
                .write_all(line.as_bytes())
                .and_then(|()| stdin.flush()),
            None => Err(std::io::Error::other("closed")),
        };
        let done = |pending: &Pending| {
            pending.lock().remove(&id);
        };
        if let Err(error) = wrote {
            done(&self.pending);
            return Err(AskError::Gone(format!(
                "{}: WebKit {op}: {error}",
                self.what
            )));
        }
        loop {
            let next = match wait {
                Some(wait) => answered.recv_timeout(wait),
                None => answered
                    .recv()
                    .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            };
            match next {
                Ok(message) => {
                    if !each(&message) {
                        continue;
                    }
                    done(&self.pending);
                    if let Some(error) = message.get("error").and_then(Value::as_str) {
                        return Err(AskError::Said(error.to_owned()));
                    }
                    return Ok(message);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    done(&self.pending);
                    return Err(AskError::TimedOut(format!("WebKit {op} timed out")));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    done(&self.pending);
                    return Err(AskError::Gone(format!("{}: WebKit ended", self.what)));
                }
            }
        }
    }

    fn ask_one(&self, command: Value, wait: Duration) -> Result<Value, String> {
        self.ask(command, Some(wait), |_| true)
            .map_err(AskError::words)
    }

    pub fn evaluate(&self, expression: &str, wait: Duration) -> Result<Value, String> {
        Ok(self
            .ask_one(json!({ "op": "eval", "expression": expression }), wait)?
            .get("value")
            .cloned()
            .unwrap_or(Value::Null))
    }

    /// The few DevTools commands effects send, answered as Chrome would.
    pub fn call(&self, method: &str, params: &Value, wait: Duration) -> Result<Value, String> {
        match method {
            // Always see-through behind, always one pixel a CSS pixel: how the helper draws already.
            "Page.enable" | "Emulation.setDefaultBackgroundColorOverride" => Ok(json!({})),
            "Emulation.setDeviceMetricsOverride" => {
                self.ask_one(
                    json!({ "op": "resize", "width": params.get("width"), "height": params.get("height") }),
                    wait,
                )?;
                Ok(json!({}))
            }
            "Page.navigate" => {
                self.ask_one(json!({ "op": "load", "url": params.get("url") }), wait)?;
                Ok(json!({ "frameId": "webkit" }))
            }
            "Page.captureScreenshot" => {
                let clip = params.get("clip").cloned().unwrap_or_else(|| json!({}));
                let number =
                    |key: &str, or: f64| clip.get(key).and_then(Value::as_f64).unwrap_or(or);
                let answer = self.ask_one(
                    json!({
                        "op": "shot",
                        "x": number("x", 0.0),
                        "y": number("y", 0.0),
                        "width": number("width", f64::from(self.width)),
                        "height": number("height", f64::from(self.height)),
                        "scale": number("scale", 1.0),
                    }),
                    wait,
                )?;
                Ok(json!({ "data": answer.get("data") }))
            }
            _ => Err(format!("WebKit has no {method}")),
        }
    }

    /// A render's frames drawn by the helper (`command`), `landed` told of each; given up on, the helper closed, once
    /// none comes past its seek's limit and `QUIET` more.
    fn drawn(
        &self,
        command: Value,
        seek: Duration,
        landed: impl FnMut(Landed),
    ) -> Result<Value, String> {
        self.drawn_with_timeout(command, seek + QUIET, landed)
    }

    fn drawn_with_timeout(
        &self,
        command: Value,
        quiet: Duration,
        mut landed: impl FnMut(Landed),
    ) -> Result<Value, String> {
        let answer = self.ask(command, Some(quiet), |message| {
            let Some(index) = message.get("frame").and_then(Value::as_u64) else {
                return true;
            };
            let ms = |key: &str| message.get(key).and_then(Value::as_f64);
            landed(Landed {
                index,
                bytes: message.get("bytes").and_then(Value::as_u64).unwrap_or(0),
                alpha: message.get("alpha").and_then(Value::as_bool),
                times: FrameTimes {
                    seek_ms: ms("seek_ms"),
                    shot_ms: ms("shot_ms"),
                    write_ms: ms("write_ms"),
                },
            });
            false
        });
        match answer {
            Ok(answer) => Ok(answer),
            Err(AskError::TimedOut(_)) => {
                self.close();
                Err(format!(
                    "{}: WebKit drew no frame in {} s (timed out)",
                    self.what,
                    quiet.as_secs()
                ))
            }
            Err(error) => Err(error.words()),
        }
    }

    /// Frames drawn into `dir` as `frame-00042.png`.
    pub fn frames(
        &self,
        indexes: &[u64],
        fps: f64,
        dir: &Path,
        seek: Duration,
        landed: impl FnMut(Landed),
    ) -> Result<(), String> {
        self.drawn(
            json!({ "op": "frames", "indexes": indexes, "fps": fps, "dir": dir, "seekMs": seek.as_millis() as u64 }),
            seek,
            landed,
        )
        .map(|_| ())
    }

    /// Frames written in order to a FIFO whose reader is already open. `Ok(true)` asks for a stacked pass.
    #[cfg(target_os = "linux")]
    pub fn stream_rgba(
        &self,
        indexes: &[u64],
        fps: f64,
        fifo: &Path,
        seek: Duration,
        stop_on_alpha: bool,
        landed: impl FnMut(Landed),
    ) -> Result<bool, String> {
        let answer = self.drawn(
            json!({
                "op": "stream-rgba", "indexes": indexes, "fps": fps, "fifo": fifo,
                "seekMs": seek.as_millis() as u64, "stopOnAlpha": u8::from(stop_on_alpha),
            }),
            seek,
            landed,
        )?;
        Ok(answer.get("restack").and_then(Value::as_bool) == Some(true))
    }

    /// The chunk's H.264 MP4 made by the helper itself (a Mac's: VideoToolbox); `Ok(true)`: a frame of a plain chunk
    /// was see-through, so it stopped there and is to be made again stacked.
    #[allow(
        clippy::too_many_arguments,
        reason = "the protocol's own fields, each said once"
    )]
    pub fn encode(
        &self,
        indexes: &[u64],
        fps: f64,
        rate: &str,
        out: &Path,
        stacked: bool,
        bitrate: u64,
        gop: u64,
        seek: Duration,
        landed: impl FnMut(Landed),
    ) -> Result<bool, String> {
        let answer = self.drawn(
            json!({
                "op": "encode", "indexes": indexes, "fps": fps, "rate": rate, "out": out, "stacked": stacked,
                "bitrate": bitrate, "gop": gop, "seekMs": seek.as_millis() as u64,
            }),
            seek,
            landed,
        )?;
        Ok(answer.get("restack").and_then(Value::as_bool) == Some(true))
    }

    /// Whether the page leaves anything see-through now.
    pub fn probe_alpha(&self, wait: Duration) -> Result<bool, String> {
        Ok(self
            .ask_one(json!({ "op": "alpha" }), wait)?
            .get("alpha")
            .and_then(Value::as_bool)
            == Some(true))
    }

    pub fn closed(&self) -> bool {
        self.gone.load(Ordering::Acquire)
    }

    pub fn close(&self) {
        self.gone.store(true, Ordering::Release);
        self.stdin.lock().take();
        self.pending.lock().clear();
        if let Some(mut group) = self.group.lock().take() {
            group.kill();
        }
        self.held.lock().take();
    }
}

impl Drop for WebKitPage {
    fn drop(&mut self) {
        self.close();
    }
}

enum AskError {
    Gone(String),
    TimedOut(String),
    Said(String),
}

impl AskError {
    fn words(self) -> String {
        match self {
            Self::Gone(words) | Self::TimedOut(words) | Self::Said(words) => words,
        }
    }
}

#[cfg(all(unix, test))]
#[test]
fn each_frame_renews_the_deadline_and_a_stuck_helper_releases_its_lease() {
    use std::os::unix::fs::PermissionsExt;
    if crate::process::which("python3").is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let helper = dir.path().join("edit-webkit");
    std::fs::write(
        &helper,
        r#"#!/usr/bin/env python3
import json,sys,time
for line in sys.stdin:
    cmd=json.loads(line)
    if cmd['op']=='stuck':
        time.sleep(60)
    if cmd['op']=='frames':
        for frame in range(8):
            time.sleep(.1)
            print(json.dumps({'id':cmd['id'],'frame':frame}),flush=True)
    print(json.dumps({'id':cmd['id'],'value':1}),flush=True)
"#,
    )
    .unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let slots = Arc::new(super::slots::Slots::default());
    let opening = Opening {
        profile: "webkit-test-",
        width: 64,
        height: 36,
        gpu: false,
        off_card: false,
        what: "test".into(),
        webkit: true,
        spare: false,
    };
    let page = open(&helper, &opening, slots.take("test").unwrap(), None, false).unwrap();
    let mut frames = Vec::new();
    page.drawn_with_timeout(json!({"op":"frames"}), Duration::from_millis(600), |one| {
        frames.push(one.index)
    })
    .unwrap();
    assert_eq!(frames, (0..8).collect::<Vec<_>>());
    let stuck = page
        .drawn_with_timeout(json!({"op":"stuck"}), Duration::from_millis(100), |_| {})
        .unwrap_err();
    assert!(stuck.contains("timed out"));
    assert!(page.closed());
    assert_eq!(slots.usage(), (0, 0));
}
