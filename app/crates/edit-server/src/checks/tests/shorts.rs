//! shorts.test.ts's cases for the checks.

use serde_json::{json, Value};

use super::super::onscreen::{File, Files};
use super::super::{framing, kind_of, shorts, view::View};
use super::Edit;

fn short() -> Edit {
    let mut edit = Edit::new("shorts");
    edit.value["settings"] = json!({ "width": 1080, "height": 1920, "fps": 30 });
    edit
}

fn kinds(edit: &Edit, files: &Files) -> Vec<String> {
    let project = edit.project();
    shorts::issues(&View::new(&project), files)
        .iter()
        .map(|issue| kind_of(issue).to_owned())
        .collect()
}

/// A 16:9 picture this big fills 1080×1920.
const FILLS: f64 = 1920.0 / 607.5;

#[test]
fn a_short_is_filled_the_right_length_subtitled_and_has_music_to_its_end() {
    let mut edit = short();
    edit.clip("video", "c1", "v1", (0, 300), json!({ "media": "m1" }));
    let none = Files::new();
    assert_eq!(
        kinds(&edit, &none),
        [
            "short_length",
            "short_unfilled",
            "short_unsubtitled",
            "short_no_music"
        ]
    );
    edit.set(
        "c1",
        json!({ "duration": 1500, "transform": { "x": 0, "y": 0, "scale": FILLS, "rotation": 0 } }),
    );
    edit.media("song", "audio", "song.m4a", 200.0, json!({}));
    edit.clip("audio", "a", "a1", (0, 900), json!({ "media": "song" }));
    assert_eq!(
        kinds(&edit, &none),
        ["short_unsubtitled", "short_music_stops"]
    );
    edit.value["settings"] = json!({ "width": 1920, "height": 1080, "fps": 30 });
    assert!(kinds(&edit, &none).contains(&"short_not_vertical".to_owned()));
}

#[test]
fn a_whole_picture_over_blur_bars_isnt_an_unfilled_shot() {
    let mut edit = short();
    edit.clip(
        "video",
        "c1",
        "v1",
        (0, 1500),
        json!({ "media": "m1", "transform": { "x": 0, "y": 0, "scale": FILLS, "rotation": 0 } }),
    );
    let mut project = edit.project();
    framing::blur_bars(&mut project, None);
    let found: Vec<Value> = shorts::issues(&View::new(&project), &Files::new());
    assert!(
        found
            .iter()
            .all(|issue| !["short_unfilled", "short_subject_off"].contains(&kind_of(issue))),
        "{found:?}"
    );
}

#[test]
fn a_shot_whose_main_faces_are_all_at_the_edge_is_off_its_subject() {
    let mut edit = short();
    edit.clip(
        "video",
        "c1",
        "v1",
        (0, 1500),
        json!({ "media": "m1", "transform": { "x": 0, "y": 0, "scale": FILLS, "rotation": 0 } }),
    );
    // The clip's middle is 25 s into the footage: sample 50 of two a second.
    let faces = |boxes: Vec<[f32; 4]>| -> Files {
        [(
            "m1".to_owned(),
            File {
                openings: Default::default(),
                text: Default::default(),
                faces: Some([(50, boxes)].into()),
                cuts: None,
                censors: None,
            },
        )]
        .into()
    };
    let (edge, middle, behind) = (
        [0.7, 0.2, 0.8, 0.6],
        [0.45, 0.2, 0.55, 0.6],
        [0.45, 0.2, 0.47, 0.3],
    );
    let off = "short_subject_off".to_owned();
    assert!(kinds(&edit, &faces(vec![edge])).contains(&off));
    assert!(!kinds(&edit, &faces(vec![edge, middle])).contains(&off));
    // Someone small behind them in the middle isn't the subject.
    assert!(kinds(&edit, &faces(vec![edge, behind])).contains(&off));
    assert!(!kinds(&edit, &faces(vec![])).contains(&off));
}
