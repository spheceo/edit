//! picture_qa.test.ts's cases.

use serde_json::{json, Value};

use super::super::scan::{
    dark, difference, explained, grouped, pops, skipped, under_footage, windows, Dark, Frames,
    Grey, Region, WHOLE,
};
use super::super::{kind_of, view::View};
use super::Edit;

fn grey(value: u8) -> Grey {
    Grey {
        pixels: vec![value; 160 * 90],
        wide: 160,
        high: 90,
    }
}

/// `grey` with a box of another shade in it.
fn boxed(value: u8, (x0, y0, x1, y1): (usize, usize, usize, usize), shade: u8) -> Grey {
    let mut out = grey(value);
    for y in y0..y1 {
        out.pixels[y * 160 + x0..y * 160 + x1].fill(shade);
    }
    out
}

fn kinds(found: &[Value]) -> Vec<&str> {
    found.iter().map(kind_of).collect()
}

#[test]
fn black_frames_black_boxes_and_edge_bars_are_found() {
    let frames: Frames = [
        (10, grey(0)),
        (20, boxed(180, (30, 25, 125, 78), 0)),
        (30, boxed(180, (0, 0, 3, 90), 0)),
        (40, grey(180)),
    ]
    .into();
    let found = grouped(&dark(&frames));
    assert_eq!(
        kinds(&found),
        [
            "rendered_black_frame",
            "rendered_black_area",
            "rendered_edge_bar"
        ]
    );
    assert_eq!(
        (&found[0]["start"], &found[1]["start"], &found[2]["side"]),
        (&json!(10), &json!(20), &json!("left"))
    );
    assert!(found[1]["share"].as_f64().unwrap() > 0.3);
}

#[test]
fn a_frame_unlike_both_its_neighbours_pops_and_a_cut_doesnt() {
    let flicker = || boxed(100, (30, 20, 100, 70), 230);
    let frames: Frames = [(0, grey(100)), (1, flicker()), (2, grey(100))].into();
    assert_eq!(kinds(&pops(&frames, &[[0, 1, 2]])), ["rendered_frame_pop"]);
    assert!(difference(&grey(100), &grey(180)) > 0.9);
    let cut: Frames = [(0, grey(100)), (1, flicker()), (2, grey(180))].into();
    assert!(pops(&cut, &[[0, 1, 2]]).is_empty());
}

#[test]
fn an_image_is_read_down_to_a_small_grey_frame() {
    let image = edit_engine::render::RgbaImage {
        width: 320,
        height: 180,
        pixels: [255, 0, 0, 255].repeat(320 * 180),
    };
    let small = Grey::of_image(&image);
    assert_eq!(
        (small.wide, small.high, small.pixels.len()),
        (160, 90, 160 * 90)
    );
    assert!(small.pixels.iter().all(|one| *one == 76));
}

#[test]
fn a_graphic_behind_an_opaque_full_frame_shot_is_said_and_one_under_a_dissolve_isnt() {
    let mut edit = Edit::new("bodycam");
    edit.media(
        "fx",
        "video",
        "card.mp4",
        10.0,
        json!({ "effect": "card", "has_audio": false }),
    );
    edit.clip("video", "graphic", "v1", (0, 100), json!({ "media": "fx" }));
    edit.clip(
        "video",
        "over",
        "v2",
        (20, 12),
        json!({ "media": "m1", "fade_in": 12 }),
    );
    let found = |edit: &Edit| under_footage(&View::new(&edit.project()));
    assert!(found(&edit).is_empty());
    edit.set("over", json!({ "fade_in": 0, "keyframes": { "opacity": [{ "frame": 0, "value": 0.4 }, { "frame": 11, "value": 0.4 }] } }));
    assert!(found(&edit).is_empty());
    edit.set("over", json!({ "keyframes": {} }));
    let said = found(&edit);
    assert_eq!(
        (
            &said[0]["clip"],
            &said[0]["over"],
            &said[0]["start"],
            &said[0]["end"]
        ),
        (&json!("graphic"), &json!("over"), &json!(20), &json!(32))
    );
}

#[test]
fn windows_cover_the_timeline_and_graphics_middles() {
    let mut edit = Edit::new("bodycam");
    edit.media("fx", "video", "map.mp4", 10.0, json!({ "effect": "map" }));
    edit.clip("video", "a", "v1", (0, 18_000), json!({ "media": "m1" }));
    edit.clip("video", "map", "v2", (3000, 300), json!({ "media": "fx" }));
    let found = windows(&View::new(&edit.project()));
    assert!(
        found.len() <= 8 && found.contains(&[3149, 3150, 3151]),
        "{found:?}"
    );
}

#[test]
fn cuts_transitions_and_the_edits_ends_arent_looked_at() {
    let mut edit = Edit::new("bodycam");
    edit.clip("video", "a", "v1", (0, 100), json!({ "media": "m1" }));
    edit.clip("video", "b", "v1", (100, 150), json!({ "media": "m1" }));
    let skip = |edit: &Edit, window| skipped(&View::new(&edit.project()), window);
    assert!(skip(&edit, [99, 100, 101]));
    assert!(skip(&edit, [1, 2, 3]));
    assert!(!skip(&edit, [149, 150, 151]));
    edit.clip("solid", "dip", "v2", (144, 12), json!({ "name": "Dip" }));
    assert!(skip(&edit, [149, 150, 151]));
    // Words on a black card are a design.
    edit.set(
        "dip",
        json!({ "name": "Card", "start": 120, "duration": 80 }),
    );
    assert!(!skip(&edit, [149, 150, 151]));
    edit.clip(
        "text",
        "t",
        "v3",
        (120, 80),
        json!({ "text": "Two years later" }),
    );
    assert!(skip(&edit, [149, 150, 151]));
}

#[test]
fn dark_footage_explains_a_dark_frame_and_uncovered_black_stays() {
    let mut edit = Edit::new("bodycam");
    edit.clip("video", "night", "v1", (0, 300), json!({ "media": "m1" }));
    let whole = Dark {
        kind: "rendered_black_frame",
        frame: 100,
        region: WHOLE,
        mean: 5.0,
        share: 1.0,
        side: "",
    };
    let says = |edit: &Edit, source: &Grey, found: &Dark| {
        let project = edit.project();
        let view = View::new(&project);
        explained(
            &view,
            &project.clips[0],
            project.media("m1").unwrap(),
            source,
            found,
        )
    };
    assert!(says(&edit, &grey(10), &whole));
    assert!(!says(&edit, &grey(180), &whole));
    // Moved partly off the frame: the black at its edge isn't the source's own.
    edit.set(
        "night",
        json!({ "transform": { "x": 1000, "y": 0, "scale": 1, "rotation": 0 } }),
    );
    let edge = Dark {
        kind: "rendered_edge_bar",
        region: Region { x1: 0.04, ..WHOLE },
        mean: 4.0,
        share: 0.04,
        side: "left",
        ..whole
    };
    assert!(!says(&edit, &grey(10), &edge));
}
