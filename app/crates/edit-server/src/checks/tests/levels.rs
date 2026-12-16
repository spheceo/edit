//! Loudness against the narration (footage_levels.ts): footage, music and effects.

use serde_json::{json, Value};

use super::{of, Edit};
use crate::checks::kind_of;
use crate::checks::levels::{issues, Level};
use crate::checks::view::View;
use crate::mcp::tools::footage::{Footage, Stretch};

/// Narration at -22 LUFS over 0–600, a room's footage, a bed and a hit.
fn mix() -> Edit {
    let mut edit = Edit::new("interrogation");
    edit.media("vo", "audio", "vo.mp3", 20.0, json!({}))
        .media("room", "video", "room.mp4", 600.0, json!({}))
        .media(
            "bed",
            "audio",
            "Bed.wav",
            120.0,
            json!({ "path": "/home/library/music/bed/Bed.wav" }),
        )
        .media("boom", "audio", "Boom impact.wav", 3.0, json!({}))
        .clip(
            "audio",
            "vo1",
            "a1",
            (0, 600),
            json!({ "media": "vo", "name": "Voice-over" }),
        )
        .clip("audio", "r1", "a1", (600, 400), json!({ "media": "room" }))
        .clip(
            "audio",
            "m1",
            "a2",
            (0, 300),
            json!({ "media": "bed", "volume_db": -5.0 }),
        )
        .clip("audio", "h1", "a2", (300, 60), json!({ "media": "boom" }));
    edit
}

fn loud(stretch: &Stretch) -> Level {
    let path = stretch.path.to_string_lossy();
    Level::Known(Some(match path.as_ref() {
        path if path.contains("room") => -40.0,
        path if path.contains("Bed") => -25.0,
        path if path.contains("Boom") => -20.0,
        _ => -22.0,
    }))
}

fn found(
    edit: &Edit,
    level: impl Fn(&Stretch) -> Level,
    category: Option<&str>,
) -> (Vec<Value>, usize) {
    let project = edit.project();
    let view = View::new(&project);
    let clip = project.clip("r1").unwrap().clone();
    let said = [Footage {
        clip,
        speech: Some(Stretch {
            path: "/room/room.mp4".into(),
            from: 1.0,
            seconds: 8.0,
        }),
    }];
    let (issues, wanted) = issues(&view, &said, level, |_| category.map(str::to_owned));
    (issues, wanted.len())
}

fn kind<'a>(issues: &'a [Value], kind: &str) -> Vec<&'a Value> {
    issues
        .iter()
        .filter(|issue| kind_of(issue) == kind)
        .collect()
}

#[test]
fn quiet_footage_loud_music_and_a_loud_hit_are_each_said_with_the_volume_that_fixes_it() {
    let mut edit = mix();
    let (issues, waiting) = found(&edit, loud, None);
    assert_eq!(waiting, 0);
    assert_eq!(
        kind(&issues, "footage_quiet")[0]["typical_lu_from_voiceover"],
        -18.0
    );
    // -30 LUFS as heard: 8 LU under the narration, wants 20.
    let music = kind(&issues, "music_loud");
    assert_eq!(
        (&music[0]["clip"], &music[0]["lu_under_voiceover"]),
        (&json!("m1"), &json!(8.0))
    );
    assert!(music[0]["fix"]
        .as_str()
        .unwrap()
        .starts_with("volume_db -17 "));
    let hit = kind(&issues, "sfx_loud");
    assert_eq!(
        (&hit[0]["clip"], &hit[0]["lu_over_narration"]),
        (&json!("h1"), &json!(2.0))
    );
    assert!(hit[0]["fix"].as_str().unwrap().starts_with("volume_db -7 "));
    edit.set("m1", json!({ "volume_db": -17.0 }))
        .set("h1", json!({ "volume_db": -7.0 }))
        .set("r1", json!({ "volume_db": 18.0 }));
    assert_eq!(found(&edit, loud, None).0, Vec::<Value>::new());
}

#[test]
fn what_isnt_measured_yet_is_asked_for_and_not_guessed_at() {
    let (issues, waiting) = found(&mix(), |_| Level::Waiting, None);
    assert_eq!((issues.len(), waiting), (0, 4));
}

#[test]
fn a_drone_under_an_interrogations_narration_is_the_wrong_mood() {
    let edit = mix();
    let (issues, _) = found(&edit, loud, Some("Music / Dark ambient drones"));
    let mood: Vec<Value> = kind(&issues, "music_mood").into_iter().cloned().collect();
    assert_eq!(of(&mood, "clip"), [json!("m1")]);
    let (issues, _) = found(&edit, loud, Some("Music / Investigative"));
    assert!(kind(&issues, "music_mood").is_empty());
}
