#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::cell::Cell;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::sync::OnceLock;

use serde_json::json;

use super::*;
use crate::App;

thread_local! {
    static LEFT: Cell<Option<usize>> = const { Cell::new(None) };
}

/// Stops a run where power went, once its given number of steps is done.
pub(super) fn step() {
    LEFT.with(|left| match left.get() {
        Some(0) => std::panic::resume_unwind(Box::new("cut off")),
        Some(more) => left.set(Some(more - 1)),
        None => {}
    });
}

/// `clear`, cut off after `steps`; whether it was.
fn cut_after(home: &Path, steps: usize) -> bool {
    LEFT.with(|left| left.set(Some(steps)));
    let cut = std::panic::catch_unwind(|| clear(home)).is_err();
    LEFT.with(|left| left.set(None));
    cut
}

const DROPPED: &[u8] = b"footage dropped into a project";
const UP: &str = "11111111-aaaa";
const CHANGED: &str = "22222222-bbbb";

fn put(at: &Path, bytes: impl AsRef<[u8]>) {
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::fs::write(at, bytes).unwrap();
}

/// A project's file as the store writes one, with `media`.
fn project(home: &Path, id: &str, media: Value) {
    static MADE: OnceLock<Value> = OnceLock::new();
    let made = MADE.get_or_init(|| {
        std::thread::spawn(|| {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let _on = runtime.enter();
            let home = tempfile::tempdir().unwrap();
            let app = App::open(&crate::Config::new(home.path())).unwrap();
            let style = edit_core::Style::Bodycam;
            let live = app
                .store
                .create_as("Made up", style, edit_core::Settings::default(), false)
                .unwrap();
            serde_json::to_value(&*live.project).unwrap()
        })
        .join()
        .unwrap()
    });
    let mut one = made.clone();
    one["id"] = json!(id);
    one["name"] = json!(id);
    one["media"] = media;
    let read: edit_core::Project = serde_json::from_value(one).unwrap();
    let text = crate::store::compact(&read).unwrap();
    put(&home.join(format!("projects/{id}.json")), text);
}

fn media(id: &str, path: &str, cloud: Value) -> Value {
    let mut one = json!({"id": id, "name": id, "path": path, "kind": "video", "duration": 1.0});
    if !cloud.is_null() {
        one["cloud"] = cloud;
    }
    one
}

fn in_cloud(name: &str) -> Value {
    json!({"source": "drive:abcdef123", "original": format!("edit/originals/{name}"),
        "proxy": format!("edit/proxies/{name}"), "size": 9})
}

fn mtime_ms(at: &Path) -> f64 {
    let at = std::fs::metadata(at).unwrap().modified().unwrap();
    at.duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        * 1000.0
}

fn stamp(at: &Path) -> Value {
    let file = std::fs::metadata(at).unwrap();
    json!({"device": file.dev(), "inode": file.ino(), "change": file.ctime(), "changeNs": file.ctime_nsec(),
        "mtime": file.mtime(), "mtimeNs": file.mtime_nsec(), "bytes": file.len()})
}

fn exported(at: &Path, mark: Value) -> Value {
    let mut row = json!({"path": at, "name": "x.mp4", "finished_ms": 1, "seconds": 1.0, "bytes": 4,
        "frames": 1, "format": "h264"});
    row.as_object_mut()
        .unwrap()
        .extend(mark.as_object().unwrap().clone());
    row
}

/// The cloud's record, written after the projects it's of.
fn synced(home: &Path, ids: &[&str], dirty: &[&str]) {
    let mut all = Map::new();
    for id in ids {
        all.insert((*id).to_owned(), json!({"rev": 3, "dirty": false}));
    }
    for id in dirty {
        all.insert((*id).to_owned(), json!({"rev": 3, "dirty": true}));
    }
    put(
        &home.join("cloud/projects.json"),
        Value::Object(all).to_string(),
    );
}

fn script(home: &Path, id: &str, ledger: &mut Value) {
    let dir = home.join("script/scripts").join(id);
    let body = json!({"id": id, "status": "ready", "originalPath": dir.join("drive/01.mp4")});
    put(&dir.join("script.json"), body.to_string());
    put(&dir.join("proxy.mp4"), b"preview");
    put(&dir.join("chat.json"), b"[]");
    put(&dir.join("drive/01.mp4"), b"recording");
    put(&dir.join("pieces/1.mp4"), b"piece");
    let shared = json!([{"file": "drive/01.mp4", "key": "edit/originals/drive/x/01.mp4"}]);
    put(&dir.join("edit-shared.json"), shared.to_string());
    let mut files = Map::new();
    for name in ["proxy.mp4", "chat.json", "edit-shared.json"] {
        let at = dir.join(name);
        files.insert(
            name.to_owned(),
            json!({"key": format!("scripts/{id}/{name}"), "size": std::fs::metadata(&at).unwrap().len(),
                "mtime": script_cloud::mtime(&at)}),
        );
    }
    let hash = hash_of(&dir.join("script.json")).unwrap();
    ledger["scripts"][id] = json!({"rev": 2, "body": hash, "files": files});
}

struct Fixture {
    _temp: tempfile::TempDir,
    home: PathBuf,
    outside: PathBuf,
}

/// What the person's Edit might hold: `up` and `papers` are in the cloud; `dirty`, `local`, `going` and `aside` aren't.
fn fixture() -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (home, outside) = (root.join("home"), root.join("elsewhere"));
    let at = |name: &str| home.join(name);
    let here = |name: &str| text(&home.join(name));
    put(&outside.join("camera.mov"), b"the person's own");
    put(&outside.join("saved.mp4"), b"kept");

    let hash = hex(&Sha256::digest(DROPPED));
    let dropped = json!({"source": format!("sha256:{hash}"), "size": DROPPED.len(),
        "original": format!("edit/originals/sha256/{hash}/clip.mp4"), "proxy": "edit/proxies/clip.mp4"});
    let mut drawn = media(
        "m4",
        &here("media/up/effect-renders/title.mp4"),
        in_cloud("title.mp4"),
    );
    drawn["effect"] = json!("title");
    drawn["effect_key"] = json!("k1");
    let stream = "http://127.0.0.1:7700/api/cloud/preview?key=edit%2Fproxies%2Fclip.mp4";
    project(
        &home,
        "up",
        json!([
            media("m1", stream, dropped),
            media(
                "m2",
                &here("media/up/voice-over/take.mp3"),
                in_cloud("take.mp3")
            ),
            media("m3", &text(&outside.join("camera.mov")), Value::Null),
            drawn,
            media(
                "m5",
                &here(&format!("script/scripts/{UP}/proxy.mp4")),
                in_cloud("case.mp4")
            ),
        ]),
    );
    put(&at("media/up/clip.mp4"), DROPPED);
    for name in [
        "voice-over/take.mp3",
        "voice-over/unused.mp3",
        "effect-renders/title.mp4",
        "effects/title/scene.html",
        "chat-pictures/one.png",
        "uploads.json",
    ] {
        put(&at("media/up").join(name), b"{}");
    }
    put(&at("projects/up.chat.json"), b"{}");
    put(&at("projects/up~checker.chat.json"), b"{}");
    put(&at("projects/history/up/1.json"), b"{}");
    put(&at("projects/changes/up.jsonl"), b"{}");
    put(&at("projects/revs/up.json"), b"{}");
    put(&at("projects/deleted/old-17.json"), b"{}");
    put(&at("research/up/index.json"), b"[]");
    put(&at("research/up/0123456789abcdef.jpg"), b"picture");
    let sent = json!({"lists": {"index.json": mtime_ms(&at("research/up/index.json"))},
        "images": ["0123456789abcdef.jpg"]});
    put(&at("research/up/cloud.json"), sent.to_string());

    project(&home, "papers", json!([]));
    put(&at("media/papers/files/notes.pdf"), b"never went up");

    project(
        &home,
        "dirty",
        json!([
            media("m1", &here("media/dirty/own.mp4"), Value::Null),
            media("m2", &here("cache/cloud/proxies/b.mp4"), in_cloud("b.mp4")),
        ]),
    );
    put(&at("media/dirty/own.mp4"), b"only here");
    put(&at("media/dirty/voice-over/a.mp3"), b"its own");
    put(&at("projects/dirty.chat.json"), b"{}");
    project(&home, "local", json!([]));
    project(
        &home,
        "going",
        json!([media(
            "m1",
            &here("media/going/shot.mov"),
            in_cloud("shot.mov")
        )]),
    );
    put(&at("media/going/shot.mov"), b"on its way");
    let upload = json!([
        {"key": "upload:-:1", "kind": "upload", "project": "-", "state": "failed",
            "args": {"file": at("media/going/shot.mov"), "originalKey": "edit/originals/shot.mov"}},
        {"key": "upload:-:2", "kind": "upload", "project": "-", "state": "done",
            "args": {"file": at("media/up/clip.mp4"), "originalKey": "edit/originals/gone.mp4"}},
    ]);
    put(&at("jobs.json"), upload.to_string());
    put(&at("projects/kept/aside/Case.json"), b"{\"media\":[]}");
    synced(&home, &["up", "papers", "going"], &["dirty"]);

    let mut ledger = json!({"scripts": {}});
    script(&home, UP, &mut ledger);
    script(&home, CHANGED, &mut ledger);
    put(&at("script/cloud/ledger.json"), ledger.to_string());
    let changed = at("script/scripts").join(CHANGED).join("script.json");
    put(&changed, b"{\"status\":\"ready\",\"title\":\"changed\"}");
    put(&at("script/kept/old-5/script.json"), b"{}");
    put(&at("script/claude/note.txt"), b"x");
    put(&at("script/reviews/notes.json"), b"{\"owed\":{}}");
    symlink("script", at("writer")).unwrap();

    let doc = |waiting: bool| json!({"body": {}, "rev": 1, "waiting": waiting}).to_string();
    put(&at("team-docs/ideas/sent.json"), doc(false));
    put(&at("team-docs/ideas/typed.json"), doc(true));
    put(&at("team-docs/ideas/_list.json"), b"{}");
    put(&at("voice/v1/project.json"), b"{}");
    put(&at("teaching-queue.json"), b"[{\"id\":\"l1\"}]");

    for name in [
        "cloud/originals/a.mp4",
        "cloud/proxies/b.mp4",
        "cloud/blocks/ab/1",
        "export-chunks/up/1.mp4",
        "fedcba9876543210/transcript.json",
        "mystery/thing",
    ] {
        put(&at("cache").join(name), b"x");
    }
    for name in ["exports/made.mp4", "exports/dropped.mp4"] {
        put(&at(name), b"film");
    }
    put(&outside.join("Edit/share.mp4"), b"film");
    let listed = json!({"up": [
        exported(&at("exports/made.mp4"), json!({"managed": stamp(&at("exports/made.mp4"))})),
        exported(&outside.join("Edit/share.mp4"), json!({"managed": stamp(&outside.join("Edit/share.mp4"))})),
        exported(&outside.join("saved.mp4"), json!({"saved": true})),
    ]});
    put(&at("exports.json"), listed.to_string());

    for name in [
        ".api-token",
        "holder-id",
        "bin/tool",
        "claude-plan.json",
        "icon.json",
        "leaving.json",
        "logs/running.json",
        "strange/thing",
        "agent/claude-models.json",
        // And what goes.
        "agent/workspace/session/note",
        "logs/edit.log",
        "logs/shipped.json.12-3.tmp",
        "memory/record.jsonl",
        "opened.json",
        "hashes.json",
        "reviews.json",
    ] {
        put(&at(name), b"{}");
    }
    put(
        &at("signed-in.json"),
        b"{\"sub\":null,\"last\":\"a\",\"others\":[]}",
    );
    Fixture {
        _temp: temp,
        home,
        outside,
    }
}

/// Every file and link under `root`, by name.
fn files(root: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            if entry.file_type().unwrap().is_dir() {
                stack.push(entry.path());
            } else {
                out.insert(text(entry.path().strip_prefix(root).unwrap()));
            }
        }
    }
    out
}

fn left() -> BTreeSet<String> {
    let mut out: BTreeSet<String> = [
        ".api-token",
        "agent/claude-models.json",
        "bin/tool",
        "cache/cloud/proxies/b.mp4",
        "cache/mystery/thing",
        "claude-plan.json",
        "cloud/projects.json",
        "exports/dropped.mp4",
        "holder-id",
        "icon.json",
        "jobs.json",
        "leaving.json",
        "logs/running.json",
        "media/dirty/own.mp4",
        "media/dirty/voice-over/a.mp3",
        "media/going/shot.mov",
        "media/papers/files/notes.pdf",
        "projects/dirty.chat.json",
        "projects/dirty.json",
        "projects/going.json",
        "projects/kept/aside/Case.json",
        "projects/local.json",
        "reviews.json",
        "script/cloud/ledger.json",
        "script/kept/old-5/script.json",
        "signed-in.json",
        "strange/thing",
        "team-docs/ideas/typed.json",
        "teaching-queue.json",
        "voice/v1/project.json",
        "writer",
    ]
    .iter()
    .map(|name| (*name).to_owned())
    .collect();
    for name in [
        "chat.json",
        "drive/01.mp4",
        "edit-shared.json",
        "pieces/1.mp4",
        "proxy.mp4",
        "script.json",
    ] {
        out.insert(format!("script/scripts/{CHANGED}/{name}"));
    }
    out
}

/// dirty, local, going, aside, papers' document, the changed script, the script kept aside, the idea, the voice-over,
/// the lesson and the export nobody can account for.
const KEPT: u32 = 11;

fn done(kept: u32) -> Cleared {
    Cleared {
        kept,
        ..Cleared::default()
    }
}

#[tokio::test]
async fn the_teams_copies_go_and_everything_not_in_the_cloud_stays_and_opens_again() {
    let fixture = fixture();
    let home = &fixture.home;
    assert_eq!(clear(home), done(KEPT));
    assert_eq!(files(home), left());
    assert_eq!(
        files(&fixture.outside),
        ["camera.mov", "saved.mp4"].map(str::to_owned).into(),
        "only the export Edit named itself goes from outside"
    );
    let saved = read(&home.join("cloud/projects.json")).unwrap().unwrap();
    let mut ids: Vec<&String> = saved.as_object().unwrap().keys().collect();
    ids.sort();
    assert_eq!(ids, ["dirty", "going"]);
    let ledger = read(&home.join("script/cloud/ledger.json"))
        .unwrap()
        .unwrap();
    assert!(ledger["scripts"].get(UP).is_none() && ledger["scripts"].get(CHANGED).is_some());

    assert_eq!(clear(home), done(KEPT), "again, the same");
    assert_eq!(files(home), left());

    let app = App::open(&crate::Config::new(home)).unwrap();
    let mut open: Vec<String> = app.store.list().into_iter().map(|one| one.id).collect();
    open.sort();
    assert_eq!(open, ["dirty", "going", "local"]);
    assert_eq!(app.store.get("dirty").unwrap().project.media.len(), 2);
    app.jobs.stop();
}

#[test]
fn cut_off_anywhere_the_next_run_finishes_it_with_the_same_answer() {
    let mut steps = 0;
    loop {
        let fixture = fixture();
        if !cut_after(&fixture.home, steps) {
            break;
        }
        assert_eq!(clear(&fixture.home), done(KEPT), "cut after {steps}");
        assert_eq!(files(&fixture.home), left(), "cut after {steps}");
        assert_eq!(files(&fixture.outside).len(), 2, "cut after {steps}");
        steps += 1;
    }
    assert!(steps > 40, "{steps} places to cut");
}

#[test]
fn what_cant_be_deleted_is_said_without_paths_and_holds_its_project_back() {
    let fixture = fixture();
    let home = &fixture.home;
    let locked = home.join("media/up/voice-over");
    let set = |mode| {
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    set(0o500);
    if std::fs::write(locked.join("probe"), b"x").is_ok() {
        return; // root: nothing is locked to it
    }
    let first = clear(home);
    set(0o700);
    assert_eq!(first.kept, KEPT);
    assert_eq!(first.failed, ["2 footage copies couldn't be removed"]);
    assert!(
        home.join("projects/up.json").exists(),
        "it says what they were"
    );
    assert!(
        !home.join("media/up/clip.mp4").exists(),
        "the rest carries on"
    );
    assert_eq!(clear(home), done(KEPT));
    assert_eq!(files(home), left());
}

#[test]
fn with_everything_in_the_cloud_the_records_go_too() {
    let fixture = fixture();
    let home = &fixture.home;
    for name in ["dirty", "local", "going"] {
        std::fs::remove_file(home.join(format!("projects/{name}.json"))).unwrap();
        let _ = std::fs::remove_dir_all(home.join("media").join(name));
    }
    for name in ["projects/kept", "media/papers", "voice", "script/kept"] {
        std::fs::remove_dir_all(home.join(name)).unwrap();
    }
    std::fs::remove_dir_all(home.join("script/scripts").join(CHANGED)).unwrap();
    for name in [
        "team-docs/ideas/typed.json",
        "teaching-queue.json",
        "exports/dropped.mp4",
    ] {
        std::fs::remove_file(home.join(name)).unwrap();
    }
    assert_eq!(clear(home), done(0));
    let stays = [
        ".api-token",
        "agent/claude-models.json",
        "bin/tool",
        "cache/mystery/thing",
        "claude-plan.json",
        "holder-id",
        "icon.json",
        "leaving.json",
        "logs/running.json",
        "signed-in.json",
        "strange/thing",
        "writer",
    ];
    assert_eq!(files(home), stays.map(str::to_owned).into());
}

#[test]
fn links_are_never_followed_out_of_the_home() {
    let fixture = fixture();
    let (home, outside) = (&fixture.home, &fixture.outside);
    put(&outside.join("folder/mine.mp4"), b"mine");
    let folder = outside.join("folder");
    symlink(&folder, home.join("media/up/voice-over/linked")).unwrap();
    symlink(outside.join("camera.mov"), home.join("media/up/linked.mov")).unwrap();
    symlink(&folder, home.join("cache/export-chunks/linked")).unwrap();
    symlink(&folder, home.join("cache/playback")).unwrap();
    symlink(&folder, home.join("library")).unwrap();
    symlink(&folder, home.join("media/linked")).unwrap();
    let was = files(outside);
    let cleared = clear(home);
    // The dropped-in link isn't the cloud's: it stays, with its project's name on it.
    assert_eq!(cleared.kept, KEPT + 1);
    assert_eq!(cleared.failed.len(), 1, "{:?}", cleared.failed);
    assert!(!cleared.failed[0].contains('/'));
    assert!(!there(&home.join("media/up/voice-over/linked")));
    assert!(!there(&home.join("cache/export-chunks")));
    for name in [
        "cache/playback",
        "library",
        "media/linked",
        "media/up/linked.mov",
    ] {
        assert!(there(&home.join(name)), "{name}");
    }
    let mut now = was;
    now.remove("Edit/share.mp4");
    assert_eq!(files(outside), now);

    // The footage folder itself, moved by hand: nothing through it.
    let other = self::fixture();
    let moved = other.outside.join("media");
    std::fs::rename(other.home.join("media"), &moved).unwrap();
    symlink(&moved, other.home.join("media")).unwrap();
    let was = files(&moved);
    assert_eq!(clear(&other.home).failed.len(), 1);
    assert_eq!(files(&moved), was);
}

#[test]
fn a_cache_moved_elsewhere_is_cleared_there_and_waited_for_when_its_gone() {
    let fixture = fixture();
    let (home, moved) = (&fixture.home, fixture.outside.join("edit-cache"));
    std::fs::rename(home.join("cache"), &moved).unwrap();
    symlink(&moved, home.join("cache")).unwrap();
    put(&moved.join("holiday.jpg"), b"theirs");
    let away = fixture.outside.join("unplugged");
    std::fs::rename(&moved, &away).unwrap();
    let first = clear(home);
    assert!(first.waiting && first.failed.is_empty());
    assert_eq!(first.kept, KEPT);
    assert!(!home.join("projects/up.json").exists(), "the rest is done");
    assert!(home.join("jobs.json").exists());

    std::fs::rename(&away, &moved).unwrap();
    assert_eq!(clear(home), done(KEPT));
    assert_eq!(
        files(&moved),
        ["cloud/proxies/b.mp4", "holiday.jpg", "mystery/thing"]
            .map(str::to_owned)
            .into()
    );
    assert!(there(&home.join("cache")), "where they put it stays");

    // A folder with nothing only Edit's cache has isn't known to be one, whatever its folders are called.
    let other = self::fixture();
    let photos = other.outside.join("photos");
    put(&photos.join("thumbnails/a.jpg"), b"theirs");
    std::fs::remove_dir_all(other.home.join("cache")).unwrap();
    symlink(&photos, other.home.join("cache")).unwrap();
    let cleared = clear(&other.home);
    assert_eq!((cleared.failed.len(), cleared.waiting), (1, false));
    assert!(photos.join("thumbnails/a.jpg").exists());
}

#[test]
fn a_moved_cache_cut_off_anywhere_is_still_known() {
    for steps in 0.. {
        let fixture = fixture();
        let (home, moved) = (&fixture.home, fixture.outside.join("edit-cache"));
        std::fs::rename(home.join("cache"), &moved).unwrap();
        symlink(&moved, home.join("cache")).unwrap();
        let cut = cut_after(home, steps);
        assert_eq!(clear(home), done(KEPT), "cut after {steps}");
        assert_eq!(files(&moved).len(), 2, "cut after {steps}");
        if !cut || steps > 14 {
            break;
        }
    }
}

#[test]
fn someone_else_having_used_it_leaves_all_that_isnt_shown_to_be_in_the_cloud() {
    for who in [
        Some(b"{\"sub\":null,\"last\":\"a\",\"others\":[\"b\"]}"),
        None,
    ] {
        let fixture = fixture();
        let home = &fixture.home;
        match who {
            Some(who) => put(&home.join("signed-in.json"), who),
            None => std::fs::remove_file(home.join("signed-in.json")).unwrap(),
        }
        let first = clear(home);
        for gone in [
            "projects/up.json",
            "media/up/clip.mp4",
            "media/up/voice-over/take.mp3",
            "media/up/effect-renders/title.mp4",
            "research/up/index.json",
            "team-docs/ideas/sent.json",
            "cache/cloud/originals/a.mp4",
            "cache/fedcba9876543210/transcript.json",
        ] {
            assert!(!home.join(gone).exists(), "{gone}");
        }
        assert!(!home.join("script/scripts").join(UP).exists());
        for stays in [
            "projects/up.chat.json",
            "projects/history/up/1.json",
            "media/up/voice-over/unused.mp3",
            "media/up/effects/title/scene.html",
            "media/up/chat-pictures/one.png",
            "exports/made.mp4",
            "exports.json",
            "agent/workspace/session/note",
            "logs/edit.log",
            "jobs.json",
        ] {
            assert!(home.join(stays).exists(), "{stays}");
        }
        assert!(fixture.outside.join("Edit/share.mp4").exists());
        // up's chats and made files, the trash, and Edit's two exports besides.
        assert_eq!(first, done(KEPT + 4));
        assert_eq!(clear(home), first);
    }
}

#[test]
fn what_cant_be_read_keeps_what_it_describes() {
    // What's still uploading: every project, script and copy may be the only one.
    let one = fixture();
    put(&one.home.join("jobs.json"), b"{cut sh");
    clear(&one.home);
    for name in [
        "projects/up.json",
        "media/up/clip.mp4",
        "cache/cloud/originals/a.mp4",
    ] {
        assert!(one.home.join(name).exists(), "{name}");
    }
    assert!(one.home.join("script/scripts").join(UP).exists());
    // Nor once the next start has set the list aside and begun another.
    let aside = format!("jobs.json.broken-{}", crate::files::now_ms());
    std::fs::rename(one.home.join("jobs.json"), one.home.join(aside)).unwrap();
    clear(&one.home);
    assert!(one.home.join("media/up/clip.mp4").exists());
    // What's in the cloud: every project, with the script one plays from; docs have their own record.
    let two = fixture();
    put(&two.home.join("cloud/projects.json"), b"{cut sh");
    clear(&two.home);
    assert!(two.home.join("projects/up.json").exists());
    assert!(two.home.join("media/up/clip.mp4").exists());
    assert!(!two.home.join("team-docs/ideas/sent.json").exists());
    assert_eq!(read(&two.home.join("cloud/projects.json")), Err(()));
}

#[test]
fn a_project_written_after_the_clouds_record_or_with_footage_not_up_stays() {
    let fixture = fixture();
    let home = &fixture.home;
    let own = home.join("projects/up.json");
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    std::fs::File::open(&own)
        .unwrap()
        .set_modified(later)
        .unwrap();
    for _ in 0..2 {
        assert_eq!(clear(home).kept, KEPT + 1);
        assert!(home.join("media/up/clip.mp4").exists());
    }
    // Written again for the projects that went, the record still says so.
    let saved = read(&home.join("cloud/projects.json")).unwrap().unwrap();
    assert_eq!(saved["up"]["dirty"], json!(true));

    let other = self::fixture();
    let still = other.home.join("media/up/new.mp4");
    put(&still, b"never uploaded");
    project(
        &other.home,
        "up",
        json!([media("m", &text(&still), Value::Null)]),
    );
    synced(&other.home, &["up", "papers", "going"], &["dirty"]);
    assert_eq!(clear(&other.home).kept, KEPT + 1);
    assert!(still.exists() && other.home.join("projects/up.json").exists());
}

#[test]
fn a_dropped_file_the_cloud_doesnt_have_stays_and_counts_once() {
    let fixture = fixture();
    let home = &fixture.home;
    put(&home.join("media/up/other.mp4"), b"something else dropped");
    // As long as the one the cloud has, and not it.
    put(
        &home.join("media/up/same-size.mp4"),
        vec![b'x'; DROPPED.len()],
    );
    for _ in 0..2 {
        assert_eq!(clear(home), done(KEPT + 1));
        assert!(home.join("media/up/other.mp4").exists());
        assert!(home.join("media/up/same-size.mp4").exists());
        assert!(!home.join("media/up/clip.mp4").exists());
    }
}

#[test]
fn a_folder_that_isnt_edits_home_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let plain = temp.path().join("plain");
    put(&plain.join("projects/a.json"), b"{}");
    put(&plain.join("cache/export-chunks/a"), b"x");
    let was = files(&plain);
    assert_eq!(clear(&plain).failed.len(), 1);
    assert_eq!(files(&plain), was);
    assert_eq!(clear(&temp.path().join("none")).failed.len(), 1);

    let fixture = fixture();
    let link = temp.path().join("link");
    symlink(&fixture.home, &link).unwrap();
    let was = files(&fixture.home);
    assert_eq!(clear(&link).failed.len(), 1);
    assert_eq!(files(&fixture.home), was);
}

#[test]
fn a_script_with_a_recording_only_here_stays_whole() {
    let fixture = fixture();
    let dir = fixture.home.join("script/scripts").join(UP);
    put(&dir.join("drive/02.r3d"), b"only here");
    // The Finder's own files are nobody's work.
    put(&fixture.home.join("media/up/effects/.DS_Store"), b"x");
    put(&fixture.home.join("voice/.DS_Store"), b"x");
    assert_eq!(clear(&fixture.home), done(KEPT + 1));
    assert!(dir.join("script.json").exists() && dir.join("drive/01.mp4").exists());
    assert!(!there(&fixture.home.join("media/up")));
}
