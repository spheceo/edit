//! What the footage's own picture shows (onscreen.test.ts), blurs against what they hide (blur_size.test.ts) and their
//! shot (pointers.test.ts), and a blur bound to a moving card.

use edit_core::ClipContent;
use edit_engine::screen_text::{Seen, Texts};
use serde_json::{json, Value};

use super::{of, Edit};
use crate::checks::onscreen::{censor_boxes, lone, File, Files};
use crate::checks::view::View;
use crate::checks::{kind_of, of_files};
use crate::mcp::tools::plan::apply_with;

fn seen(b: [f64; 4], t: &str) -> Seen {
    Seen { b, t: t.to_owned() }
}

/// A file with nothing in it, its faces, cuts and censors all read.
fn read() -> File {
    File {
        openings: Default::default(),
        text: Texts::new(),
        looked: Vec::new(),
        faces: Some((0..1400).map(|index| (index, Vec::new())).collect()),
        cuts: Some(Vec::new()),
        censors: Some(std::collections::BTreeMap::new()),
    }
}

impl Edit {
    /// What's found with `m1`'s file read as `file`.
    fn seen(&self, file: &File, kind: &str) -> Vec<Value> {
        let project = self.project();
        let files = Files::from([("m1".to_owned(), file.clone())]);
        of_files(&View::new(&project), &files)
            .into_iter()
            .filter(|issue| kind_of(issue) == kind)
            .collect()
    }

    fn shot(&mut self, id: &str, span: (i64, i64), from: f64, more: Value) -> &mut Self {
        let mut fields = json!({ "media": "m1", "source_in": from });
        for (key, value) in more.as_object().unwrap() {
            fields[key] = value.clone();
        }
        self.clip("video", id, "v1", span, fields)
    }

    fn blur(&mut self, id: &str, span: (i64, i64), blur: Value, name: &str) -> &mut Self {
        self.clip(
            "adjustment",
            id,
            "v2",
            span,
            json!({ "blur": blur, "name": name }),
        )
    }
}

#[test]
fn a_subscribe_button_on_screen_is_flagged_with_the_box_to_blur_until_a_blur_covers_it() {
    let mut file = read();
    for second in 200..220 {
        file.text.insert(
            second,
            vec![if (208..=213).contains(&second) {
                seen([0.177, 0.874, 0.32, 0.911], "SUBSCRIBED")
            } else {
                seen([0.27, 0.19, 0.3, 0.21], "BLK")
            }],
        );
    }
    let mut edit = Edit::new("courtroom");
    edit.shot("c1", (0, 600), 200.0, json!({}));
    let found = edit.seen(&file, "source_cta");
    assert_eq!(found.len(), 1);
    assert_eq!(
        (&found[0]["start"], &found[0]["end"], &found[0]["blur_box"]),
        (&json!(240), &json!(420), &json!([-483, 424, 275, 40]))
    );
    edit.blur(
        "b1",
        (0, 600),
        json!({ "radius": 40.0, "x": -480.0, "y": 425.0, "width": 320.0, "height": 80.0, "shape": "rect" }),
        "Logo blur",
    );
    assert!(edit.seen(&file, "source_cta").is_empty());
}

#[test]
fn a_broll_shot_across_a_cut_is_flagged_and_a_camera_picture_cut_up_in_a_courtroom() {
    let mut file = read();
    file.cuts = Some(vec![135.1, 300.0]);
    let broll = json!({ "speed": 0.5, "name": "Cut-in 3 · B-roll: shot 3" });
    let across = |from: f64, more: &Value| {
        let mut edit = Edit::new("courtroom");
        edit.shot("c1", (0, 210), from, more.clone());
        of(&edit.seen(&file, "broll_crosses_cut"), "at")
    };
    assert_eq!(across(132.0, &broll), [json!(186)]);
    assert!(across(136.0, &broll).is_empty());
    assert!(across(132.0, &json!({ "speed": 0.5 })).is_empty());

    file.cuts = Some(vec![200.0]);
    let recut = |style: &str, shots: &[(i64, i64, f64)]| {
        let mut edit = Edit::new(style);
        for (at, (start, length, from)) in shots.iter().enumerate() {
            edit.shot(
                &format!("c{at}"),
                (*start, *length),
                *from,
                json!({ "name": "Cut-in 2 · B-roll: the judge" }),
            );
        }
        of(&edit.seen(&file, "broll_recut"), "seconds")
    };
    assert_eq!(
        recut("courtroom", &[(0, 60, 120.0), (60, 90, 125.0)]),
        [2.0]
    );
    assert!(recut("courtroom", &[(0, 180, 120.0), (180, 150, 130.0)]).is_empty());
    assert!(recut("courtroom", &[(0, 60, 120.0), (60, 90, 210.0)]).is_empty());
    assert!(recut("bodycam", &[(0, 60, 120.0), (60, 90, 125.0)]).is_empty());
    assert_eq!(
        lone(&[0.5, 1.5, 2.0, 3.0, 3.5, 5.5, 6.0, 6.5, 30.0, 44.5, 45.5]),
        [30.0]
    );
}

#[test]
fn the_uploaders_large_captions_are_flagged_in_broll_only() {
    let mut file = read();
    for second in 30..38 {
        file.text.insert(
            second,
            vec![seen([0.25, 0.72, 0.75, 0.8], "I typed this myself")],
        );
    }
    let mut edit = Edit::new("courtroom");
    edit.shot(
        "c1",
        (0, 120),
        30.0,
        json!({ "name": "Cut-in 1 · B-roll: shot 1" }),
    );
    let found = edit.seen(&file, "broll_creator_text");
    assert_eq!(
        (&found[0]["source_in"], &found[0]["source_out"]),
        (&json!(30.0), &json!(34.0))
    );
    edit.set("c1", json!({ "name": "Story" }));
    assert!(edit.seen(&file, "broll_creator_text").is_empty());
}

/// Dec 21, 22: whole body camera files were refused as B-roll for the stamp on their every frame.
#[test]
fn a_body_cameras_stamp_is_never_the_uploaders_text() {
    let found = |lines: &[([f64; 4], &str)]| {
        let lines = lines.iter().map(|(at, said)| seen(*at, said)).collect();
        crate::checks::onscreen::creator_text(&[(30, lines)].into(), (30.0, 31.0))
    };
    let clock = ([0.63, 0.02, 0.93, 0.06], "2024-01-11 09:55:58-0500");
    let make = ([0.63, 0.06, 0.89, 0.09], "AX0N B0DY 3 X60AC1210");
    assert_eq!(found(&[clock, make]), None);
    let misread = "2020-02-28 T15.. 1.9.. 45Z";
    assert_eq!(found(&[([0.6, 0.01, 0.95, 0.06], misread)]), None);
    assert_eq!(
        found(&[([0.51, 0.95, 0.81, 0.99], "BC22083138_2025/7/30-17:00310")]),
        None
    );
    // What somebody typed is told with it, or on its row, or on a card in the middle.
    let typed = found(&[clock, make, ([0.23, 0.84, 0.77, 0.9], "he never came back")]);
    assert_eq!(typed.unwrap().text, "he never came back");
    let row = "LL0025 2025/12/10 he's still out there?";
    assert!(found(&[([0.01, 0.93, 0.63, 0.98], row)]).is_some());
    assert!(found(&[([0.2, 0.4, 0.8, 0.6], "2024-01-11")]).is_some());
}

#[test]
fn another_channels_subtitles_under_ours_are_flagged_until_theyre_off_the_frame() {
    let lines = [
        "I ran away and I",
        "me and my mom got",
        "I have a one marijuana",
        "I don't know what the",
    ];
    let mut file = read();
    for (second, line) in (100..112).zip(lines.iter().flat_map(|line| [line; 3])) {
        file.text.insert(
            second,
            vec![
                seen([0.4, 0.88, 0.6, 0.92], line),
                seen([0.6, 0.93, 0.7, 0.97], "07/08/2021 18:11"),
                seen([0.2, 0.9, 0.4, 0.94], "Rottweiler Investigations"),
            ],
        );
    }
    let base = || {
        let mut edit = Edit::new("courtroom");
        edit.shot("c1", (0, 300), 100.0, json!({}));
        edit
    };
    let ours = |edit: &mut Edit| {
        edit.clip(
            "text",
            "s1",
            "v3",
            (30, 60),
            json!({ "name": "Subtitle · Officer", "text": "Get out." }),
        );
    };
    let mut edit = base();
    assert!(edit.seen(&file, "burned_subtitles").is_empty());
    assert_eq!(edit.seen(&file, "source_subtitles").len(), 1);
    ours(&mut edit);
    let found = edit.seen(&file, "burned_subtitles");
    assert_eq!(
        (
            &found[0]["seconds"],
            &found[0]["band_top"],
            &found[0]["clips"]
        ),
        (&json!(10), &json!(0.88), &json!(["c1"]))
    );
    // Placed off the frame by an older edit.
    edit.set(
        "c1",
        json!({ "transform": { "x": 0.0, "y": 81.0, "scale": 1.149, "rotation": 0.0 } }),
    );
    assert!(edit.seen(&file, "burned_subtitles").is_empty());
    // Blurred over.
    let mut edit = base();
    ours(&mut edit);
    edit.blur("b", (0, 300), json!({ "radius": 35.0, "x": 0.0, "y": 420.0, "width": 1400.0, "height": 160.0, "shape": "rect" }), "Subtitle blur");
    assert!(edit.seen(&file, "burned_subtitles").is_empty());
    assert_eq!(edit.seen(&file, "source_mark_blurred").len(), 1);
    edit.set("b", json!({"name":"Face"}));
    assert!(edit.seen(&file, "source_mark_blurred").is_empty());
    // What identifies someone is hidden on purpose, and a blur of the whole frame is a backdrop (#310).
    edit.set("b", json!({"name":"House number blur"}));
    assert!(edit.seen(&file, "source_mark_blurred").is_empty());
    let mut edit = base();
    edit.blur("b", (0, 300), json!({ "radius": 26.0, "x": 0.0, "y": 0.0, "width": 1920.0, "height": 1080.0, "purpose": "label" }), "Key line blur");
    assert!(edit.seen(&file, "source_mark_blurred").is_empty());
    // A timestamp and a credit aren't subtitles.
    for line in file.text.values_mut() {
        line.remove(0);
    }
    let mut edit = base();
    ours(&mut edit);
    assert!(edit.seen(&file, "burned_subtitles").is_empty());
}

#[test]
fn a_face_under_a_logo_cover_is_flagged_and_one_left_visible_never_is() {
    let mut file = read();
    for index in [200, 201] {
        let faces = file.faces.as_mut().unwrap();
        faces.insert(index, vec![[0.45, 0.2, 0.55, 0.4]]);
    }
    let mut edit = Edit::new("courtroom");
    edit.shot("c1", (0, 300), 100.0, json!({}));
    assert!(edit.seen(&file, "adult_covered").is_empty());
    let cover = |purpose: &str| json!({ "radius": 35.0, "x": 0.0, "y": -216.0, "width": 250.0, "height": 270.0, "purpose": purpose });
    edit.blur("mark", (0, 300), cover("logo"), "Logo blur · channel");
    assert_eq!(of(&edit.seen(&file, "adult_covered"), "start"), [json!(0)]);
    assert_eq!(
        of(&edit.seen(&file, "blur_over_face"), "over"),
        [json!("c1")]
    );
    edit.set("mark", json!({ "blur": cover("face") }));
    assert!(edit.seen(&file, "adult_covered").is_empty());
    assert!(edit.seen(&file, "blur_over_face").is_empty());
}

#[test]
fn the_sources_own_censor_box_is_flagged_until_a_proper_cover_replaces_it() {
    let mut file = read();
    file.censors = Some(
        [
            (100, vec![[0.4, 0.4, 0.6, 0.6]]),
            (101, vec![[0.4, 0.4, 0.6, 0.6]]),
        ]
        .into(),
    );
    let mut edit = Edit::new("courtroom");
    edit.shot("c1", (0, 300), 100.0, json!({}));
    let found = edit.seen(&file, "source_censor");
    assert_eq!(
        (&found[0]["start"], &found[0]["end"], &found[0]["cover_box"]),
        (&json!(0), &json!(60), &json!([0, 0, 384, 216]))
    );
    edit.blur(
        "cover",
        (0, 300),
        json!({ "radius": 35.0, "width": 410.0, "height": 240.0, "purpose": "face" }),
        "Face blur",
    );
    assert!(edit.seen(&file, "source_censor").is_empty());
}

#[test]
fn a_tracker_that_lost_its_target_is_flagged_in_timeline_frames() {
    let mut edit = Edit::new("courtroom");
    edit.blur(
        "t",
        (100, 90),
        json!({ "radius": 35.0, "width": 100.0, "height": 100.0 }),
        "Face blur",
    )
    .set("t", json!({ "track_lost": [[5.2, 20.2]] }));
    let found = edit.seen(&read(), "track_lost");
    assert_eq!(
        (&found[0]["start"], &found[0]["end"], &found[0]["seconds"]),
        (&json!(105), &json!(121), &json!(0.5))
    );
}

#[test]
fn the_censor_scan_finds_a_flat_rectangle_that_stays_not_one_frames_noise() {
    let (wide, high) = (96_usize, 54_usize);
    let mut seed: u32 = 7;
    let mut frames = Vec::new();
    for frame in 0..3 {
        for at in 0..wide * high {
            let (x, y) = (at % wide, at / wide);
            let stays = (30..50).contains(&x) && (20..32).contains(&y);
            let once = frame == 2 && (5..15).contains(&x) && (5..10).contains(&y);
            for _ in 0..3 {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345) & 0x7fff_ffff;
                frames.push(if stays || once {
                    20
                } else {
                    u8::try_from(seed >> 12 & 255).unwrap()
                });
            }
        }
    }
    let found = censor_boxes(&frames, wide, high);
    for second in 0..3 {
        let boxes = &found[&second];
        assert_eq!(boxes.len(), 1, "{boxes:?}");
        for (side, (about, give)) in
            boxes[0]
                .iter()
                .zip([(0.312, 0.025), (0.37, 0.04), (0.521, 0.025), (0.593, 0.04)])
        {
            assert!((side - about).abs() < give, "{boxes:?}");
        }
    }
}

#[test]
fn a_blur_far_bigger_than_what_it_hides_and_a_stretch_mostly_blurred_are_flagged() {
    let region = |x: f64, y: f64, width: f64, height: f64| json!({ "radius": 30.0, "shape": "rect", "x": x, "y": y, "width": width, "height": height });
    let mut edit = Edit::new("bodycam");
    edit.blur(
        "band",
        (0, 60),
        region(0.0, 380.0, 1000.0, 180.0),
        "Logo blur",
    )
    .blur(
        "logo",
        (0, 60),
        region(760.0, -440.0, 260.0, 110.0),
        "Logo blur",
    )
    .blur("backdrop", (0, 60), json!({ "radius": 30.0 }), "Backdrop");
    let none = read();
    assert!(
        edit.seen(&none, "blur_too_big").is_empty() && edit.seen(&none, "blur_heavy").is_empty()
    );
    edit.blur(
        "wide",
        (100, 60),
        region(0.0, 270.0, 2473.0, 540.0),
        "Logo blur",
    );
    for at in 0..6 {
        let x = -700.0 + f64::from(at) * 280.0;
        edit.blur(
            &format!("stack{at}"),
            (300, 60),
            region(x, 0.0, 300.0, 700.0),
            "Logo blur",
        );
    }
    assert_eq!(edit.seen(&none, "blur_too_big").len(), 7);
    let heavy = edit.seen(&none, "blur_heavy");
    assert_eq!(of(&heavy, "start"), [json!(100), json!(300)]);
    assert_eq!(of(&heavy, "end"), [json!(160), json!(360)]);
}

#[test]
fn a_label_blur_over_our_own_words_is_flagged_unless_theyre_above_it() {
    let mut edit = Edit::new("bodycam");
    edit.clip(
        "text",
        "words",
        "v1",
        (0, 300),
        json!({ "text": "THE HOUSE", "transform": { "x": 0.0, "y": -54.0, "scale": 1.0, "rotation": 0.0 },
                "style": { "font": "Geist", "weight": 700, "size": 72.0, "color": [1.0, 1.0, 1.0, 1.0] } }),
    )
    .blur("mark", (0, 60), json!({ "radius": 30.0, "shape": "rect", "y": -54.0, "width": 260.0, "height": 220.0, "purpose": "label" }), "Blur");
    let none = read();
    assert_eq!(
        of(&edit.seen(&none, "blur_over_graphic"), "over"),
        [json!("words")]
    );
    edit.set("words", json!({ "track": "v3" }));
    assert!(edit.seen(&none, "blur_over_graphic").is_empty());
}

/// Two shots on v1, a cut at 90; the second runs on from 180.
fn two_shots() -> Edit {
    let mut edit = Edit::new("courtroom");
    edit.media("m2", "video", "b.mp4", 60.0, json!({}))
        .shot("f1", (0, 90), 0.0, json!({}))
        .shot("f2", (90, 90), 0.0, json!({ "media": "m2" }))
        .shot("f3", (180, 90), 3.0, json!({ "media": "m2" }));
    edit
}

#[test]
fn a_pointer_or_a_tracked_blur_up_past_its_shots_cut_is_flagged() {
    let mut edit = two_shots();
    let callout = json!({ "name": "Callout O'Neill", "text": "THE FATHER" });
    edit.clip("text", "over", "v3", (40, 120), callout.clone())
        .clip("text", "fine", "v3", (160, 100), callout);
    let found = edit.kinds("pointer_off_target");
    assert_eq!(
        (found.len(), &found[0]["clip"], &found[0]["cut"]),
        (1, &json!("over"), &json!(90))
    );
    let face = json!({ "radius": 30.0, "width": 200.0, "height": 200.0 });
    let keyed = |at: i64| json!({ "keyframes": { "blur.x": [{ "frame": 0, "value": 0.0 }, { "frame": at, "value": 20.0 }] } });
    edit.blur("b1", (40, 120), face.clone(), "Face blur")
        .set("b1", keyed(20))
        .blur("b2", (160, 60), face, "Face blur")
        .set("b2", keyed(50));
    assert_eq!(of(&edit.kinds("blur_off_shot"), "clip"), [json!("b1")]);
    edit.set("b1", keyed(50));
    assert!(edit.kinds("blur_off_shot").is_empty());
}

#[test]
fn a_box_blur_a_plan_lays_on_a_moving_card_moves_with_it_and_stops_at_its_edges() {
    let mut edit = Edit::new("bodycam");
    edit.media("card", "image", "chat.png", 30.0, json!({ "width": 800, "height": 1000 }))
        .clip("solid", "back", "v1", (0, 200), json!({}))
        .clip(
            "video",
            "chat",
            "v2",
            (0, 200),
            json!({ "media": "card", "transform": { "x": 0.0, "y": 0.0, "scale": 0.5, "rotation": 0.0 },
                    "keyframes": { "y": [{ "frame": 0, "value": 600.0 }, { "frame": 12, "value": 0.0 }] } }),
        );
    let lay = |edit: &Edit, x: f64| {
        let mut project = edit.project();
        let plan = json!([{ "op": "add", "as": "blur", "clip": { "type": "adjustment", "track": "new", "name": "Text blur", "start": 0, "duration": 200,
                            "blur": { "radius": 30.0, "shape": "rect", "x": x, "y": 0.0, "width": 300.0, "height": 60.0, "feather": 20.0 } } }]);
        let done = apply_with(&mut project, plan.as_array().unwrap()).unwrap();
        let clip = project
            .clip(done.results[0].as_str().unwrap())
            .unwrap()
            .clone();
        let ClipContent::Adjustment { blur, .. } = clip.content else {
            panic!()
        };
        (clip.parent, blur, done.bound.len())
    };
    // The card is 432 px wide: from -216 to 216.
    let (parent, blur, bound) = lay(&edit, 150.0);
    assert_eq!((parent.as_deref(), bound), (Some("chat"), 1));
    assert!((blur.x - 108.0).abs() < 0.01 && (blur.width - 216.0).abs() < 0.01);
    assert_eq!(blur.feather, 4.0);
    // Off the card, or over one that's still: where it was put.
    assert_eq!(lay(&edit, 500.0).0, None);
    edit.set("chat", json!({ "keyframes": {} }));
    assert_eq!(lay(&edit, 150.0).0, None);
}

#[test]
fn broll_flags_a_scene_boundary_only_in_its_first_half_second() {
    let mut file = read();
    let mut edit = Edit::new("courtroom");
    edit.shot(
        "shot",
        (0, 90),
        30.,
        json!({"name":"Cut-in 1 · B-roll: shot 1"}),
    );
    file.openings.insert("30".into(), Some(0.25));
    file.openings.insert("30.7".into(), Some(0.51));
    let found = edit.seen(&file, "broll_opening_glimpse");
    assert_eq!(of(&found, "seconds"), [json!(0.25)]);
    edit.set("shot", json!({"source_in":30.7}));
    assert!(edit.seen(&file, "broll_opening_glimpse").is_empty());
}

#[test]
fn a_file_viewer_over_a_face_can_move_clear() {
    let mut file = read();
    file.faces
        .as_mut()
        .unwrap()
        .insert(2, vec![[0.45, 0.45, 0.55, 0.55]]);
    let mut edit = Edit::new("interrogation");
    edit.shot("base", (0, 60), 0., json!({}))
        .media("art", "image", "photo.png", 0., json!({}))
        .clip(
            "video",
            "viewer",
            "v2",
            (0, 60),
            json!({"name":"File Viewer","media":"art","transform":{"x":0.0,"y":0.0,"scale":0.25}}),
        );
    assert_eq!(of(&edit.seen(&file, "picture_on_face"), "clip"), ["viewer"]);
    edit.set(
        "viewer",
        json!({"transform":{"x":500.0,"y":0.0,"scale":0.25}}),
    );
    assert!(edit.seen(&file, "picture_on_face").is_empty());
}

#[test]
fn a_caption_checks_the_face_at_its_midpoint_only() {
    let mut file = read();
    let mut edit = Edit::new("interrogation");
    edit.shot("base", (0, 120), 0., json!({})).clip(
        "text",
        "caption",
        "v2",
        (0, 60),
        json!({"name":"Caption · Jane","text":"Jane Doe"}),
    );
    file.faces
        .as_mut()
        .unwrap()
        .insert(2, vec![[0.49, 0.49, 0.51, 0.51]]);
    assert_eq!(of(&edit.seen(&file, "text_on_face"), "clip"), ["caption"]);
    edit.set("caption", json!({"start":60}));
    assert!(edit.seen(&file, "text_on_face").is_empty());
}

#[test]
fn an_intro_punch_in_checks_the_largest_visible_face() {
    let mut edit = Edit::new("bodycam");
    edit.shot("first", (0, 60), 0., json!({"transform":{"scale":1.5}}))
        .clip("solid", "date", "v1", (60, 30), json!({}))
        .shot("story", (90, 1800), 20., json!({"transform":{"scale":1.5}}));
    edit.value["script"] = json!({"blocks":[
        {"kind":"footage","url":"","file":"f","start":0.0,"end":2.0,"label":"","clip":"first"},
        {"kind":"narration","text":"On July 13, 2024, police were called","clip":"date"},
        {"kind":"footage","url":"","file":"f","start":20.0,"end":80.0,"label":"","clip":"story"}
    ]});
    let mut file = read();
    for sample in [2, 100] {
        file.faces
            .as_mut()
            .unwrap()
            .insert(sample, vec![[0.05, 0.4, 0.16, 0.6]]);
    }
    assert_eq!(
        of(&edit.seen(&file, "punch_in_off_face"), "clip"),
        ["first"]
    );
    file.faces
        .as_mut()
        .unwrap()
        .insert(2, vec![[0.35, 0.4, 0.65, 0.6], [0.05, 0.4, 0.16, 0.6]]);
    assert!(edit.seen(&file, "punch_in_off_face").is_empty());
}

#[test]
fn a_required_intro_sound_counts_only_when_audible_in_a_teaser() {
    let mut edit = Edit::new("bodycam");
    edit.media("m2", "audio", "boom.wav", 4., json!({})).clip(
        "audio",
        "hit",
        "a1",
        (25, 30),
        json!({"media":"m2"}),
    );
    let required =
        [json!({"lesson":"opening","name":"boom","media_id":"m2","source_in":0.5,"volume_db":-9})];
    let mut project = edit.project();
    let found = |project: &edit_core::Project| {
        crate::checks::missing_sounds(project, &[(0, 30), (60, 90)], &required)
    };
    assert!(found(&project).is_empty());
    project
        .tracks
        .iter_mut()
        .find(|t| t.id == "a1")
        .unwrap()
        .muted = true;
    assert_eq!(of(&found(&project), "sound"), ["boom"]);
    edit.set("hit", json!({"start":30}));
    assert_eq!(of(&found(&edit.project()), "seconds"), [json!(2.0)]);
}

#[test]
fn a_static_uploader_mark_is_different_from_a_camera_stamp_or_a_passing_sign() {
    let mut edit = Edit::new("bodycam");
    edit.shot("scene", (0, 240), 5.0, json!({}));
    let mut file = read();
    for second in 5..13 {
        file.text.insert(
            second,
            vec![seen([0.6, 0.01, 0.96, 0.05], "AXON BODY 3 X60AC1210")],
        );
    }
    file.text
        .get_mut(&6)
        .unwrap()
        .push(seen([0.03, 0.04, 0.2, 0.09], "Main Street"));
    assert!(edit.seen(&file, "source_watermark").is_empty());
    for second in 7..13 {
        file.text
            .get_mut(&second)
            .unwrap()
            .push(seen([0.03, 0.04, 0.2, 0.09], "@OtherChannel"));
    }
    let warnings = edit.seen(&file, "source_watermark");
    assert_eq!(of(&warnings, "start"), [60]);
    edit.set(
        "scene",
        json!({"crop":{"left":0.25,"right":0,"top":0,"bottom":0}}),
    );
    assert!(edit.seen(&file, "source_watermark").is_empty());
}
