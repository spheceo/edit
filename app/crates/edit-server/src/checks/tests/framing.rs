//! The frame filled and its bars (helpful_wife.test.ts), a vignette's edges (vignettes.test.ts), and an interrogation's
//! opening and bridges.

use edit_core::{Clip, ClipContent};
use edit_core::{Section, SectionKind};
use serde_json::{json, Value};

use super::{of, Edit};
use crate::checks::framing::{borders_of, fill, interrogation, letterboxed, Borders};
use crate::checks::view::View;
use crate::mcp::tools::plan::apply_with;

/// A 720×480 interrogation tape (3:2) on v1 at the renderer's fit.
fn tape() -> Edit {
    let mut edit = Edit::new("interrogation");
    edit.media(
        "room",
        "video",
        "Room.mp4",
        600.0,
        json!({ "width": 720, "height": 480 }),
    )
    .clip("video", "c1", "v1", (0, 300), json!({ "media": "room" }));
    edit
}

impl Edit {
    fn plan(&mut self, operations: &Value) -> Vec<Value> {
        let mut project = self.project();
        let done = apply_with(&mut project, operations.as_array().unwrap()).unwrap();
        self.value = serde_json::to_value(&project).unwrap();
        done.results
    }

    fn found(&self, id: &str) -> Clip {
        self.project().clip(id).unwrap().clone()
    }

    fn named(&self, name: &str) -> Clip {
        let project = self.project();
        let clip = project
            .clips
            .iter()
            .find(|clip| clip.name.as_deref() == Some(name));
        clip.unwrap().clone()
    }

    fn barred(&self) -> Vec<String> {
        let project = self.project();
        letterboxed(&View::new(&project))
            .iter()
            .map(|(clip, _)| clip.id.clone())
            .collect()
    }

    fn opening(&self, parts: &[(i64, i64, &str)], kind: &str) -> Vec<Value> {
        let parts: Vec<_> = parts
            .iter()
            .map(|(start, end, kind)| Section {
                kind: if *kind == "intro" {
                    SectionKind::Intro
                } else {
                    SectionKind::Broll
                },
                start: *start,
                end: *end,
                label: (*kind).to_owned(),
            })
            .collect();
        interrogation(&View::new(&self.project()), &parts)
            .into_iter()
            .filter(|issue| issue["kind"] == kind)
            .collect()
    }
}

fn scale(clip: &Clip) -> f32 {
    clip.transform().unwrap().scale
}

/// Grey frames, black where `black(x, y, frame)`.
fn frames(
    width: usize,
    height: usize,
    black: impl Fn(usize, usize, usize) -> bool,
) -> Vec<Vec<u8>> {
    (0..12)
        .map(|frame| {
            (0..width * height)
                .map(|at| {
                    let (x, y) = (at % width, at / width);
                    if black(x, y, frame) {
                        0
                    } else {
                        u8::try_from(60 + (x * 7 + y * 3 + frame * 11) % 150).unwrap()
                    }
                })
                .collect()
        })
        .collect()
}

#[test]
fn borders_are_the_edges_that_stay_black_and_noise_is_ignored() {
    let left = borders_of(&frames(720, 48, |x, _, _| x < 10), 720, 48);
    assert_eq!(
        (left.left, left.right, left.top, left.bottom),
        (0.0139, 0.0, 0.0, 0.0)
    );
    let noise = borders_of(&frames(72, 480, |_, y, _| y < 1), 72, 480);
    assert_eq!((noise.top, noise.bottom), (0.0, 0.0));
    // A dark picture past a third of the frame isn't a border.
    assert_eq!(
        borders_of(&frames(72, 480, |_, y, _| y < 200), 72, 480).top,
        0.0
    );
    // A re-upload's bar with a name in it, or with a subtitle now and then, is one too.
    let name = |x: usize, y: usize| {
        (686..=714).contains(&y) && (132..=188).contains(&x) && !(x + y).is_multiple_of(3)
    };
    let bar = borders_of(
        &frames(320, 720, |x, y, _| y >= 681 && !name(x, y)),
        320,
        720,
    );
    assert!((bar.bottom - 39.0 / 720.0).abs() < 0.001, "{}", bar.bottom);
    let said = |x: usize, y: usize, frame: usize| {
        frame.is_multiple_of(6) && (690..=710).contains(&y) && x > 20 && x < 300
    };
    let bar = borders_of(
        &frames(320, 720, |x, y, frame| y >= 681 && !said(x, y, frame)),
        320,
        720,
    );
    assert!((bar.bottom - 39.0 / 720.0).abs() < 0.001, "{}", bar.bottom);
}

#[test]
fn a_tape_fills_the_frame_past_its_own_border_and_a_portrait_keeps_its_top() {
    let mut edit = tape();
    edit.media(
        "face",
        "image",
        "Portrait",
        5.0,
        json!({ "width": 600, "height": 900 }),
    );
    let project = edit.project();
    let view = View::new(&project);
    let (room, face) = (
        project.media("room").unwrap(),
        project.media("face").unwrap(),
    );
    assert!((fill(&view, room, Borders::default()).0 - 1.19).abs() < 0.006);
    let past = fill(
        &view,
        room,
        Borders {
            left: 0.0139,
            ..Borders::default()
        },
    );
    assert!(past.0 > 1.2 && past.1 < 0.0);
    let top = fill(&view, face, Borders::default()).2;
    assert!(top > 400.0 && top <= f64::midpoint(2880.0 * 1.004, -1080.0) + 1.0);
}

#[test]
fn fill_frame_fills_a_letterboxed_clip_keeping_its_push_and_its_x_inside() {
    let mut edit = tape();
    assert_eq!(edit.barred(), ["c1"]);
    assert_eq!(of(&edit.kinds("letterboxed"), "first"), [json!(["c1"])]);
    edit.clip(
        "video",
        "c2",
        "v1",
        (300, 60),
        json!({ "media": "room", "source_in": 10.0, "transform": { "x": 400.0, "y": 0.0, "scale": 1.35, "rotation": 0.0 },
                "keyframes": { "scale": [{ "frame": 0, "value": 1.35 }, { "frame": 59, "value": 1.45 }] } }),
    );
    assert_eq!(edit.barred(), ["c1", "c2"]);
    assert_eq!(edit.plan(&json!([{ "op": "fill_frame" }]))[0]["filled"], 2);
    assert_eq!(edit.barred(), Vec::<String>::new());
    let pushed = edit.found("c2");
    let keys = &pushed.keyframes["scale"];
    assert!((keys[1].value / keys[0].value - 1.45 / 1.35).abs() < 0.001);
    assert!(pushed.transform().unwrap().x.abs() < 400.0);
}

#[test]
fn fill_frame_covers_a_cropped_photo_and_only_the_clips_asked_for() {
    let mut edit = Edit::new("bodycam");
    edit.media(
        "photo",
        "image",
        "Portrait",
        30.0,
        json!({ "width": 640, "height": 360 }),
    )
    .clip(
        "video",
        "crop",
        "v1",
        (0, 120),
        json!({ "media": "photo", "transform": { "x": 110.0, "y": 0.0, "scale": 3.1, "rotation": 0.0 },
                "crop": { "left": 0.32, "right": 0.36, "top": 0.0, "bottom": 0.0 },
                "keyframes": { "scale": [{ "frame": 0, "value": 3.1 }, { "frame": 119, "value": 3.286 }] } }),
    );
    assert_eq!(edit.barred(), ["crop"]);
    let only = |edit: &mut Edit, more: Value| {
        let mut project = edit.project();
        let mut op = json!({ "op": "fill_frame" });
        for (key, value) in more.as_object().unwrap() {
            op[key] = value.clone();
        }
        apply_with(&mut project, &[op]).unwrap().results[0]["filled"].clone()
    };
    assert_eq!(only(&mut edit, json!({ "clips": ["other"] })), 0);
    assert_eq!(only(&mut edit, json!({ "start": 120 })), 0);
    assert_eq!(only(&mut edit, json!({ "end": 60 })), 1);
    // The fill itself, before the plan's cap on what a 360-line photo holds.
    let mut project = edit.project();
    crate::checks::framing::fill_frame(&mut project, None, (None, None));
    assert!(letterboxed(&View::new(&project)).is_empty());
    let clip = project.clip("crop").unwrap();
    let ClipContent::Video { crop, .. } = &clip.content else {
        panic!()
    };
    assert_eq!((crop.left, crop.right), (0.32, 0.36));
    let keys = &clip.keyframes["scale"];
    assert!((keys[1].value / keys[0].value - 1.06).abs() < 0.001);
    assert!(clip.transform().unwrap().x > 110.0);
}

#[test]
fn a_photo_over_a_full_picture_isnt_letterboxed_but_one_on_a_black_backing_is() {
    let mut edit = tape();
    edit.media(
        "photo",
        "image",
        "Photo",
        5.0,
        json!({ "width": 600, "height": 900 }),
    )
    .clip("video", "inset", "v2", (0, 90), json!({ "media": "photo" }));
    edit.plan(&json!([{ "op": "fill_frame", "clips": ["c1"] }]));
    assert_eq!(edit.barred(), Vec::<String>::new());
    edit.clip("solid", "backing", "v1", (400, 90), json!({}))
        .clip(
            "video",
            "bare",
            "v2",
            (400, 90),
            json!({ "media": "photo" }),
        );
    assert_eq!(edit.barred(), ["bare"]);
}

#[test]
fn blur_bars_shows_the_whole_picture_over_a_blurred_copy_and_leaves_a_callout() {
    let mut edit = Edit::new("bodycam");
    edit.value["settings"] = json!({ "width": 1080, "height": 1920, "fps": 30 });
    edit.media("cam", "video", "cam.mp4", 60.0, json!({}))
        .media("still", "image", "callout.png", 5.0, json!({}))
        .clip(
            "video",
            "c1",
            "v1",
            (0, 90),
            json!({ "media": "cam", "source_in": 1.0, "link": "k1", "transform": { "x": -400.0, "y": 0.0, "scale": 3.160_493_9, "rotation": 0.0 },
                    "keyframes": { "x": [{ "frame": 0, "value": -400.0, "ease": "hold" }, { "frame": 89, "value": 200.0 }],
                                   "opacity": [{ "frame": 0, "value": 0.0 }, { "frame": 8, "value": 1.0 }] } }),
        )
        .clip(
            "video",
            "c2",
            "v1",
            (90, 40),
            json!({ "media": "cam", "source_in": 4.0, "transform": { "x": 120.0, "y": 0.0, "scale": 3.160_493_9, "rotation": 0.0 } }),
        )
        .clip(
            "video",
            "face",
            "v2",
            (30, 20),
            json!({ "media": "still", "transform": { "x": 100.0, "y": 40.0, "scale": 3.95, "rotation": 0.0 } }),
        );
    edit.plan(&json!([{ "op": "blur_bars" }]));
    let (sharp, plate, blur) = (
        edit.found("c1"),
        edit.named("Blur plate · c1"),
        edit.named("Blur bars"),
    );
    let own = sharp.transform().unwrap();
    assert_eq!((own.x, own.y, own.scale), (0.0, 0.0, 1.0));
    assert!(!sharp.keyframes.contains_key("x") && sharp.keyframes["opacity"].len() == 2);
    assert_eq!(sharp.link.as_deref(), Some("k1"));
    assert!((scale(&edit.found("c2")) - 1.0).abs() < 1e-6);
    assert!(plate.link.is_none() && scale(&plate) > 3.16);
    assert!(plate.keyframes["opacity"].len() == 2 && !plate.keyframes.contains_key("x"));
    // The callout stays one, only inside what its source holds in this frame.
    assert!((scale(&edit.found("face")) - 3.649).abs() < 0.001);
    assert_eq!((blur.start, blur.duration), (0, 130));
    let project = edit.project();
    let level = |clip: &Clip| {
        project
            .tracks
            .iter()
            .position(|track| track.id == clip.track)
            .unwrap()
    };
    assert!(level(&plate) < level(&blur) && level(&blur) < level(&sharp));
    assert_eq!(edit.barred(), Vec::<String>::new());
    let before = project.clips.len();
    edit.plan(&json!([{ "op": "blur_bars" }]));
    assert_eq!(edit.project().clips.len(), before);
}

#[test]
fn the_person_questioned_is_introduced_by_a_boxed_name_not_big_faint_letters() {
    let mut edit = tape();
    edit.value["people"] = json!([{ "id": "s", "name": "Sabrina Limon", "label": "Sabrina", "role": "suspect", "color": "#f5d90a", "names": [] }]);
    let parts = [(0, 100, "intro"), (100, 400, "broll")];
    edit.clip(
        "text",
        "faint",
        "v2",
        (120, 60),
        json!({ "text": "SABRINA LIMON", "opacity": 0.6, "style": { "font": "Geist", "weight": 300, "size": 90.0, "color": [1.0, 1.0, 1.0, 1.0] } }),
    );
    let found = edit.opening(&parts, "name_not_introduced");
    assert_eq!(
        (&found[0]["person"], &found[0]["faint"]),
        (&json!("Sabrina Limon"), &json!(["faint"]))
    );
    edit.remove("faint").clip(
        "text",
        "callout",
        "v2",
        (120, 90),
        json!({ "text": "Sabrina Limon, 34", "style": { "font": "Geist", "weight": 500, "size": 26.0, "color": [1.0, 1.0, 1.0, 1.0],
                "background": { "color": [0.0, 0.0, 0.0, 1.0], "opacity": 0.8 } } }),
    );
    assert!(edit.opening(&parts, "name_not_introduced").is_empty());
}

#[test]
fn wide_static_teasers_and_a_bridge_room_never_close_are_flagged() {
    let mut edit = tape();
    let parts = [(0, 300, "intro"), (300, 700, "broll")];
    edit.plan(&json!([{ "op": "fill_frame" }]));
    let found = edit.opening(&parts, "teaser_wide");
    assert_eq!(
        [&found[0]["clips"], &found[0]["of"], &found[0]["static"]],
        [&json!(1), &json!(1), &json!(1)]
    );
    let push = |from: f64, to: f64, last: i64| json!({ "keyframes": { "scale": [{ "frame": 0, "value": from }, { "frame": last, "value": to }] } });
    edit.set("c1", push(1.19, 1.34, 299));
    assert!(edit.opening(&parts, "teaser_wide").is_empty());
    edit.clip(
        "video",
        "r1",
        "v2",
        (300, 400),
        json!({ "media": "room", "source_in": 20.0, "name": "Cut-in 1 · B-roll: the room" }),
    )
    .set("r1", push(1.19, 1.24, 399));
    let found = edit.opening(&parts, "room_wide");
    assert_eq!(found[0]["bridges"], json!(["Cut-in 1"]));
    edit.set("r1", push(1.3, 1.36, 399));
    assert!(edit.opening(&parts, "room_wide").is_empty());
}

fn look(fades: (i64, i64), vignette: f64) -> Value {
    json!({ "fade_in": fades.0, "fade_out": fades.1, "grade": { "vignette": vignette } })
}

#[test]
fn a_vignette_that_just_stops_mid_shot_is_flagged_and_eased_and_a_copy_is_dropped() {
    let mut edit = Edit::new("interrogation");
    edit.clip("video", "c1", "v1", (0, 900), json!({ "media": "m1" }))
        .clip("adjustment", "a", "v2", (0, 157), look((0, 0), 0.7))
        .clip("adjustment", "b", "v2", (157, 143), look((0, 0), 0.7))
        .clip("adjustment", "faded", "v2", (400, 100), look((10, 10), 0.7))
        .clip("adjustment", "weak", "v2", (600, 100), look((0, 0), 0.1))
        .clip("adjustment", "flash", "v2", (750, 6), look((0, 0), 0.7));
    let found = edit.kinds("vignette_snaps");
    assert_eq!(
        (&found[0]["count"], &found[0]["edges"]),
        (&json!(1), &json!([300]))
    );
    let done = edit.plan(&json!([{ "op": "ease_vignettes" }]));
    assert_eq!(done[0], json!({ "eased": 1, "removed": [] }));
    assert_eq!(edit.found("b").fade_out, 12);
    assert!(edit.kinds("vignette_snaps").is_empty());
    let mut edit = Edit::new("interrogation");
    edit.clip("video", "c1", "v1", (0, 900), json!({ "media": "m1" }))
        .clip("adjustment", "faded", "v2", (400, 100), look((10, 10), 0.7));
    edit.clip("adjustment", "copy", "v3", (400, 100), look((10, 10), 0.7));
    assert_eq!(
        of(&edit.kinds("vignette_snaps"), "doubled"),
        [json!(["copy"])]
    );
    let done = edit.plan(&json!([{ "op": "ease_vignettes" }]));
    assert_eq!(done[0], json!({ "eased": 0, "removed": ["copy"] }));
}

#[test]
fn a_vignette_a_plan_lays_fades_by_itself_and_one_it_doesnt_touch_is_left() {
    let mut edit = Edit::new("interrogation");
    edit.clip("video", "c1", "v1", (0, 3000), json!({ "media": "m1" }))
        .clip("adjustment", "old", "v3", (2000, 200), look((0, 0), 0.6));
    edit.plan(&json!([{ "op": "add", "clip": { "type": "adjustment", "track": "new", "name": "Teaser look", "start": 300, "duration": 200,
                        "grade": { "vignette": 0.6 } } }]));
    let laid = edit.named("Teaser look");
    assert_eq!((laid.fade_in, laid.fade_out), (12, 12));
    assert_eq!(edit.kinds("vignette_snaps")[0]["count"], 2);
}
