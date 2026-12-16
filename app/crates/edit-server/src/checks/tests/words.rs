//! The old cases for the words on screen.

use serde_json::{json, Value};

use super::{of, Edit};

fn text(words: &str, name: &str) -> Value {
    json!({ "text": words, "name": name })
}

#[test]
fn a_subtitle_past_its_cut_is_flagged() {
    let mut edit = Edit::new("bodycam");
    // A cut at 100; a split at 200 that carries straight on.
    for (id, start, source) in [("a", 0, 10.0), ("b", 100, 50.0), ("c", 200, 53.333_333)] {
        edit.clip(
            "video",
            id,
            "v1",
            (start, 100),
            json!({ "media": "m1", "source_in": source }),
        );
    }
    edit.clip(
        "text",
        "over",
        "v2",
        (80, 30),
        text("over the cut", "Subtitle · A"),
    )
    .clip(
        "text",
        "split",
        "v2",
        (180, 30),
        text("over the split", "Subtitle · A"),
    );
    assert_eq!(of(&edit.kinds("subtitle_past_cut"), "clip"), ["over"]);
}

#[test]
fn notes_boxed_dates_and_words_under_a_blur_or_black_are_flagged() {
    let mut edit = Edit::new("bodycam");
    edit.clip("text", "note", "v2", (0, 30), text("Go to the [unclear]", "Line"))
        .clip("text", "fine", "v2", (30, 30), text("Go to the store", "Line"))
        .clip("text", "date", "v2", (60, 60), json!({ "text": "July 22, 2023", "style": { "glow": { "enabled": true } } }))
        .clip("adjustment", "blur", "v3", (40, 10), json!({ "blur": { "radius": 45.0, "x": 450.0, "y": -450.0, "width": 1100.0, "height": 180.0 } }));
    assert_eq!(of(&edit.kinds("placeholder_text"), "clip"), ["note"]);
    assert_eq!(of(&edit.kinds("date_style"), "clip"), ["date"]);
    // Any blur above the words, wherever its box is.
    assert_eq!(of(&edit.kinds("text_under_blur"), "clip"), ["fine"]);

    let mut edit = Edit::new("bodycam");
    let black = json!([0.0, 0.0, 0.0, 1.0]);
    edit.clip("solid", "second", "v2", (100, 30), json!({ "fill": black }))
        .clip("solid", "dip", "v2", (200, 30), json!({ "fill": black, "keyframes": { "opacity": [{ "frame": 0, "value": 0.0 }, { "frame": 29, "value": 1.0 }] } }))
        .clip("text", "teaser", "v3", (103, 27), text("Stephanie, here's the situation.", "Subtitle (teaser)"))
        .clip("text", "fading", "v3", (205, 20), text("Fading out.", "Subtitle"))
        .clip("text", "after", "v1", (127, 40), text("After it.", "Subtitle"));
    let found = edit.kinds("line_under_black");
    assert_eq!(
        (of(&found, "subtitle"), of(&found, "end")),
        (vec![json!("teaser")], vec![json!(130)])
    );
}

#[test]
fn a_courtrooms_words_are_big_and_its_subtitles_white() {
    let mut edit = Edit::new("bodycam");
    let sized = |words: &str, name: &str, size: i64| json!({ "text": words, "name": name, "style": { "size": size } });
    edit.clip("text", "oath", "v1", (0, 60), sized("*UNDER OATH*", "Reaction • Oath", 44))
        .clip("text", "name", "v2", (0, 60), sized("JOSHUA MCCLUSKEY", "Name • Joshua", 64))
        .clip("text", "sub", "v3", (0, 60), sized("Unintentionally, sir.", "Subtitle", 48))
        .clip("text", "blue", "v3", (60, 60), json!({ "text": "Yes, sir.", "name": "Subtitle · Trooper", "style": { "size": 48, "color": [0.4, 0.6, 1.0, 1.0] } }));
    assert!(edit.kinds("small_text").is_empty() && edit.kinds("subtitle_coloured").is_empty());
    edit.value["style"] = json!("courtroom");
    let found = edit.kinds("small_text");
    assert_eq!(
        (of(&found, "clip"), of(&found, "size")),
        (vec![json!("oath")], vec![json!(44)])
    );
    assert_eq!(of(&edit.kinds("subtitle_coloured"), "clip"), ["blue"]);
}

#[test]
fn an_actual_image_label_over_a_window_is_flagged() {
    let mut edit = Edit::new("bodycam");
    edit.clip(
        "solid",
        "window",
        "v2",
        (0, 90),
        json!({ "name": "Desktop · Photo Viewer" }),
    )
    .clip("text", "tag", "v3", (10, 60), text("(actual image)", "Tag"))
    .clip(
        "text",
        "whole",
        "v3",
        (200, 60),
        text("[ACTUAL PHOTO]", "Tag 2"),
    );
    assert_eq!(of(&edit.kinds("actual_label_in_window"), "clip"), ["tag"]);
}

#[test]
fn words_that_leave_the_frame_are_flagged_where_they_leave_it() {
    let mut edit = Edit::new("bodycam");
    let placed = |x: f64, y: f64, preset: &str| json!({ "text": "AND HOLD YOU DOWN", "style": { "size": 80 }, "transform": { "x": x, "y": y }, "animation": { "preset": preset, "duration": 12 } });
    // Its box is 762 × 92.
    edit.clip("text", "inside", "v2", (0, 60), placed(0.0, 400.0, "none"))
        .clip("text", "left", "v2", (60, 60), placed(-700.0, 0.0, "none"))
        // Inside where it rests, below the frame as it rises in.
        .clip("text", "rises", "v2", (120, 60), placed(0.0, 490.0, "rise"));
    let found = edit.kinds("text_off_frame");
    assert_eq!(
        found
            .iter()
            .map(|one| (
                one["clip"].as_str().unwrap(),
                one["edge"].as_str().unwrap(),
                one["at"].as_i64().unwrap()
            ))
            .collect::<Vec<_>>(),
        [("left", "left", 60), ("rises", "bottom", 120)]
    );
}

#[test]
fn a_listed_word_left_plain_and_stars_nothing_explains_are_flagged() {
    let mut edit = Edit::new("bodycam");
    let caption = |words: &str| text(words, "Caption · Officer");
    edit.clip(
        "text",
        "plain",
        "v2",
        (0, 30),
        caption("Stop fucking moving"),
    )
    .clip(
        "text",
        "right",
        "v2",
        (30, 30),
        caption("Stop f****** moving"),
    )
    .clip(
        "text",
        "over",
        "v2",
        (60, 30),
        caption("Open the d*** z*****"),
    )
    .clip("text", "mostly", "v2", (90, 30), caption("f****** s**t"));
    assert_eq!(of(&edit.kinds("word_unstarred"), "word"), ["fucking"]);
    assert_eq!(
        of(&edit.kinds("caption_overstarred"), "clip"),
        ["over", "mostly"]
    );

    // A neglect case's words and a word's other forms explain stars; plain, they're never asked for.
    let mut edit = Edit::new("bodycam");
    edit.clip(
        "text",
        "a",
        "v2",
        (0, 30),
        caption("The k*ds were alone outside all day in endang*rment"),
    )
    .clip(
        "text",
        "b",
        "v2",
        (30, 30),
        caption("k*ds ch*ld endang*rment"),
    )
    .clip("text", "c", "v2", (60, 30), caption("He k***** her there"))
    .clip("text", "d", "v2", (90, 30), caption("The kids left"))
    .clip(
        "text",
        "e",
        "v2",
        (120, 30),
        text("z*****", "Chapter number"),
    );
    assert!(
        edit.kinds("word_unstarred").is_empty() && edit.kinds("caption_overstarred").is_empty()
    );

    // A word kept heard on purpose stays plain.
    let mut edit = Edit::new("bodycam");
    edit.media(
        "m",
        "video",
        "tape",
        60.0,
        json!({ "markers": [{ "time": 0.5, "name": "not muted", "note": "fucking" }] }),
    )
    .clip("audio", "sound", "a1", (0, 300), json!({ "media": "m" }))
    .clip(
        "text",
        "kept",
        "v2",
        (0, 60),
        caption("Stop fucking moving"),
    );
    assert!(edit.kinds("word_unstarred").is_empty());
    // The video's own title too.
    let mut edit = Edit::new("bodycam");
    edit.value["name"] = json!("A Mother Accused of Child Abuse");
    edit.clip(
        "text",
        "title",
        "v2",
        (0, 30),
        text("A Mother Accused of Child Abuse", "Title"),
    );
    assert!(edit.kinds("word_unstarred").is_empty());
}

#[test]
fn a_quote_gone_before_its_read_or_over_a_cut_is_flagged() {
    let mut edit = Edit::new("bodycam");
    let quote = |words: &str| text(words, "Red quote");
    edit.clip(
        "text",
        "q1",
        "v3",
        (0, 66),
        quote("“Like that Lakewood Church feeling that I had…”"),
    )
    .clip(
        "text",
        "q2",
        "v3",
        (600, 180),
        quote("“When I rang the doorbell, Wayne answered.”"),
    )
    .clip(
        "text",
        "q3",
        "v3",
        (1200, 180),
        quote("“When I rang the doorbell, Wayne answered.”"),
    )
    .clip(
        "video",
        "b1",
        "v2",
        (1200, 90),
        json!({ "media": "m1", "name": "Cut-in 3 · B-roll: room" }),
    )
    .clip(
        "video",
        "b2",
        "v2",
        (1290, 90),
        json!({ "media": "m1", "source_in": 3.0, "name": "Cut-in 3 · B-roll: room" }),
    );
    let found = edit.kinds("text_short");
    assert_eq!(of(&found, "clip"), ["q1", "q3"]);
    assert_eq!(
        (found[0]["at_least"].clone(), found[1]["cut_under"].clone()),
        (json!(4.2), json!(1290))
    );
}

#[test]
fn a_file_viewer_held_too_short_or_over_a_cut_is_flagged() {
    let mut edit = Edit::new("bodycam");
    edit.clip("video", "a", "v1", (0, 100), json!({ "media": "m1" }))
        .clip("video", "b", "v1", (100, 300), json!({ "media": "m1", "source_in": 60.0 }))
        .clip("video", "view", "v2", (50, 90), json!({ "media": "m1", "source_in": 200.0, "name": "File Viewer", "transform": { "scale": 0.3 } }));
    assert_eq!(of(&edit.kinds("graphic_short"), "seconds"), [3.0]);
    assert_eq!(of(&edit.kinds("viewer_over_cut"), "cut"), [100]);
    edit.set("view", json!({ "start": 110, "duration": 130 }));
    assert!(edit.kinds("graphic_short").is_empty() && edit.kinds("viewer_over_cut").is_empty());
}

#[test]
fn too_few_windows_screens_and_a_sparse_one_are_flagged() {
    let mut edit = Edit::new("bodycam");
    let cut_in = json!({ "kind": "narration", "text": "He left.", "notes": [] });
    edit.value["script"] = json!({ "source": "doc", "blocks": vec![cut_in; 12] });
    edit.clip(
        "solid",
        "n",
        "v2",
        (0, 90),
        json!({ "name": "Cut-in 3 · Desktop · Notepad" }),
    );
    let found = edit.kinds("windows_underused");
    assert_eq!(
        (of(&found, "screens"), of(&found, "at_least")),
        (vec![json!(1)], vec![json!(2)])
    );
    assert_eq!(
        of(&edit.kinds("desktop_sparse"), "desktop"),
        ["Cut-in 3 · Desktop"]
    );
    // Another style's edit isn't asked for any.
    edit.value["style"] = json!("courtroom");
    assert!(edit.kinds("windows_underused").is_empty() && edit.kinds("desktop_sparse").is_empty());
}
