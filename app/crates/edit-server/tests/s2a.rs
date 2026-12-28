//! Slice 2a: the job runner and its resumer, waits and watches, the feed's
//! bridge and progress, the log, the timings, their routes, and `Bun.hash`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice
)]

mod common;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{header, Method, Request, StatusCode};
use common::{Answer, Client, Home, HOST};
use edit_server::events::Severity;
use edit_server::failure::Failure;
use edit_server::jobs::{Job, Jobs, Resume, ResumeFuture, Resumers, State};
use edit_server::trace::{self, Options, SpanRecord};
use serde_json::{json, Map, Value};

/// What a test waits for at most.
const PATIENCE: Duration = Duration::from_secs(30);

/// The log and the timings are the process's, written to the last home opened: tests that open an Edit take turns.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Waits until `check` has an answer; fails the test, naming `what`, after `PATIENCE`.
async fn until<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(found) = check() {
            return found;
        }
        assert!(
            Instant::now() < deadline,
            "{what} didn't happen within {PATIENCE:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The next feed event of `kind`, waiting `PATIENCE` at most.
async fn next_of(
    heard: &mut tokio::sync::broadcast::Receiver<edit_server::events::EditEvent>,
    kind: &str,
) -> edit_server::events::EditEvent {
    tokio::time::timeout(PATIENCE, async {
        loop {
            let event = heard.recv().await.unwrap();
            if event.kind == kind {
                return event;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {kind} event within {PATIENCE:?}"))
}

/// An NDJSON answer's lines.
fn lines(answer: &Answer) -> Vec<Value> {
    answer
        .text()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// A resumer for `kind` that notes each job it's given and answers as `answer` says.
fn noting(
    kind: &str,
    answer: impl Fn(&Job, usize) -> Result<(), Resume> + Send + Sync + 'static,
) -> (Resumers, Arc<StdMutex<Vec<Job>>>) {
    let seen = Arc::new(StdMutex::new(Vec::<Job>::new()));
    let answer = Arc::new(answer);
    let mut resumers: Resumers = HashMap::new();
    resumers.insert(
        kind.to_owned(),
        Arc::new({
            let seen = Arc::clone(&seen);
            move |job: Job| -> ResumeFuture {
                let count = {
                    let mut seen = seen.lock().unwrap();
                    seen.push(job.clone());
                    seen.len()
                };
                let said = answer(&job, count);
                Box::pin(async move { said })
            }
        }),
    );
    (resumers, seen)
}

/// Rows written by a run that's gone: `(kind, project, args, step)` each, running.
fn left_running(home: &Path, rows: &[(&str, &str, Value, Option<&str>)]) {
    let before = Jobs::new(home);
    for (kind, project, args, step) in rows {
        let args = match args {
            Value::Object(map) => map.clone(),
            _ => Map::new(),
        };
        before.begin(kind, project, args, "", *step);
    }
}

// ---------------------------------------------------------------- Bun.hash

/// `Bun.hash(text).toString(16)` and `.toString(36)` as Bun 1.4.5 printed them
/// (`bun -e 'console.log(Bun.hash(s).toString(16))'`): every length branch of wyhash.
const GOLDEN: &[(&str, &str, &str)] = &[
    ("", "409638ee2bde459", "27k1wwwhf13t"),
    ("a", "28d2053309d28531", "mcie3cqm6cz5"),
    ("ab", "bc9ce12eaf0083ec", "2v9aa834vefak"),
    ("abc", "2a4f1d7cb516c72", "1g45uqqks6lu"),
    ("abcd", "48dfe2b09ab52113", "13w92m5xe651v"),
    ("hello", "e24bbd9f93f532d", "7qqx3auqfzfx"),
    ("hello world", "668d5e431c3b2573", "1k55m1pptz88j"),
    ("0123456789abcdef", "c304e72c387cd229", "2yrjmtoe4yjah"),
    ("0123456789abcdefg", "b496f8f306600195", "2qv5uk3f9j15h"),
    (
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        "cd096b83a0304ff1",
        "348z8crl4t0j5",
    ),
    ("Café ☕ ünïcödé", "d8123bb85bf88b37", "3aag8u3m9wg8n"),
    ("p1794436996566-38", "3c9b61b897ee84", "4nz15t11mro"),
];

/// Runs of one letter across the 48-byte round's edges: (letter, count, hex).
const RUNS: &[(char, usize, &str)] = &[
    ('x', 47, "4d49acfeb563d7a8"),
    ('y', 48, "89641857d86ae3fa"),
    ('z', 49, "76aa47dc56d0bc26"),
    ('q', 96, "da6b09b843acfb5b"),
    ('r', 97, "b960cd0e0ed384d2"),
    ('s', 200, "ffef95888a6e5758"),
];

/// The bytes 0, 1, 2, … of each length.
const BYTES: &[(usize, &str)] = &[
    (0, "409638ee2bde459"),
    (1, "fbe5af10e5f8bd85"),
    (3, "f971e76c35096d43"),
    (4, "ed0d4340e81b7c4d"),
    (8, "b425a02f871eb75f"),
    (15, "19e3b3c5b9e54d8"),
    (16, "ff5ae257316b07b5"),
    (17, "7ed011944b0c00ad"),
    (31, "8b8720505da2fdf0"),
    (32, "129f13f84e73df6d"),
    (33, "8387a9294a14a507"),
    (47, "6c297a0e19ac67a7"),
    (48, "ce6cc055c4aa2354"),
    (49, "dd118c769fb13542"),
    (63, "9b543c6d5e66a3f4"),
    (64, "ae9ac4f9962d6746"),
    (65, "e8198ad166802b19"),
    (95, "49c68a584b7bacfe"),
    (96, "4acbe2a4e0e44872"),
    (97, "ad119c0496db2624"),
    (143, "5b62ab65d56202df"),
    (144, "b14eacc773976471"),
    (145, "2bed3512b93d76"),
    (255, "c727a5c685f837f0"),
    (256, "49b63d7cb2afe93a"),
];

#[test]
fn wyhash_is_bun_hash_bit_for_bit() {
    use edit_server::wyhash;
    for (text, hex, base36) in GOLDEN {
        assert_eq!(wyhash::hex(text), *hex, "Bun.hash({text:?}).toString(16)");
        assert_eq!(
            wyhash::base36(text),
            *base36,
            "Bun.hash({text:?}).toString(36)"
        );
    }
    for (letter, count, hex) in RUNS {
        let text: String = std::iter::repeat_n(*letter, *count).collect();
        assert_eq!(wyhash::hex(&text), *hex, "{letter} × {count}");
    }
    let bytes: Vec<u8> = (0..=255).collect();
    for (len, hex) in BYTES {
        assert_eq!(
            format!("{:x}", wyhash::hash(&bytes[..*len])),
            *hex,
            "{len} bytes"
        );
    }
    // Bun.hash(text, seed).
    assert_eq!(
        format!("{:x}", wyhash::hash_seeded(1, b"abc")),
        "dbe5b1e5823255b7"
    );
    assert_eq!(
        format!("{:x}", wyhash::hash_seeded(0xdead_beef, b"abc")),
        "15923b9edab01c94"
    );
}

// ---------------------------------------------------------------- the job runner

#[tokio::test]
async fn a_restart_starts_again_what_it_cut_short_and_crosses_off_what_is_gone() {
    let home = tempfile::tempdir().unwrap();
    left_running(
        home.path(),
        &[
            ("test", "p1", json!({ "keep": "me" }), Some("halfway")),
            ("test", "gone", json!({}), None),
        ],
    );
    let jobs = Jobs::new(home.path());
    let (resumers, seen) = noting("test", |job, _| {
        if job.project == "gone" {
            Err(Resume::Gone("the project is gone".to_owned()))
        } else {
            Ok(())
        }
    });
    jobs.resume(resumers).await;
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    let p1 = seen.iter().find(|job| job.project == "p1").unwrap();
    // Counted as cut short once, from where it was, with what it was given.
    assert_eq!(p1.attempts, 1);
    assert_eq!(p1.step.as_deref(), Some("halfway"));
    assert_eq!(p1.args["keep"], "me");
    assert!(
        jobs.get("test:gone").is_none(),
        "what's gone is crossed off"
    );
    assert_eq!(jobs.get("test:p1").unwrap().state, State::Running);
    jobs.stop();
}

#[tokio::test]
async fn a_planned_restart_isnt_counted_and_held_work_waits_for_its_release() {
    let home = tempfile::tempdir().unwrap();
    left_running(
        home.path(),
        &[
            ("test", "p1", json!({}), None),
            ("held", "p2", json!({}), None),
        ],
    );
    {
        let before = Jobs::new(home.path());
        before.planned_restart();
        assert_eq!(before.hold(&["held".to_owned()]), vec!["held".to_owned()]);
    }
    let jobs = Jobs::new(home.path());
    let (mut resumers, seen) = noting("test", |_, _| Ok(()));
    let (held_resumers, held_seen) = noting("held", |_, _| Ok(()));
    resumers.extend(held_resumers);
    jobs.resume(resumers).await;
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].attempts, 0,
        "a planned restart isn't one that cut it short"
    );
    assert!(
        !home.path().join("restart.json").exists(),
        "the note is read once"
    );
    assert!(
        held_seen.lock().unwrap().is_empty(),
        "held work isn't started"
    );
    assert_eq!(jobs.held(), vec!["held".to_owned()]);
    assert_eq!(jobs.release().await, vec!["held".to_owned()]);
    assert_eq!(held_seen.lock().unwrap().len(), 1, "released, it's started");
    assert!(jobs.held().is_empty());
    jobs.stop();
}

#[tokio::test]
async fn a_resumer_that_fails_in_passing_waits_and_is_woken_when_it_can_go() {
    let home = tempfile::tempdir().unwrap();
    left_running(home.path(), &[("test", "p1", json!({}), None)]);
    let jobs = Jobs::new(home.path());
    let (resumers, seen) = noting("test", |_, count| {
        if count == 1 {
            Err(Resume::Failed(Failure::new("the network is unreachable")))
        } else {
            Ok(())
        }
    });
    jobs.resume(resumers).await;
    let row = jobs.get("test:p1").unwrap();
    assert_eq!(row.state, State::Waiting);
    assert!(row.retry_at.unwrap() > edit_server::files::now_ms());
    assert_eq!(row.why.as_deref(), Some("the network is unreachable"));
    assert!(jobs.wake_now("test:p1", "the network is back"));
    until("the woken job's second start", || {
        (seen.lock().unwrap().len() == 2).then_some(())
    })
    .await;
    jobs.stop();
}

#[tokio::test]
async fn rows_nothing_holds_are_put_to_wait_and_still_ones_are_said() {
    let home = tempfile::tempdir().unwrap();
    left_running(home.path(), &[("test", "p1", json!({}), Some("uploading"))]);
    let jobs = Jobs::new(home.path());
    let later = edit_server::files::now_ms() + 16 * 60_000;
    let still = jobs.still(later);
    assert_eq!(still.len(), 1);
    assert_eq!(
        edit_server::jobs::still_line(&still[0], later),
        "Job test:p1: running, nothing noted for 16 min (step uploading)"
    );
    assert_eq!(jobs.cut_short_unowned(later), vec!["test:p1".to_owned()]);
    let row = jobs.get("test:p1").unwrap();
    assert_eq!(row.state, State::Waiting);
    assert!(row.retry_at.is_some());
    // One this run holds is its own to note.
    jobs.begin("test", "p2", Map::new(), "", None);
    assert!(jobs.cut_short_unowned(later).is_empty());
    jobs.stop();
}

#[tokio::test]
async fn an_export_a_restart_cut_short_is_carried_on_or_crossed_off() {
    let _one = SERIAL.lock().await;
    let home = Home::new();
    let client = Client::open(&home);
    let app = Arc::clone(&client.app);
    let shared = client.new_project("Shared").await;
    let alone = client.new_project("Alone").await;
    // A share's export, its share carrying on; its timeline kept by the last run.
    let snapshot = edit_server::exports::snapshot_file(home.path(), &shared);
    std::fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
    std::fs::write(&snapshot, "{}").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&snapshot)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000_000))
        .unwrap();
    let share_args = |id: &str| {
        json!({
            "options": {}, "output": home.path().join(format!("{id}.mp4")),
            "snapshot": edit_server::exports::snapshot_file(home.path(), id), "share": true,
        })
    };
    left_running(
        home.path(),
        &[
            ("share", &shared, json!({}), Some("exporting")),
            ("export", &shared, share_args(&shared), Some("rendering")),
            ("export", &alone, share_args(&alone), Some("rendering")),
            (
                "export",
                "p-gone",
                json!({ "options": {}, "output": "/nowhere.mp4" }),
                None,
            ),
        ],
    );
    app.jobs.resume(edit_server::exports::resumers(&app)).await;
    assert!(
        app.jobs.get(&format!("export:{shared}")).is_none(),
        "its share carries it on"
    );
    assert!(
        !snapshot.exists(),
        "the last run's timeline for it is let go"
    );
    assert!(
        app.jobs.get("export:p-gone").is_none(),
        "its project is gone"
    );
    let kept = app.jobs.get(&format!("export:{alone}")).unwrap();
    assert_eq!(kept.state, State::Failed);
    assert_eq!(
        kept.build.as_deref(),
        Some(edit_server::config::current_build())
    );
    assert!(kept.error.unwrap().contains("share it again"));
    app.jobs.stop();
}

// ---------------------------------------------------------------- waits

#[tokio::test]
async fn a_wait_says_what_it_needs_and_ends_at_once_with_nothing_to_wait_on() {
    let _one = SERIAL.lock().await;
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Waited").await;
    let refused = client.get("/api/wait?what=export").await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert_eq!(refused.json()["error"], "Name the project.");
    let refused = client.get("/api/wait?what=soon").await;
    assert_eq!(
        refused.json()["error"],
        format!("wait for one of: {}", edit_server::waits::WHATS.join(", "))
    );
    let answer = client
        .get(&format!("/api/wait?what=export&project={id}"))
        .await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(
        answer.header("content-type"),
        Some("application/x-ndjson; charset=utf-8")
    );
    let said = lines(&answer);
    assert_eq!(
        said[0]["hello"]["build"],
        edit_server::config::current_build()
    );
    assert_eq!(
        said.last().unwrap()["end"],
        json!({ "state": "none", "line": "no export of it is running or just ended (edit export starts one)" })
    );
    // A full-quality file with no review link anywhere doesn't hang (#166).
    let full = lines(
        &client
            .get(&format!("/api/wait?what=full&project={id}"))
            .await,
    );
    assert_eq!(
        full.last().unwrap()["end"]["line"],
        "it has no review link yet (edit export --review makes one)"
    );
    let idle = lines(&client.get("/api/wait?what=idle").await);
    assert_eq!(
        idle.last().unwrap()["end"],
        json!({ "state": "done", "line": "nothing running on this machine" })
    );
    let task = lines(&client.get("/api/wait?what=task&task=t1").await);
    assert_eq!(
        task.last().unwrap()["end"]["line"],
        "no task t1 (render farm retired)"
    );
}

#[tokio::test]
async fn a_wait_follows_its_job_and_hears_whats_wrong_around_it() {
    let _one = SERIAL.lock().await;
    let home = Home::new();
    let client = Client::open(&home);
    let app = Arc::clone(&client.app);
    app.waits
        .timing
        .look_ms
        .store(20, std::sync::atomic::Ordering::Relaxed);
    let id = client.new_project("Followed").await;
    let key = app.jobs.begin("test", &id, Map::new(), "", Some("halfway"));
    let later = {
        let app = Arc::clone(&app);
        let key = key.clone();
        let id = id.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            app.feed.publish_about(
                "export",
                "the disk is nearly full",
                Some(&id),
                Severity::Warn,
                None,
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
            app.jobs.settle(&key, State::Done, None, None);
        })
    };
    let answer = tokio::time::timeout(
        PATIENCE,
        client.get(&format!("/api/wait?what=job&job={key}")),
    )
    .await
    .expect("the wait to end once its job is done");
    later.await.unwrap();
    let said = lines(&answer);
    assert_eq!(
        said[1]["status"],
        json!({ "state": "pending", "line": format!("{key}: halfway"), "data": { "job": key } })
    );
    let warned = said
        .iter()
        .find(|line| line.get("event").is_some())
        .expect("the warning heard");
    assert_eq!(warned["event"]["text"], "the disk is nearly full");
    let end = &said.last().unwrap()["end"];
    assert_eq!(end["state"], "done");
    assert_eq!(end["line"], format!("{key} done: halfway"));
}

/// A request from this machine's command: its peer the loopback.
fn local(method: Method, path: &str, body: Option<Value>, token: &str) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, HOST)
        .header("x-edit-token", token);
    if body.is_some() {
        request = request.header(header::CONTENT_TYPE, "application/json");
    }
    let mut request = request
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 50_000))));
    request
}

#[tokio::test]
async fn watches_are_held_here_for_this_machines_command_only() {
    let _one = SERIAL.lock().await;
    let home = Home::new();
    let client = Client::open(&home);
    let app = Arc::clone(&client.app);
    let id = client.new_project("Watched").await;
    let refusal = format!(
        "Use the local CLI on {} running this Edit.",
        edit_server::waits::THE_MACHINE
    );
    // Not from a peer it knows (a page, a proxy): refused.
    let refused = client
        .post("/api/watches", json!({ "what": "export", "project": id }))
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert_eq!(refused.json()["error"], refusal);
    let mut from_a_page = local(
        Method::POST,
        "/api/watches",
        Some(json!({ "what": "idle" })),
        &client.token,
    );
    from_a_page
        .headers_mut()
        .insert(header::ORIGIN, "http://127.0.0.1:7700".parse().unwrap());
    assert_eq!(client.send(from_a_page).await.status, StatusCode::FORBIDDEN);
    let mut proxied = local(Method::DELETE, "/api/watches/x", None, &client.token);
    proxied
        .headers_mut()
        .insert("x-forwarded-for", "10.0.0.2".parse().unwrap());
    assert_eq!(client.send(proxied).await.status, StatusCode::FORBIDDEN);
    // One that stays pending: a job still going.
    let key = app.jobs.begin("test", &id, Map::new(), "", Some("halfway"));
    let made = client
        .send(local(
            Method::POST,
            "/api/watches",
            Some(json!({ "what": "job", "job": key, "notify": false })),
            &client.token,
        ))
        .await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.text());
    let made = made.json();
    let watch_id = made["id"].as_str().unwrap().to_owned();
    assert_eq!(watch_id.len(), 8);
    assert_eq!(made["title"], format!("job {key}"));
    assert_eq!(made["spec"]["what"], "job");
    let listed = client.get("/api/watches").await.json();
    assert_eq!(listed["watches"][0]["id"], watch_id.as_str());
    assert_eq!(listed["watches"][0]["title"], format!("job {key}"));
    let kept: Value =
        serde_json::from_str(&std::fs::read_to_string(home.path().join("watches.json")).unwrap())
            .unwrap();
    assert_eq!(kept[0]["spec"]["job"], key.as_str());
    // Taken away by a start of its id.
    let gone = client
        .send(local(
            Method::DELETE,
            &format!("/api/watches/{}", &watch_id[..4]),
            None,
            &client.token,
        ))
        .await;
    assert_eq!(gone.json(), json!({ "removed": watch_id }));
    let again = client
        .send(local(
            Method::DELETE,
            &format!("/api/watches/{watch_id}"),
            None,
            &client.token,
        ))
        .await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
    assert_eq!(
        again.json()["error"],
        format!("no watch {watch_id} (edit watches lists them)")
    );
    // One already over is said at once and let go.
    let mut heard = app.feed.subscribe();
    let over = client
        .send(local(
            Method::POST,
            "/api/watches",
            Some(json!({ "what": "export", "project": id })),
            &client.token,
        ))
        .await;
    assert_eq!(over.json()["title"], "export of Watched");
    let told = next_of(&mut heard, "watch").await;
    assert_eq!(
        told.text,
        "export of Watched: nothing to wait for: no export of it is running or just ended (edit export starts one)"
    );
    assert_eq!(told.severity, Severity::Error);
    assert_eq!(told.data.as_ref().unwrap()["state"], "none");
    until("the ended watch let go", || {
        edit_server::waits::read_watches(home.path())
            .is_empty()
            .then_some(())
    })
    .await;
}

// ---------------------------------------------------------------- the feed

#[test]
fn a_finished_cancel_does_not_announce_a_late_failure() {
    let home = Home::new();
    let jobs = Jobs::new(home.path());
    let (send, received) = std::sync::mpsc::channel();
    jobs.on_notice(move |notice| send.send((notice.key.clone(), notice.why.clone())).unwrap());
    let start = || jobs.begin("export", "p", Map::new(), "", None);
    let key = start();
    jobs.cancelled(&key);
    jobs.end(&key);
    jobs.settle(&key, State::Failed, Some("late"), None);
    assert!(received.try_recv().is_err());
    assert!(jobs.get(&key).is_none());
    let next = start();
    jobs.settle(&next, State::Failed, Some("disk full"), None);
    assert_eq!(
        received.try_recv().unwrap(),
        (next, Some("disk full".into()))
    );
}

#[tokio::test]
async fn the_pages_events_and_stopped_jobs_are_said_on_the_feed() {
    let _one = SERIAL.lock().await;
    let home = Home::new();
    let client = Client::open(&home);
    let app = Arc::clone(&client.app);
    edit_server::events::attach(&app);
    let id = client.new_project("Bridged").await;
    let mut heard = app.feed.subscribe();
    let emit = |value: Value| app.store.events.emit_value(&value);
    emit(json!({ "type": "export", "id": id, "state": "running", "progress": 0.05 }));
    let started = next_of(&mut heard, "export").await;
    assert_eq!(started.text, "exporting");
    assert_eq!(started.project.as_ref().unwrap().name, "Bridged");
    let moving = next_of(&mut heard, "export").await;
    assert_eq!(moving.text, "exporting 5%");
    assert_eq!(moving.data.as_ref().unwrap()["progress"], 0.05);
    // Within the tenth: not said again.
    emit(json!({ "type": "export", "id": id, "state": "running", "progress": 0.07 }));
    emit(json!({ "type": "export", "id": id, "state": "running", "progress": 0.31 }));
    assert_eq!(next_of(&mut heard, "export").await.text, "exporting 31%");
    emit(
        json!({ "type": "export", "id": id, "state": "done", "progress": 1, "path": "/exports/Bridged.mp4" }),
    );
    let done = next_of(&mut heard, "export").await;
    assert_eq!(done.text, "export done: /exports/Bridged.mp4");
    assert_eq!(done.data.as_ref().unwrap()["path"], "/exports/Bridged.mp4");
    // A row that stops where people wait on it.
    let key = app.jobs.begin("export", &id, Map::new(), "", None);
    app.jobs
        .settle(&key, State::Failed, Some("the disk is full"), None);
    let failed = next_of(&mut heard, "export").await;
    assert_eq!(failed.text, "the export failed: the disk is full");
    assert_eq!(failed.severity, Severity::Error);
    assert_eq!(failed.data.as_ref().unwrap()["job"], key.as_str());
}

#[test]
fn progress_is_said_by_tenths_or_a_minute_on() {
    let feed = edit_server::events::Feed::default();
    let say = |fraction: f64| {
        feed.progress(
            "export",
            "export:p1",
            Some("p1"),
            fraction,
            "exporting",
            None,
        )
    };
    assert!(say(0.05));
    assert!(!say(0.07));
    assert!(say(0.12));
    assert!(!say(0.19));
    assert!(say(1.0));
    assert!(!say(1.0));
    let said = feed.recent(0, None);
    assert_eq!(said.len(), 3);
    assert_eq!(said[1].data.as_ref().unwrap()["progress"], 0.12);
}

// ---------------------------------------------------------------- the log and the timings

#[tokio::test]
async fn the_log_the_diagnostics_and_the_timings_answer_as_the_bun_server_does() {
    let _one = SERIAL.lock().await;
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Timed").await;
    // The UI's own problems, in the same log.
    let said = client
        .post(
            "/api/diagnostics/client",
            json!({ "level": "warn", "message": "the player stalled" }),
        )
        .await;
    assert_eq!(said.json(), json!({ "ok": true }));
    // A field it needs missing: refused as the body's shape (axum's 422, as the Bun server words it).
    assert_eq!(
        client
            .post("/api/diagnostics/client", json!({ "message": "no level" }))
            .await
            .status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let recent = client.get("/api/logs").await.json();
    let line = recent["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|line| line["message"] == "the player stalled")
        .expect("the UI's line kept");
    assert_eq!(line["level"], "warn");
    assert_eq!(line["area"], "ui");
    let after = line["at"].as_u64().unwrap();
    let later = client.get(&format!("/api/logs?since={after}")).await.json();
    assert!(later["lines"]
        .as_array()
        .unwrap()
        .iter()
        .all(|line| line["at"].as_u64().unwrap() > after));
    let from_file = client.get("/api/host/logs?area=ui&level=warn").await;
    assert_eq!(from_file.status, StatusCode::OK, "{}", from_file.text());
    let from_file = from_file.json();
    assert!(from_file["matched"].as_u64().unwrap() >= 1);
    assert_eq!(
        from_file["entries"].as_array().unwrap().last().unwrap()["message"],
        "the player stalled"
    );
    // The window's playback timings.
    let kept = client
        .post(
            "/api/diagnostics/timings",
            json!({ "timings": [
                { "name": "preview: smooth wait", "ms": [10, 20, "x", -1] },
                { "name": "not a preview", "ms": [5] },
            ] }),
        )
        .await;
    assert_eq!(kept.json(), json!({ "ok": true }));
    let diagnostics = client.get("/api/diagnostics").await.json();
    assert_eq!(diagnostics["version"], edit_server::config::current_build());
    assert_eq!(diagnostics["home"], home.path().to_string_lossy().as_ref());
    assert_eq!(diagnostics["claude"], Value::Null);
    let timing = diagnostics["timings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|one| one["name"] == "ui: preview: smooth wait")
        .expect("the window's timing kept");
    assert_eq!(timing["count"], 2);
    assert!(!diagnostics["timings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|one| one["name"] == "ui: not a preview"));
    // A job's timeline, open and ended.
    let job = trace::job(
        "export",
        "export",
        Options {
            id: Some("export-s2atst".to_owned()),
            subject: Some(id.clone()),
            title: Some("Timed".to_owned()),
            quiet: true,
            ..Options::default()
        },
    );
    let stage = job.child("render", Options::default());
    tokio::time::sleep(Duration::from_millis(5)).await;
    stage.end("ok", None);
    let open = client.get("/api/trace/open").await.json();
    let running = open["spans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|span| span["id"] == "export-s2atst")
        .expect("the open job");
    assert_eq!(running["outcome"], "running");
    job.end("ok", None);
    let line = client.get("/api/trace/timeline?id=s2atst").await.json();
    assert_eq!(line["job"]["id"], "export-s2atst");
    assert_eq!(line["rows"][1]["name"], "render");
    assert!(
        line["text"]
            .as_str()
            .unwrap()
            .starts_with("export export-s2atst · Timed"),
        "{}",
        line["text"]
    );
    let by_project = client
        .get(&format!("/api/trace/timeline?id={id}"))
        .await
        .json();
    assert_eq!(by_project["job"]["id"], "export-s2atst");
    assert_eq!(
        client
            .get("/api/trace/timeline?id=nothing-like-it")
            .await
            .json(),
        json!({ "job": null })
    );
    let timings = client.get("/api/trace/timings").await.json();
    assert!(timings["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|one| one["kind"] == "export" && one["count"] == 1));
    let its_lines = client.get("/api/host/logs?job=export-s2atst").await.json();
    assert_eq!(its_lines["job"]["id"], "export-s2atst");
    // What it can't answer here.
    let no_id = client.get("/api/trace/timeline").await;
    assert_eq!(no_id.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        client
            .get("/api/trace/timeline?id=x&since=soon")
            .await
            .json()["error"],
        "since=soon isn't a time: 30m, 2h, 1d, 1w"
    );
    assert_eq!(
        client.get("/api/host/logs?mac=studio").await.json()["error"],
        "reading another computer's log needs Edit signed in (edit login)"
    );
    assert_eq!(
        client.get("/api/host/logs?job=no-such-job").await.json()["error"],
        "no job no-such-job in the timings (edit timings lists the kinds; edit timeline <project> finds a project's)"
    );
    assert_eq!(
        client.get("/api/reports").await.json()["error"],
        "Only an admin can read the team's problem reports."
    );
}

#[test]
fn timings_are_set_aside_past_their_size_and_read_back_oldest_first() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(trace::FILE);
    let writer = trace::Writer::start(&path, 4_000, 2).unwrap();
    for n in 0..120 {
        let record: SpanRecord = serde_json::from_value(json!({
            "id": format!("s{n}"), "job": "export-abc", "parent": "export-abc", "kind": "export",
            "name": "chunk", "start": 1_000 + n, "ms": 10, "wait_ms": 0, "outcome": "ok",
        }))
        .unwrap();
        writer.write(&record);
        // Written a batch at a time (each second, as the server does), set aside between batches.
        if n % 20 == 19 {
            writer.flush();
        }
    }
    assert!(path.exists());
    assert!(dir.path().join(format!("{}.1", trace::FILE)).exists());
    assert!(dir.path().join(format!("{}.2", trace::FILE)).exists());
    assert!(!dir.path().join(format!("{}.3", trace::FILE)).exists());
    let read = edit_server::trace_read::read(dir.path(), 0);
    assert!(!read.is_empty() && read.len() < 120);
    // Oldest first, and the newest kept.
    assert_eq!(read.last().unwrap().id, "s119");
    assert!(read.windows(2).all(|pair| pair[0].start < pair[1].start));
}
