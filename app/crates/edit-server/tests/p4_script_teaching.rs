//! A channel's lanes as its agents read and keep them (lanes.rs), against a mock Convex that holds the library. Nothing
//! here reads or teaches a real channel.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice
)]

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex as StdMutex};

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use common::{Client, Home};
use edit_server::lanes::{self, Place, Teach};
use edit_server::script::styles;
use edit_server::skills::{self, Skill};
use edit_server::App;
use serde_json::{json, Value};

/// The library as Convex keeps it: by key, the item and its newest text.
#[derive(Default)]
struct World {
    library: BTreeMap<String, Value>,
    channels: Vec<Value>,
    groups: Vec<Value>,
    /// Another computer has the script open.
    locked: bool,
}
type Shared = Arc<StdMutex<World>>;

/// The channel groups' index is the process's (`addons::index`): these tests take turns with it.
static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn convex(State(world): State<Shared>, Json(body): Json<Value>) -> Response {
    let args = body["args"].clone();
    let key = args["key"].as_str().unwrap_or_default().to_owned();
    let mut world = world.lock().unwrap();
    let item = |key: &str, one: &Value| json!({ "key": key, "kind": key.split(':').next(), "name": one["name"], "note": one["note"], "current": one["n"], "latest": one["n"], "archived": false, "at": 1.0 });
    let value = match body["path"].as_str().unwrap_or_default() {
        "channels:listChannels" => json!(world.channels),
        "channels:getChannel" => json!(world.channels.iter().find(|one| one["key"] == key)),
        "groups:listGroups" => json!(world.groups),
        "edit:listLibrary" => world
            .library
            .iter()
            .filter(|(key, _)| key.starts_with(&format!("{}:", args["kind"].as_str().unwrap())))
            .map(|(key, one)| item(key, one))
            .collect(),
        "edit:libraryVersion" => world.library.get(&key).map_or(Value::Null, |one| {
            json!({ "item": item(&key, one), "version": { "key": key, "n": one["n"], "text": one["text"], "reason": one["reason"], "at": 1.0 } })
        }),
        "edit:saveLibraryVersion" => {
            let n = world.library.get(&key).map_or(0, |one| one["n"].as_u64().unwrap()) + 1;
            let mut one = args.clone();
            one["n"] = json!(n);
            world.library.insert(key, one);
            json!({ "n": n })
        }
        "edit:archiveLibrary" => {
            world.library.remove(&key);
            Value::Null
        }
        "edit:acquireLock" if world.locked => json!({ "acquired": false, "heldBy": "Another Mac" }),
        "edit:acquireLock" => json!({ "acquired": true, "token": "lock" }),
        _ => Value::Null,
    };
    Json(json!({ "status": "success", "value": value })).into_response()
}

async fn mock() -> (String, Shared) {
    let world: Shared = Arc::default();
    let router = Router::new()
        .route("/v1/cloud/convex", post(convex))
        .route("/v1/cloud/scripts/convex", post(convex))
        .with_state(Arc::clone(&world));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (base, world)
}

fn channel(key: &str, title: &str, handle: &str, script: &str) -> Value {
    json!({
        "key": key, "title": title, "handle": handle, "youtubeId": "UCaaaa", "archived": false, "compilation": false,
        "lanes": { "ideas": "", "thumbnails": "", "script": script, "edit": "" },
    })
}

/// Signed in to the mock (a relay token, so a teacher), a lesson's check finding what `clashes` says.
fn open(home: &Home, base: &str, clashes: Value) -> Client {
    let client = Client::open(home);
    client.app.accounts.configure(|settings| {
        settings.url = base.to_owned();
        settings.relay_token = Some("test-token".to_owned());
        settings.open_browser = false;
        settings.desktop_notices = false;
    });
    client.app.relay.set_url(base);
    client.app.asks.stand_in(Arc::new(move |_| {
        Ok(json!({ "conflicts": clashes, "scope_problems": [] }).to_string())
    }));
    client
}

/// Signed out: what's taught is as the test says, never read from a cloud.
fn signed_out(home: &Home) -> Client {
    let client = Client::open(home);
    client
        .app
        .accounts
        .configure(|settings| settings.relay_token = None);
    client
}

fn lesson(place: &str, name: &str, text: &str, note: Option<&str>) -> Skill {
    let mut skill = Skill::new(name, text);
    skill.key = Some(format!("skill:@{place}/{name}"));
    skill.note = note.map(str::to_owned);
    skill
}

fn script_section(app: &App, channel: &str, style: Option<&str>) -> String {
    lanes::section(app, Some(channel), "script", Teach::Nothing, style)
}

#[tokio::test]
async fn a_scripts_writer_reads_the_channels_lessons_whole_and_its_own_style_alone() {
    let _one_at_a_time = ONE_AT_A_TIME.lock().await;
    let home = Home::new();
    let client = signed_out(&home);
    let app = &client.app;
    app.channels.use_for_tests(
        vec![channel("ted", "Inspector Ted", "inspectorted", "")],
        Vec::new(),
    );
    let insanity = styles::compose(
        "Dr Insanity",
        "Calm, clinical voice.",
        &["a ref\nHe knew.".to_owned()],
        styles::MOST,
    );
    let classic = styles::compose("Classic", "Plain storytelling.", &[], styles::MOST);
    let place = "ted--script";
    let mut taught = vec![
        lesson(place, "names-first", "Say the suspect's name first.", None),
        lesson(
            place,
            "intro-guide",
            "Open on the confession, always.",
            Some("When writing the intro"),
        ),
        lesson(
            place,
            "style-dr-insanity",
            &insanity,
            Some("A script style"),
        ),
        lesson(place, "style-classic", &classic, Some("A script style")),
        lesson(place, "style-default", "style-classic", None),
        lesson("ted--edit", "captions", "White captions.", None),
        Skill::new("global", "The edit's house."),
    ];
    skills::use_for_tests(app, taught.clone(), Vec::new(), true);

    let picked = script_section(app, "ted", Some("style-dr-insanity"));
    for said in [
        "everything this channel's scripts are made from",
        "THIS CHANNEL: Inspector Ted (@inspectorted), on YouTube.",
        "- names-first: Say the suspect's name first.",
        "## intro-guide (When writing the intro)\nOpen on the confession, always.",
        "THIS SCRIPT'S STYLE: Dr Insanity.",
        "Calm, clinical voice.",
        "He knew.",
        "not this script's unless the producer asks for one: Classic.",
    ] {
        assert!(picked.contains(said), "{said}\n{picked}");
    }
    for never in [
        "Plain storytelling.",
        "- style-default",
        "## style-dr-insanity",
        "White captions.",
        "The edit's house.",
        "read_skill",
        "ISN'T TAUGHT",
        "COULDN'T BE READ",
    ] {
        assert!(!picked.contains(never), "{never}\n{picked}");
    }
    let fallback = script_section(app, "ted", None);
    assert!(
        fallback.contains("THIS SCRIPT'S STYLE: Classic (the channel's default)."),
        "{fallback}"
    );
    // The other lanes never see a script's teaching.
    let ideas = lanes::section(app, Some("ted"), "ideas", Teach::Tools, None);
    assert!(
        ideas.contains("STYLE ISN'T TAUGHT YET") && !ideas.contains("SCRIPT'S STYLE"),
        "{ideas}"
    );
    assert!(ideas.contains("KEEPING WHAT YOU'RE TAUGHT"), "{ideas}");

    // Taught nothing, it's said so and nothing is made up; unread, it's said to be unread, never untaught.
    skills::use_for_tests(app, Vec::new(), Vec::new(), true);
    let none = script_section(app, "ted", None);
    assert!(
        none.contains("THIS CHANNEL'S SCRIPT STYLE ISN'T TAUGHT YET")
            && !none.contains("What the team has taught you"),
        "{none}"
    );
    skills::use_for_tests(app, Vec::new(), Vec::new(), false);
    let unread = script_section(app, "ted", None);
    assert!(
        unread.contains("COULDN'T BE READ from Edit's cloud just now")
            && !unread.contains("ISN'T TAUGHT"),
        "{unread}"
    );
    assert_eq!(
        lanes::section(app, None, "script", Teach::Nothing, None),
        ""
    );

    // Words on its page are teaching too, so a lone style is no default by itself.
    taught.retain(|one| one.name == "style-dr-insanity");
    skills::use_for_tests(app, taught, Vec::new(), true);
    assert!(script_section(app, "ted", None)
        .contains("THIS SCRIPT'S STYLE: Dr Insanity (the channel's default)."));
    app.channels.use_for_tests(
        vec![channel(
            "ted",
            "Inspector Ted",
            "",
            "Short, plain sentences.",
        )],
        Vec::new(),
    );
    let words = script_section(app, "ted", None);
    assert!(
        words.contains("which the team puts as: Short, plain sentences. You're never"),
        "{words}"
    );
    assert!(!words.contains("THIS SCRIPT'S STYLE"), "{words}");
}

#[tokio::test]
async fn a_groups_lessons_reach_its_channels_and_a_channels_own_win() {
    let _one_at_a_time = ONE_AT_A_TIME.lock().await;
    let home = Home::new();
    let client = signed_out(&home);
    let app = &client.app;
    let mut ted = channel("ted", "Inspector Ted", "", "");
    ted["group"] = json!("gr-ted");
    let mut bob = channel("bob", "Officer Bob", "", "");
    bob["group"] = json!("gr-ted");
    bob["compilation"] = json!(true);
    app.channels.use_for_tests(
        vec![ted, bob],
        vec![json!({ "key": "gr-ted", "channels": ["ted", "bob"], "lanes": { "script": "Plain words" } })],
    );
    skills::use_for_tests(
        app,
        vec![
            lesson("gr-ted--script", "pace", "Slow.", None),
            lesson("gr-ted--script", "voice", "Second person.", None),
            lesson("ted--script", "pace", "Fast.", None),
            lesson("ted--script", "style-mine", "# Mine\n\nGuide.", None),
            lesson("gr-ted--script", "style-ours", "# Ours\n\nGuide.", None),
        ],
        Vec::new(),
        true,
    );
    // The groups are indexed for `places_of` as the cloud's are.
    edit_server::addons::index()
        .write()
        .groups
        .extend([("ted".to_owned(), "gr-ted".to_owned())]);
    let said = script_section(app, "ted", None);
    for wanted in [
        "It's in a group with Officer Bob (compilations): they share one script style",
        "the group's, which the team puts as: Plain words.",
        "What the team has taught you for the group's scripts (always):\n- voice: Second person.",
        "For Inspector Ted alone, its exceptions (always; they win over the group's):\n- pace: Fast.",
    ] {
        assert!(said.contains(wanted), "{wanted}\n{said}");
    }
    assert!(!said.contains("Slow."), "{said}");
    // A channel's own style is its own's default; a group's is the group's, until the channel keeps a default.
    assert_eq!(
        lanes::style_scope(app, "ted", "style-mine"),
        Some("channel")
    );
    assert_eq!(lanes::default_scope(app, "ted", "style-ours"), None);
    assert!(lanes::style_at(app, "ted", "style-mine", None).is_none());
    assert!(lanes::style_at(app, "ted", "style-mine", Some(&json!("channel"))).is_some());
}

#[tokio::test]
async fn a_note_asks_to_start_from_another_channels_style_by_its_name() {
    let _one_at_a_time = ONE_AT_A_TIME.lock().await;
    let home = Home::new();
    let client = signed_out(&home);
    let app = &client.app;
    let mut away = channel("away", "Old Felons", "", "");
    away["archived"] = json!(true);
    app.channels.use_for_tests(
        vec![
            channel("daily", "Daily Interrogation", "dailyinterrogation", ""),
            channel("ff", "Female Felons", "femalefelons", ""),
            channel("int", "Interrogations", "", ""),
            channel("sam", "Sam's Interrogations", "", ""),
            channel("tv", "Ted", "", ""),
            away,
        ],
        Vec::new(),
    );
    let asked = |note: &str| {
        lanes::style_asked_from(app, "daily", note)
            .map(|one| one["key"].as_str().unwrap().to_owned())
    };
    assert_eq!(
        asked("Start from Female Felons\u{2019} script style, then write it.").as_deref(),
        Some("ff")
    );
    assert_eq!(
        asked("Write it in @femalefelons's style").as_deref(),
        Some("ff")
    );
    assert_eq!(
        asked("Use Sam's Interrogations' style.").as_deref(),
        Some("sam")
    );
    assert_eq!(
        asked("Use the Interrogations style.").as_deref(),
        Some("int")
    );
    for none in [
        "Female Felons covered this case too, check what they said.",
        "Daily Interrogation style, keep it tight.",
        "A muted style, please.",
        "Start from Old Felons' style.",
    ] {
        assert_eq!(asked(none), None, "{none}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lane_keeps_changes_and_puts_away_a_lesson_as_its_agent_asks() {
    let _one_at_a_time = ONE_AT_A_TIME.lock().await;
    let (base, world) = mock().await;
    world.lock().unwrap().channels = vec![
        channel("ted", "Inspector Ted", "inspectorted", ""),
        channel("ff", "Female Felons", "femalefelons", "Sharp and short"),
    ];
    let home = Home::new();
    let client = open(&home, &base, json!([]));
    let app = &client.app;
    let place = Place::of(Some("ted"), "script", "one-script").unwrap();
    let said = lanes::call(app, &place, "remember", &json!({ "skill": "openings", "text": "Open on the arrest.", "reason": "Ted: always open on the arrest" })).await.unwrap();
    assert_eq!(said, "Kept as openings (version 1) in Inspector Ted (@inspectorted)'s script style: its agents have it from their next turn.");
    assert_eq!(
        world.lock().unwrap().library["skill:@ted--script/openings"]["text"],
        "Open on the arrest."
    );
    // In the next one's instructions at once.
    skills::forget(app);
    lanes::refresh(app).await;
    assert!(script_section(app, "ted", None).contains("- openings: Open on the arrest."));
    let changed = lanes::call(app, &place, "remember", &json!({ "skill": "openings", "change": [{ "old": "the arrest", "new": "the 911 call" }], "reason": "Ted: no, the 911 call first" })).await.unwrap();
    assert!(
        changed.starts_with("Changed openings (version 2)"),
        "{changed}"
    );
    assert_eq!(
        world.lock().unwrap().library["skill:@ted--script/openings"]["text"],
        "Open on the 911 call."
    );
    // What's refused, in words.
    for (args, why) in [
        (
            json!({ "skill": "style-new", "text": "x", "reason": "y" }),
            "learned whole from its references",
        ),
        (
            json!({ "skill": "style-default", "text": "x", "reason": "y" }),
            "chosen with use_style",
        ),
        (
            json!({ "skill": "addon-court-script", "text": "x", "reason": "y" }),
            "the channel's add-ons",
        ),
        (
            json!({ "skill": "long", "text": "x".repeat(500), "reason": "y" }),
            "at most 400 characters",
        ),
        (
            json!({ "skill": "new", "change": [{ "old": "a", "new": "b" }], "reason": "y" }),
            "there's no new to change",
        ),
        (
            json!({ "skill": "no-reason", "text": "x" }),
            "reason is required",
        ),
    ] {
        let refused = lanes::call(app, &place, "remember", &args)
            .await
            .unwrap_err();
        assert!(refused.contains(why), "{why}: {refused}");
    }
    let dry = lanes::call(app, &place, "remember", &json!({ "skill": "pace", "text": "Quick.", "reason": "Ted: keep it quick always", "dry_run": true })).await.unwrap();
    assert!(dry.starts_with("Dry run, nothing kept."), "{dry}");
    assert_eq!(world.lock().unwrap().library.len(), 1);
    let gone = lanes::call(
        app,
        &place,
        "forget",
        &json!({ "skill": "openings", "reason": "Ted: that was for this video only" }),
    )
    .await
    .unwrap();
    assert!(
        gone.starts_with("Put away openings from Inspector Ted"),
        "{gone}"
    );
    assert!(world.lock().unwrap().library.is_empty());

    // Another channel's, listed and brought whole.
    world.lock().unwrap().library.insert(
        "skill:@ff--script/pacing".to_owned(),
        json!({ "name": "pacing", "text": "Short lines.", "note": null, "reason": "x", "n": 1 }),
    );
    let others = lanes::call(app, &place, "other_channels", &json!({}))
        .await
        .unwrap();
    assert!(
        others.contains(
            "- Female Felons (@femalefelons): 1 lessons. Its script style: Sharp and short"
        ),
        "{others}"
    );
    let brought = lanes::other_channels(
        app,
        "ted",
        "script",
        &json!({ "channel": "ff", "bring": "all" }),
    )
    .await
    .unwrap();
    assert_eq!(
        (brought.brought.clone(), brought.held.is_empty()),
        (vec!["lesson pacing".to_owned()], true),
        "{}",
        brought.said
    );
    let again = lanes::other_channels(
        app,
        "ted",
        "script",
        &json!({ "channel": "ff", "bring": "all" }),
    )
    .await
    .unwrap();
    assert_eq!(again.here, vec!["pacing".to_owned()], "{}", again.said);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lesson_that_clashes_isnt_kept_until_its_settled() {
    let _one_at_a_time = ONE_AT_A_TIME.lock().await;
    let (base, world) = mock().await;
    {
        let mut world = world.lock().unwrap();
        world.channels = vec![channel("ted", "Inspector Ted", "", "")];
        world.library.insert(
            "skill:@ted--ideas/titles".to_owned(),
            json!({ "name": "titles", "text": "Short titles.", "reason": "x", "n": 1 }),
        );
    }
    let home = Home::new();
    let client = open(
        &home,
        &base,
        json!([{ "skill": "titles", "line": "Short titles.", "subject": "titles", "why": "opposite" }]),
    );
    let place = Place::of(Some("ted"), "ideas", "run").unwrap();
    let mut args = json!({ "skill": "long-titles", "text": "Titles run long.", "reason": "Ted: titles should run long" });
    let refused = lanes::call(&client.app, &place, "remember", &args)
        .await
        .unwrap_err();
    assert!(
        refused.contains("Not kept yet: it contradicts")
            && refused.contains("or forget if it all goes"),
        "{refused}"
    );
    args["settled"] = json!("the new one holds");
    let kept = lanes::call(&client.app, &place, "remember", &args)
        .await
        .unwrap();
    assert!(kept.starts_with("Kept as long-titles"), "{kept}");
    let reason = world.lock().unwrap().library["skill:@ted--ideas/long-titles"]["reason"].clone();
    assert_eq!(
        reason,
        "Ted: titles should run long (settled against what was taught: the new one holds)"
    );
}

/// #226: a person's bot adds and changes a channel's lessons, with no project and through the same checks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bot_teaches_a_channel_without_a_project() {
    let _one_at_a_time = ONE_AT_A_TIME.lock().await;
    let home = Home::new();
    let (base, world) = mock().await;
    world.lock().unwrap().channels = vec![channel("daily", "Daily Interrogation", "daily", "")];
    let client = open(&home, &base, json!([]));
    let teach = |lane: &str, more: Value| {
        let mut body =
            json!({ "lane": lane, "name": "pins-are-red", "reason": "make every pin red" });
        body.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        body
    };
    let path = "/api/bots/lessons/daily";
    for lane in ["edit", "script"] {
        let kept = client
            .post(path, teach(lane, json!({ "text": "Map pins are red." })))
            .await;
        assert_eq!(kept.status, 200, "{lane}: {}", kept.text());
        let changed = client
            .post(
                path,
                teach(
                    lane,
                    json!({ "change": [{ "old": "red", "new": "bright red" }] }),
                ),
            )
            .await;
        assert_eq!(changed.status, 200, "{lane}: {}", changed.text());
        let key = format!("skill:@daily--{lane}/pins-are-red");
        let world = world.lock().unwrap();
        let one = &world.library[&key];
        assert_eq!(one["n"], 2, "{lane}");
        assert!(
            one["text"]
                .as_str()
                .unwrap()
                .contains("Map pins are bright red."),
            "{one}"
        );
    }
    let wrong = client
        .post(path, teach("music", json!({ "text": "Loud." })))
        .await;
    assert_eq!(wrong.status, 400, "{}", wrong.text());
    let nowhere = client
        .post(
            "/api/bots/lessons/nobody",
            teach("edit", json!({ "text": "Loud." })),
        )
        .await;
    assert!(nowhere.status.is_client_error(), "{}", nowhere.text());
    assert_eq!(world.lock().unwrap().library.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_script_on_the_wrong_channel_moves_to_another_unless_it_is_being_worked_on() {
    let _one_at_a_time = ONE_AT_A_TIME.lock().await;
    let (base, world) = mock().await;
    let mut away = channel("away", "Old Felons", "", "");
    away["archived"] = json!(true);
    world.lock().unwrap().channels = vec![
        channel("ted", "Inspector Ted", "inspectorted", ""),
        channel("ff", "Female Felons", "femalefelons", ""),
        away,
    ];
    let home = Home::new();
    let client = open(&home, &base, json!([]));
    let app = &client.app;
    let id = "0a1b2c3d-0000-4000-8000-000000000329";
    let data = edit_server::script::data_of(app);
    let dir = edit_server::script::store::script_dir(&data, id).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("script.json");
    let script = json!({ "id": id, "title": "A case", "status": "ready", "sourceKind": "youtube", "channel": "ted", "kind": "courtroom", "revision": 3, "words": [], "clips": [], "parts": [], "notes": [] });
    std::fs::write(&file, script.to_string()).unwrap();
    let on = || serde_json::from_slice::<Value>(&std::fs::read(&file).unwrap()).unwrap();
    let path = &format!("/api/script/scripts/{id}/channel");

    for (body, why) in [
        (json!({}), "Choose a channel"),
        (json!({ "channel": "nobody" }), "isn't in Edit"),
        (json!({ "channel": "away" }), "was put away"),
    ] {
        let refused = client.post(path, body).await;
        assert!(refused.status.is_client_error(), "{why}");
        assert!(refused.text().contains(why), "{why}: {}", refused.text());
    }
    // Another computer has it: nothing changes under the person there.
    world.lock().unwrap().locked = true;
    let refused = client.post(path, json!({ "channel": "ff" })).await;
    assert!(refused.status.is_client_error(), "{}", refused.text());
    assert_eq!(on()["channel"], "ted");
    world.lock().unwrap().locked = false;
    // Claude is writing it by the old channel's lessons.
    let (finish, written) = tokio::sync::oneshot::channel::<()>();
    let writing = edit_server::script::jobs::Work::restore();
    app.script
        .jobs
        .start(&data, id, "A case", writing, |_| async move {
            written.await.ok();
            Ok((String::new(), 0.0))
        })
        .unwrap();
    let refused = client.post(path, json!({ "channel": "ff" })).await;
    assert_eq!(refused.status, 409, "{}", refused.text());
    assert_eq!(on()["channel"], "ted");
    finish.send(()).unwrap();
    while app.script.jobs.running(id) {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }

    let moved = client.post(path, json!({ "channel": "ff" })).await;
    assert_eq!(moved.status, 200, "{}", moved.text());
    assert_eq!(moved.json(), json!({ "channel": "ff", "was": "ted" }));
    assert_eq!(on()["channel"], "ff");
    assert_eq!(on()["revision"], 4);
    // The old channel's court cases aren't the new one's.
    assert!(on().get("kind").is_none(), "{}", on());
    // Asked again, nothing more is saved.
    client.post(path, json!({ "channel": "ff" })).await;
    assert_eq!(on()["revision"], 4);
}
