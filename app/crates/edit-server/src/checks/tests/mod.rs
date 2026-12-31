//! The old audit's cases (edit_plan.test.ts, edit_review.test.ts, sfx_hits, typing_sounds, riser), by kind.

mod content;
mod framing;
mod levels;
mod onscreen;
mod scan;
mod words;

use std::sync::Arc;

use edit_core::Project;
use serde_json::{json, Value};

use super::speech::Heard;
use super::{kind_of, of_project};
use crate::transcribe::Transcript;

/// An edit built a clip at a time.
pub struct Edit {
    pub value: Value,
    pub heard: Heard,
}

impl Edit {
    /// Tracks v1 (the cut), v2, v3, then a1 and a2; `m1` is ten minutes of 1080p footage with no sound.
    pub fn new(style: &str) -> Self {
        let mut edit = Self {
            value: json!({
                "version": 1, "id": "p", "name": "Edit", "style": style,
                "settings": { "width": 1920, "height": 1080, "fps": 30 },
                "tracks": [
                    { "id": "v1", "kind": "video" }, { "id": "v2", "kind": "video" }, { "id": "v3", "kind": "video" },
                    { "id": "a1", "kind": "audio" }, { "id": "a2", "kind": "audio" },
                ],
                "media": [], "clips": [], "next_id": 1000
            }),
            heard: Heard::new(),
        };
        edit.media("m1", "video", "f.mp4", 600.0, json!({ "has_audio": false }));
        edit
    }

    fn push(&mut self, list: &str, mut base: Value, more: &Value) -> &mut Self {
        for (key, value) in more.as_object().into_iter().flatten() {
            base[key] = value.clone();
        }
        self.value[list].as_array_mut().unwrap().push(base);
        self
    }

    pub fn media(
        &mut self,
        id: &str,
        kind: &str,
        name: &str,
        duration: f64,
        more: Value,
    ) -> &mut Self {
        let (width, height) = if kind == "audio" {
            (0, 0)
        } else {
            (1920, 1080)
        };
        self.push(
            "media",
            json!({ "id": id, "name": name, "path": format!("/{id}/{name}"), "kind": kind, "duration": duration,
                    "width": width, "height": height, "fps": 30.0, "has_audio": kind != "image" }),
            &more,
        )
    }

    pub fn clip(
        &mut self,
        kind: &str,
        id: &str,
        track: &str,
        span: (i64, i64),
        more: Value,
    ) -> &mut Self {
        let mut base =
            json!({ "id": id, "type": kind, "track": track, "start": span.0, "duration": span.1 });
        if matches!(kind, "video" | "audio") {
            base["source_in"] = json!(0.0);
        }
        if kind == "solid" {
            base["fill"] = json!([0.0, 0.0, 0.0, 1.0]);
        }
        self.push("clips", base, &more)
    }

    pub fn set(&mut self, id: &str, more: Value) -> &mut Self {
        let clip = self.value["clips"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|clip| clip["id"] == id)
            .unwrap();
        for (key, value) in more.as_object().into_iter().flatten() {
            clip[key] = value.clone();
        }
        self
    }

    pub fn remove(&mut self, id: &str) -> &mut Self {
        self.value["clips"]
            .as_array_mut()
            .unwrap()
            .retain(|clip| clip["id"] != id);
        self
    }

    /// What `media` is heard saying.
    pub fn says(&mut self, media: &str, words: &[(&str, f64, f64)]) -> &mut Self {
        let words: Vec<Value> = words
            .iter()
            .map(|(text, start, end)| json!({ "text": text, "start": start, "end": end, "speaker": "speaker_0" }))
            .collect();
        self.transcript(media, json!({ "model": "test", "language": null, "words": words, "speakers": {}, "roles": {}, "colors": {} }))
    }

    pub fn transcript(&mut self, media: &str, words: Value) -> &mut Self {
        let words: Transcript = Transcript::from_json(&words).unwrap();
        self.heard.insert(media.to_owned(), Arc::new(words));
        self
    }

    pub fn project(&self) -> Project {
        serde_json::from_value(self.value.clone()).unwrap()
    }

    pub fn kinds(&self, kind: &str) -> Vec<Value> {
        of_project(&self.project(), &self.heard)
            .into_iter()
            .filter(|issue| kind_of(issue) == kind)
            .collect()
    }
}

fn of(issues: &[Value], field: &str) -> Vec<Value> {
    issues.iter().map(|issue| issue[field].clone()).collect()
}

#[test]
fn every_pattern_compiles_and_an_empty_edit_has_nothing_wrong() {
    let edit = Edit::new("bodycam");
    assert_eq!(
        of_project(&edit.project(), &edit.heard),
        Vec::<Value>::new()
    );
}

#[test]
fn the_same_broll_moment_twice_is_flagged() {
    let mut edit = Edit::new("bodycam");
    edit.clip("solid", "s", "v1", (0, 900), json!({}))
        // Two cuts of one moment, butted: one shot.
        .clip(
            "video",
            "b1",
            "v2",
            (0, 60),
            json!({ "media": "m1", "source_in": 10.0 }),
        )
        .clip(
            "video",
            "b2",
            "v2",
            (60, 60),
            json!({ "media": "m1", "source_in": 11.0 }),
        )
        // The same moment again, later.
        .clip(
            "video",
            "b3",
            "v2",
            (600, 90),
            json!({ "media": "m1", "source_in": 10.5 }),
        );
    assert_eq!(edit.kinds("repeated_broll").len(), 2);
    // A drawn still on two screens is no moment of footage.
    edit.media("wall", "image", "wallpaper", 30.0, json!({}))
        .clip(
            "video",
            "w1",
            "v3",
            (200, 90),
            json!({ "media": "wall", "name": "Desktop · wallpaper" }),
        )
        .clip(
            "video",
            "w2",
            "v3",
            (700, 90),
            json!({ "media": "wall", "name": "Desktop · wallpaper" }),
        );
    assert_eq!(edit.kinds("repeated_broll").len(), 2);
}

#[test]
fn a_persons_photo_in_cut_in_after_cut_in_is_flagged() {
    let mut edit = Edit::new("bodycam");
    edit.media("vo", "audio", "vo.wav", 600.0, json!({}))
        .media(
            "face",
            "image",
            "face.png",
            30.0,
            json!({ "width": 800, "height": 800 }),
        )
        .media(
            "chrome",
            "image",
            "desktop-window-file-viewer-v2.png",
            30.0,
            json!({ "path": "/home/graphics/desktop-window-file-viewer.png" }),
        )
        .clip("video", "base", "v1", (0, 3000), json!({ "media": "m1" }));
    for index in 0..5 {
        let at = 300 + index * 500;
        edit.clip(
            "audio",
            &format!("n{index}"),
            "a1",
            (at, 200),
            json!({ "media": "vo", "source_in": index * 10, "name": "Voice-over" }),
        )
        // The window's own frame, in every File Viewer, is no one's face.
        .clip(
            "video",
            &format!("w{index}"),
            "v3",
            (at + 30, 90),
            json!({ "media": "chrome", "name": "File Viewer" }),
        );
        if index < 4 {
            edit.clip(
                "video",
                &format!("f{index}"),
                "v2",
                (at + 30, 90),
                json!({ "media": "face", "name": "File Viewer · Chandler" }),
            );
        }
    }
    let found = edit.kinds("face_overused");
    assert_eq!(of(&found, "cut_ins"), [4]);
    // In two cut-ins it's where they're named and where the story turns.
    edit.remove("f2").remove("f3");
    assert!(edit.kinds("face_overused").is_empty());
}

#[test]
fn stacked_copies_repeated_pictures_and_pause_jumps_are_flagged() {
    let mut edit = Edit::new("bodycam");
    let same = json!({ "media": "m1", "source_in": 3.0, "name": "Cut-in 3 · Desktop · Notepad" });
    edit.clip("video", "a", "v1", (0, 90), same.clone())
        .clip("video", "b", "v2", (0, 90), same)
        .clip(
            "video",
            "c",
            "v3",
            (30, 60),
            json!({ "media": "m1", "source_in": 3.0 }),
        );
    assert_eq!(of(&edit.kinds("stacked_copies"), "count"), [1]);

    let mut edit = Edit::new("bodycam");
    edit.media(
        "n1",
        "image",
        "An inside look.png",
        30.0,
        json!({ "width": 1200, "height": 800 }),
    )
    .media(
        "n2",
        "image",
        "An inside look.png",
        30.0,
        json!({ "width": 1200, "height": 800 }),
    )
    .clip("video", "a", "v1", (0, 3000), json!({ "media": "m1" }))
    .clip("video", "b", "v2", (100, 90), json!({ "media": "n1" }))
    .clip("video", "c", "v2", (2000, 90), json!({ "media": "n2" }));
    assert_eq!(
        of(&edit.kinds("repeated_picture"), "at"),
        [json!([100, 2000])]
    );

    let mut edit = Edit::new("bodycam");
    edit.clip("video", "a", "v1", (0, 78), json!({ "media": "m1", "transform": { "scale": 1.6 },
            "keyframes": { "scale": [{ "frame": 0, "value": 1.63, "ease": "linear" }, { "frame": 77, "value": 1.65, "ease": "linear" }] } }))
        .clip("video", "b", "v2", (78, 90), json!({ "media": "m1", "source_in": 4.0, "speed": 0.05, "name": "Pause", "transform": { "scale": 1.43 } }));
    let found = edit.kinds("pause_jump");
    assert_eq!(
        (found[0]["from"].clone(), found[0]["to"].clone()),
        (json!(1.65), json!(1.43))
    );
}

#[test]
fn a_long_shot_seen_for_a_moment_is_a_glimpse() {
    let mut edit = Edit::new("bodycam");
    edit.media("m2", "video", "g.mp4", 600.0, json!({}))
        .clip("video", "base", "v1", (0, 300), json!({ "media": "m1" }))
        // A 4 s shot under a pause but for its first 6 frames and its last 12.
        .clip("video", "shot", "v2", (60, 120), json!({ "media": "m2" }))
        .clip(
            "video",
            "over",
            "v3",
            (66, 102),
            json!({ "media": "m1", "source_in": 20.0 }),
        )
        // A shot held a whole second is no glimpse; a flash is meant to be quick.
        .clip(
            "video",
            "held",
            "v2",
            (200, 30),
            json!({ "media": "m2", "source_in": 9.0 }),
        )
        .clip(
            "video",
            "flash",
            "v2",
            (250, 4),
            json!({ "media": "m2", "source_in": 9.0, "name": "Flash" }),
        );
    let mut found: Vec<(i64, i64)> = edit
        .kinds("glimpse")
        .iter()
        .map(|issue| {
            (
                issue["start"].as_i64().unwrap(),
                issue["frames"].as_i64().unwrap(),
            )
        })
        .collect();
    found.sort_unstable();
    assert_eq!(found, [(60, 6), (168, 12)]);
}

#[test]
fn long_broll_and_music_that_outstays_its_song_are_flagged() {
    let mut edit = Edit::new("bodycam");
    edit.media(
        "song",
        "audio",
        "Song.wav",
        120.0,
        json!({ "path": "/home/library/music/abc/Song.wav" }),
    )
    .media("vo", "audio", "vo.mp3", 30.0, json!({}))
    .clip("solid", "s", "v1", (0, 3000), json!({}))
    .clip(
        "video",
        "b1",
        "v2",
        (0, 120),
        json!({ "media": "m1", "source_in": 10.0, "name": "Cut-in 1 · B-roll: a" }),
    )
    .clip(
        "video",
        "b2",
        "v2",
        (120, 150),
        json!({ "media": "m1", "source_in": 100.0, "name": "Cut-in 1 · B-roll: b" }),
    )
    .clip(
        "audio",
        "n",
        "a1",
        (0, 600),
        json!({ "media": "vo", "name": "Voice-over" }),
    );
    for (id, start, duration) in [("s1", 0, 300), ("s2", 1000, 300), ("s3", 2000, 900)] {
        edit.clip(
            "audio",
            id,
            "a2",
            (start, duration),
            json!({ "media": "song" }),
        );
    }
    assert_eq!(of(&edit.kinds("long_broll_shot"), "seconds"), [5.0]);
    assert_eq!(of(&edit.kinds("music_bed_long"), "seconds"), [30.0]);
    assert_eq!(
        of(&edit.kinds("music_repeated"), "starts"),
        [json!([0, 1000, 2000])]
    );
    assert_eq!(
        of(&edit.kinds("music_stops_mid_narration"), "narration_left"),
        [10.0]
    );
    // A courtroom holds its hearing's shots.
    edit.value["style"] = json!("courtroom");
    assert!(edit.kinds("long_broll_shot").is_empty());
}

#[test]
fn the_interrogations_last_page_keeps_its_picture() {
    let mut edit = Edit::new("interrogation");
    edit.media(
        "mug",
        "image",
        "mug.png",
        30.0,
        json!({ "width": 800, "height": 1000 }),
    )
    .clip("video", "base", "v1", (0, 900), json!({ "media": "m1" }))
    .clip(
        "video",
        "r1",
        "v2",
        (600, 300),
        json!({ "media": "mug", "name": "Resolution · mugshot" }),
    )
    .clip(
        "text",
        "page",
        "v3",
        (600, 180),
        json!({ "text": "He was charged.", "name": "Resolution · page 1" }),
    )
    .clip(
        "video",
        "r2",
        "v3",
        (780, 120),
        json!({ "media": "mug", "name": "Resolution · mugshot full" }),
    );
    assert_eq!(edit.kinds("end_new_picture").len(), 1);
    edit.remove("r2");
    assert!(edit.kinds("end_new_picture").is_empty());
}

#[test]
fn a_sound_effect_playing_several_of_its_hits_is_flagged() {
    let hits = json!([{ "time": 0.025, "name": "hit" }, { "time": 0.56, "name": "another hit" }, { "time": 1.16, "name": "another hit" }]);
    let mut edit = Edit::new("bodycam");
    edit.media(
        "c",
        "audio",
        "User Interface, Click, Button, Variations.wav",
        1.24,
        json!({ "markers": hits }),
    )
    .clip("solid", "s", "v1", (0, 300), json!({}))
    .clip(
        "audio",
        "c1",
        "a1",
        (90, 38),
        json!({ "media": "c", "volume_db": -8.0 }),
    );
    let found = edit.kinds("sfx_several_hits");
    assert_eq!(of(&found, "hits"), [3]);
    assert!(
        found[0]["fix"]
            .as_str()
            .unwrap()
            .contains("duration 16 frames"),
        "{found:?}"
    );
    // One hit's stretch, or the last click alone, is fine.
    edit.set("c1", json!({ "duration": 6 }));
    assert!(edit.kinds("sfx_several_hits").is_empty());
    edit.set("c1", json!({ "duration": 3, "source_in": 1.15 }));
    assert!(edit.kinds("sfx_several_hits").is_empty());
}

#[test]
fn a_riser_left_early_by_a_moved_cut_is_flagged() {
    let mut edit = Edit::new("bodycam");
    edit.media(
        "r",
        "audio",
        "Riser_1sec.mp3",
        0.972_854,
        json!({ "markers": [{ "time": 0.795, "name": "hit" }] }),
    )
    .clip("solid", "s", "v1", (0, 600), json!({}))
    .clip("audio", "rise", "a1", (276, 29), json!({ "media": "r" }))
    .clip(
        "adjustment",
        "fl",
        "v2",
        (303, 12),
        json!({ "name": "Bridge flash" }),
    );
    let found = edit.kinds("riser_off_cut");
    assert_eq!(
        (of(&found, "cut"), of(&found, "frames_off")),
        (vec![json!(309)], vec![json!(9)])
    );
    assert!(
        found[0]["fix"]
            .as_str()
            .unwrap()
            .contains("move it to start 285"),
        "{found:?}"
    );
    edit.set("rise", json!({ "start": 285 }));
    assert!(edit.kinds("riser_off_cut").is_empty());
}

fn typing() -> Edit {
    let name = "Computers, Keyboard & Mouse, Typewriter, Typing, Keys, Vintage.wav";
    let mut edit = Edit::new("courtroom");
    edit.media("tw", "audio", name, 3.6, json!({}))
        .clip("text", "line", "v2", (100, 200), json!({ "text": "PLEA: JAN. 30", "animation": { "preset": "typewriter", "duration": 1, "stagger": 2 } }))
        .clip("audio", "snd", "a1", (94, 108), json!({ "media": "tw", "source_in": 0.4, "volume_db": -6.0, "name": "Computers, Keyboard & Mouse, Typewriter, Typing, Keys, Vintage" }));
    edit
}

#[test]
fn a_typing_sound_starts_on_its_lines_first_letter_and_stops_on_its_last() {
    let edit = typing();
    assert_eq!(edit.kinds("typing_sound_off").len(), 1);
    // Eleven letters two frames apart: the last at frame 20.
    let mut project = edit.project();
    assert_eq!(
        super::sounds::fit_typing(&mut project, &super::sounds::Waves::new()),
        1
    );
    let sound = project.clip("snd").unwrap();
    assert_eq!((sound.start, sound.duration, sound.fade_out), (100, 21, 2));
    assert_eq!(
        super::sounds::fit_typing(&mut project, &super::sounds::Waves::new()),
        0
    );
    // Three seconds early, running into the line: not snapped, said.
    let mut early = typing();
    early.set("snd", json!({ "start": 10, "duration": 107 }));
    assert_eq!(
        super::sounds::fit_typing(&mut early.project(), &super::sounds::Waves::new()),
        0
    );
    assert_eq!(
        of(&early.kinds("typing_sound_off"), "line"),
        [json!([100, 121])]
    );
    // Over a coded effect that doesn't say when it types: said, with what its page needs.
    let mut coded = typing();
    coded.remove("line");
    assert_eq!(coded.kinds("typing_sound_off").len(), 1);
    coded
        .media(
            "papers",
            "video",
            "case-papers",
            10.0,
            json!({ "effect": "case-papers", "has_audio": false }),
        )
        .clip(
            "video",
            "sheet",
            "v1",
            (50, 300),
            json!({ "media": "papers" }),
        );
    let said = coded.kinds("typing_sound_off");
    assert_eq!(of(&said, "effect"), ["case-papers"]);
    assert!(
        said[0]["fix"].as_str().unwrap().contains("window.typing"),
        "{said:?}"
    );
}

#[test]
fn a_typing_sound_over_a_coded_effect_is_cut_to_the_line_its_page_types() {
    let mut edit = typing();
    edit.remove("line");
    // Its second line types from 2 s to 2.6 s, and the clip starts 1 s in: from frame 70 + 30.
    edit.media(
        "lines",
        "video",
        "cutin-key-lines",
        10.0,
        json!({ "effect": "cutin-key-lines", "has_audio": false, "typing": [[0.1, 0.5], [2.0, 2.6]] }),
    )
    .clip(
        "video",
        "cut",
        "v1",
        (70, 200),
        json!({ "media": "lines", "source_in": 1.0 }),
    );
    assert_eq!(edit.kinds("typing_sound_off").len(), 1);
    let mut project = edit.project();
    assert_eq!(
        super::sounds::fit_typing(&mut project, &super::sounds::Waves::new()),
        1
    );
    let sound = project.clip("snd").unwrap();
    // To the frame its last letter lands on, that one heard too.
    assert_eq!((sound.start, sound.duration), (100, 19));
    assert_eq!(
        super::sounds::fit_typing(&mut project, &super::sounds::Waves::new()),
        0
    );
}

#[test]
fn typing_is_heard_from_its_first_letter_and_stops_where_the_typing_pauses() {
    // A title typed in three goes, one sound laid across them all from a file silent for its first 2.36 s (#218).
    let mut edit = Edit::new("courtroom");
    edit.media("keys", "audio", "Writing on keyboard Sound Effect [Typing].m4a", 18.97, json!({}))
        .media("title", "video", "title-main", 8.0, json!({ "effect": "title-main", "has_audio": false, "typing": [[1.017, 1.4326], [1.777, 1.9326], [2.417, 3.1037]] }))
        .clip("video", "card", "v1", (1064, 232), json!({ "media": "title" }))
        .clip("audio", "snd", "a1", (1090, 200), json!({ "media": "keys", "source_in": 0.0, "name": "Writing on keyboard" }));
    let mut wave = vec![0_u8; 236];
    wave.extend([60; 1661]);
    let waves = super::sounds::Waves::from([("keys".to_owned(), wave)]);
    let mut project = edit.project();
    assert_eq!(super::sounds::fit_typing(&mut project, &waves), 3);
    let placed = |project: &edit_core::Project| -> Vec<(i64, i64, i64)> {
        let mut sounds: Vec<_> = project
            .clips
            .iter()
            .filter_map(|clip| match &clip.content {
                edit_core::ClipContent::Audio { source_in, .. } => Some((
                    clip.start,
                    clip.duration,
                    (source_in * 100.0).round() as i64,
                )),
                _ => None,
            })
            .collect();
        sounds.sort_unstable();
        sounds
    };
    // Each starts on the frame its first letter shows, on a keystroke, and carries on through the file.
    let cut = placed(&project);
    assert_eq!(
        cut,
        [(1095, 13, 236), (1118, 5, 279), (1137, 22, 296)],
        "{cut:?}"
    );
    project.validate().unwrap();
    assert_eq!(super::sounds::fit_typing(&mut project, &waves), 0);
    // A keystroke someone chose is kept: the title rendered again put it back to second 0.
    for clip in &mut project.clips {
        if let edit_core::ClipContent::Audio { source_in, .. } = &mut clip.content {
            *source_in += 1.0;
        }
    }
    let chosen = placed(&project);
    assert_eq!(super::sounds::fit_typing(&mut project, &waves), 0);
    assert_eq!(placed(&project), chosen);
}

// ---------------------------------------------------------------- what's said

const TEASER: &[(&str, f64, f64)] = &[
    ("Start", 272.38, 272.5),
    ("us", 272.54, 272.6),
    ("a", 272.64, 272.66),
    ("medic", 272.7, 272.88),
    ("right", 272.92, 273.02),
    ("now", 273.06, 273.12),
    ("in", 273.14, 273.18),
    ("the", 273.2, 273.24),
    ("backyard.", 273.26, 273.62),
    ("Come", 274.0, 274.2),
    ("on,", 274.25, 274.4),
    ("baby.", 274.45, 274.8),
    ("Yeah,", 277.2, 277.28),
    ("there", 277.34, 277.44),
    ("it", 277.46, 277.52),
    ("is.", 277.56, 277.74),
    ("Goddamn", 277.82, 278.2),
    ("it.", 278.24, 278.36),
];

/// 272.2–277.2 s of a bodycam, as Mom & Teen's first teaser played it.
fn footage() -> Edit {
    let mut edit = Edit::new("bodycam");
    edit.media("m7", "video", "bodycam", 600.0, json!({}))
        .media("vo", "audio", "Cut-in 1", 10.0, json!({}))
        .clip(
            "video",
            "c24",
            "v1",
            (0, 150),
            json!({ "media": "m7", "source_in": 272.2 }),
        )
        .clip(
            "audio",
            "c25",
            "a1",
            (0, 150),
            json!({ "media": "m7", "source_in": 272.2 }),
        )
        .says("m7", TEASER);
    edit
}

fn range(label: &str, start: f64, end: f64, more: Value) -> Value {
    let mut block = json!({ "kind": "footage", "url": "u", "file": "f", "start": start, "end": end, "label": label, "notes": [], "media": "m7" });
    for (key, value) in more.as_object().into_iter().flatten() {
        block[key] = value.clone();
    }
    block
}

#[test]
fn a_callout_away_from_its_words_is_flagged() {
    let words = [
        ("floor", 3.3),
        ("freshly", 4.0),
        ("mopped", 4.5),
        ("same", 6.0),
        ("way", 6.3),
        ("back", 7.5),
        ("door.", 7.8),
    ];
    let words: Vec<_> = words
        .iter()
        .map(|(text, at)| (*text, *at, at + 0.3))
        .collect();
    let mut edit = Edit::new("bodycam");
    edit.media("vo", "audio", "voice-over", 30.0, json!({}))
        .clip(
            "audio",
            "voice",
            "a1",
            (0, 600),
            json!({ "media": "vo", "name": "Voice-over" }),
        )
        .clip(
            "text",
            "late",
            "v2",
            (185, 78),
            json!({ "text": "“Like they mopped or something?”" }),
        )
        .clip(
            "text",
            "label",
            "v3",
            (300, 30),
            json!({ "text": "Freshly mopped" }),
        )
        .says("vo", &words);
    assert_eq!(of(&edit.kinds("callout_off_speech"), "said_at"), [140]);
    edit.set("late", json!({ "start": 130 }));
    assert!(edit.kinds("callout_off_speech").is_empty());
    edit.set(
        "late",
        json!({ "start": 400, "text": "“I knew her for years”" }),
    );
    assert!(edit.kinds("callout_off_speech").is_empty());
}

#[test]
fn a_script_range_not_played_whole_is_flagged() {
    let mut edit = footage();
    let block = range(
        "4:32-4:38",
        272.0,
        278.0,
        json!({ "notes": ["start...it"], "words": ["start", "it"], "clip": "c24" }),
    );
    edit.value["script"] = json!({ "source": "doc", "blocks": [block] });
    let found = edit.kinds("off_script");
    assert_eq!(
        (of(&found, "clip"), of(&found, "range")),
        (vec![json!("c24")], vec![json!("4:32-4:38")])
    );
    assert!(found[0]["seconds_not_played"].as_f64().unwrap() > 0.5);
    edit.set("c24", json!({ "duration": 190 }));
    assert!(edit.kinds("off_script").is_empty());
    // Its clip gone, its footage played whole by another: nothing to say. Gone altogether: said.
    edit.value["script"]["blocks"][0]["clip"] = json!("gone");
    assert!(edit.kinds("off_script").is_empty());
    edit.remove("c24");
    edit.heard.clear();
    edit.value["script"]["blocks"][0]
        .as_object_mut()
        .unwrap()
        .remove("words");
    assert_eq!(of(&edit.kinds("off_script"), "clip_gone"), [true]);
}

#[test]
fn one_range_played_late_doesnt_put_every_range_after_it_out_of_order() {
    let mut edit = footage();
    edit.remove("c24").remove("c25");
    for (id, start, source) in [
        ("a", 0, 10),
        ("b", 900, 20),
        ("c", 120, 30),
        ("d", 240, 40),
        ("e", 360, 50),
    ] {
        edit.clip(
            "video",
            id,
            "v1",
            (start, 60),
            json!({ "media": "m7", "source_in": source }),
        );
    }
    let blocks: Vec<Value> = [
        ("A", 10.0),
        ("B", 20.0),
        ("C", 30.0),
        ("D", 40.0),
        ("E", 50.0),
    ]
    .iter()
    .map(|(label, start)| range(label, *start, start + 1.0, json!({})))
    .collect();
    edit.value["script"] = json!({ "source": "doc", "blocks": blocks });
    assert_eq!(of(&edit.kinds("script_order"), "range"), ["B"]);
}

#[test]
fn narration_over_the_footages_own_voice_is_flagged_either_way() {
    let mut edit = footage();
    // "baby." ends at frame 78; the narration at 80 leaves two frames.
    edit.set("c25", json!({ "duration": 79 })).clip(
        "audio",
        "n1",
        "a2",
        (80, 60),
        json!({ "media": "vo", "name": "Voice-over" }),
    );
    let found = edit.kinds("voiceover_in_footage");
    assert_eq!(
        (of(&found, "at"), of(&found, "speech_until")),
        (vec![json!(80)], vec![json!(78)])
    );
    edit.set("n1", json!({ "start": 86 }));
    assert!(edit.kinds("voiceover_in_footage").is_empty());
    // No transcript: by where the footage's sound plays.
    edit.heard.clear();
    edit.set("c25", json!({ "duration": 150 }))
        .set("n1", json!({ "start": 100, "duration": 90 }));
    assert_eq!(of(&edit.kinds("voiceover_in_footage"), "at"), [100]);
    edit.set("n1", json!({ "start": 150 }));
    assert!(edit.kinds("voiceover_in_footage").is_empty());
    edit.clip(
        "audio",
        "c27",
        "a1",
        (200, 60),
        json!({ "media": "m7", "source_in": 300.0 }),
    );
    assert_eq!(of(&edit.kinds("voiceover_in_footage"), "at"), [200]);
}

#[test]
fn a_cut_in_showing_footage_that_only_plays_later_is_flagged() {
    let mut edit = footage();
    edit.value["script"] = json!({ "source": "doc", "blocks": [range("teaser", 272.2, 276.2, json!({})), range("later", 100.0, 104.0, json!({}))] });
    edit.clip(
        "video",
        "c26",
        "v1",
        (3000, 150),
        json!({ "media": "m7", "source_in": 100.0 }),
    )
    .clip(
        "audio",
        "c27",
        "a1",
        (3000, 150),
        json!({ "media": "m7", "source_in": 100.0 }),
    )
    .clip(
        "video",
        "c28",
        "v2",
        (300, 60),
        json!({ "media": "m7", "source_in": 101.0 }),
    );
    let found = edit.kinds("footage_ahead");
    assert_eq!(
        (of(&found, "clip"), of(&found, "shows")),
        (vec![json!("c28")], vec![json!("later")])
    );
    // Teasing what plays right after it is fine.
    edit.set("c26", json!({ "start": 600 }))
        .set("c27", json!({ "start": 600 }));
    assert!(edit.kinds("footage_ahead").is_empty());
}

#[test]
fn a_caption_that_isnt_what_is_said_or_is_over_silence_is_flagged() {
    let mut edit = footage();
    edit.clip("text", "wrong", "v2", (54, 24), json!({ "name": "Caption · Officer", "text": "Come on. Come out here." }))
        .clip("text", "right", "v2", (5, 40), json!({ "name": "Caption · Officer", "text": "Start us a medic right now in the backyard." }));
    assert_eq!(of(&edit.kinds("text_not_said"), "clip"), ["wrong"]);
    edit.clip(
        "text",
        "over",
        "v3",
        (180, 40),
        json!({ "name": "Caption · Officer", "text": "Start us a medic right now." }),
    );
    assert_eq!(of(&edit.kinds("subtitle_unheard"), "clip"), ["over"]);
}

#[test]
fn a_short_word_ending_before_a_cut_cannot_extend_it() {
    let mut edit = footage();
    edit.set("c25", json!({"source_in":1.0, "duration":3}))
        .says("m7", &[("Unintentionally,", 0.87, 0.95)]);
    // Its estimated pronunciation reaches beyond the cut. The transcript
    // says none of the word is in this clip.
    for speed in [1.0, 0.0] {
        edit.set("c25", json!({"speed":speed}));
        let project = edit.project();
        let view = crate::checks::view::View::new(&project);
        assert!(
            crate::word_cuts::reports(&view, &super::speech::word_times(&edit.heard)).is_empty()
        );
    }
    edit.set("c25", json!({"speed":1.0}))
        .says("m7", &[("Unintentionally,", 1.01, 1.09)]);
    assert_eq!(
        of(&edit.kinds("cut_mid_word"), "word"),
        ["Unintentionally,"]
    );
}

#[test]
fn separate_takes_can_each_lose_the_same_word_number() {
    let mut edit = Edit::new("bodycam");
    for (track, id, at, word) in [
        ("a1", "first", 0, "today"),
        ("a2", "second", 90, "tomorrow"),
    ] {
        edit.media(id, "audio", "take.wav", 3.0, json!({}))
            .clip(
                "audio",
                id,
                track,
                (at, 30),
                json!({"media":id,"name":"Voice-over"}),
            )
            .says(id, &[("left", 0.1, 0.85), (word, 1.05, 1.40)]);
    }
    let issues = edit.kinds("narration_cut_off");
    assert_eq!(of(&issues, "clip"), ["first", "second"]);
    assert_eq!(of(&issues, "words"), ["today", "tomorrow"]);
    assert_eq!(of(&issues, "side"), ["out", "out"]);
    // A following clip of the same take covers that word in the first take only.
    edit.clip(
        "audio",
        "after",
        "a1",
        (30, 30),
        json!({"media":"first","source_in":1.0,"name":"Voice-over"}),
    );
    assert_eq!(of(&edit.kinds("narration_cut_off"), "clip"), ["second"]);
}

#[test]
fn footage_cut_inside_a_word_is_flagged_with_where_the_word_ends() {
    let mut edit = footage();
    edit.set("c25", json!({ "duration": 72 }));
    let found = edit.kinds("cut_mid_word");
    assert_eq!(found.len(), 1, "{found:?}");
    for (field, value) in [
        ("clip", json!("c25")),
        ("at", json!(72)),
        ("side", json!("out")),
        ("word", json!("baby.")),
        ("word_ends", json!(274.8)),
    ] {
        assert_eq!(found[0][field], value);
    }
    // The same moment carried on by the next clip: no cut heard.
    edit.clip(
        "audio",
        "c26",
        "a1",
        (72, 30),
        json!({ "media": "m7", "source_in": 274.6 }),
    );
    assert!(edit.kinds("cut_mid_word").is_empty());
    edit.remove("c26").set("c25", json!({ "duration": 80 }));
    assert!(edit.kinds("cut_mid_word").is_empty());
    // 0.02 s of a word at the cut: below the margin elsewhere, heard beside a cut-in.
    edit.set("c25", json!({ "duration": 68 }));
    assert!(edit.kinds("cut_mid_word").is_empty());
    edit.clip(
        "audio",
        "vo1",
        "a2",
        (76, 60),
        json!({ "media": "vo", "name": "Voice-over" }),
    );
    assert_eq!(of(&edit.kinds("cut_mid_word"), "word"), ["baby."]);
    // Back after a narration in the middle of a word: trimmed past it, never extended into the room.
    edit.remove("vo1")
        .set(
            "c25",
            json!({ "duration": 80, "source_in": 274.6, "start": 200 }),
        )
        .clip(
            "audio",
            "vo2",
            "a2",
            (140, 52),
            json!({ "media": "vo", "name": "Voice-over" }),
        );
    let found = edit.kinds("cut_mid_word");
    assert_eq!(found[0]["side"], "in");
    assert!(
        found[0]["fix"]
            .as_str()
            .unwrap()
            .contains("trim its start to after the word (to 274.9 s"),
        "{found:?}"
    );
    // The line's own first word cut there is put back, never trimmed off.
    edit.says("m7", &[("We", 274.45, 274.8), ("were", 274.85, 275.1)]);
    assert!(edit.kinds("cut_mid_word")[0]["fix"]
        .as_str()
        .unwrap()
        .contains("extend_clip"));
}

#[test]
fn a_word_the_transcriber_squeezed_is_still_heard_for_a_moment() {
    let mut edit = footage();
    edit.set("c25", json!({ "source_in": 285.0, "duration": 51 }))
        .says(
            "m7",
            &[
                ("Unintentionally,", 285.84, 286.56),
                ("sir.", 286.62, 286.66),
            ],
        );
    assert_eq!(of(&edit.kinds("cut_mid_word"), "word_ends"), [286.82]);
}

#[test]
fn review_counts_speech_covered_by_visible_captions_and_reports_missing_transcripts() {
    use super::speech::subtitle_coverage;
    let mut edit = footage();
    let missing = subtitle_coverage(&edit.project(), &Heard::new());
    assert_eq!(missing["missing_transcripts"], json!(["m7"]));
    let bare = subtitle_coverage(&edit.project(), &edit.heard);
    assert_ne!(bare["checked_words"], 0);
    assert_eq!(bare["checked_words"], bare["uncovered_words"]);
    assert_eq!(bare["examples_seconds"][0]["clip"], "c25");
    edit.clip(
        "text",
        "all",
        "v2",
        (0, 150),
        json!({ "name": "Caption · Officer", "text":"everything" }),
    );
    let covered = subtitle_coverage(&edit.project(), &edit.heard);
    assert_eq!(covered["checked_words"], bare["checked_words"]);
    assert_eq!(covered["uncovered_words"], 0);
    assert_eq!(covered["uncovered_spans"], 0);
}

#[test]
fn speech_with_nothing_on_screen_is_unsubtitled() {
    let mut edit = footage();
    let found = edit.kinds("unsubtitled_speech");
    assert!(!found.is_empty());
    edit.clip(
        "text",
        "all",
        "v2",
        (0, 150),
        json!({ "name": "Caption · Officer", "text": "everything" }),
    );
    assert!(edit.kinds("unsubtitled_speech").is_empty());
    // A stretch the transcriber was unsure of is evidence for hearing it again; music over it explains it away.
    edit.remove("all");
    let words: Vec<Value> = TEASER
        .iter()
        .map(|(text, start, end)| json!({ "text": text, "start": start, "end": end, "confidence": 0.2 }))
        .collect();
    let unsure = json!({ "model": "test", "words": words });
    edit.transcript("m7", unsure.clone());
    let found = edit.kinds("unsubtitled_speech");
    assert!(found[0]["low_confidence_words"].is_number(), "{found:?}");
    assert!(found[0]["fix"]
        .as_str()
        .unwrap()
        .contains("transcribe this range again"));
    let mut noisy = unsure;
    noisy["events"] = json!([{ "start": 272.3, "end": 273.7, "label": "music" }]);
    edit.transcript("m7", noisy);
    assert!(!edit
        .kinds("unsubtitled_speech")
        .iter()
        .any(|issue| issue["words"]
            .as_str()
            .is_some_and(|words| words.starts_with("Start us"))));
}

#[test]
fn words_on_screen_after_theyre_said_are_late() {
    let mut edit = footage();
    let label = |text: &str, name: &str| json!({ "text": text, "name": name });
    edit.clip("text", "t1", "v2", (40, 45), label("MEDIC CALLED", "Label"))
        .clip("text", "t2", "v3", (0, 45), label("BACKYARD", "Label"))
        .clip(
            "text",
            "t3",
            "v3",
            (46, 45),
            label("medic", "Subtitle · Officer"),
        );
    let found = edit.kinds("text_late");
    assert_eq!(
        (
            of(&found, "clip"),
            of(&found, "said_at"),
            of(&found, "start_by")
        ),
        (vec![json!("t1")], vec![json!(18)], vec![json!(0)])
    );
    // Up with a cut-in's picture, its narration in the room after it: not late for the tape's own word before.
    edit.clip(
        "audio",
        "n",
        "a2",
        (48, 90),
        json!({ "media": "m7", "name": "Voice-over", "volume_db": -60.0, "muted": true }),
    );
    assert!(edit.kinds("text_late").is_empty());
}

#[test]
fn a_desktops_lines_are_timed_to_the_words_that_say_them() {
    let mut edit = footage();
    let line = |frame: i64| json!([{ "frame": frame, "name": "desktop line", "note": "- MEDIC IN THE BACKYARD" }]);
    edit.value["markers"] = line(120);
    assert_eq!(of(&edit.kinds("profile_line_off_speech"), "said_at"), [18]);
    edit.value["markers"] = line(20);
    assert!(edit.kinds("profile_line_off_speech").is_empty());
}

#[test]
fn checking_thousands_of_lines_takes_a_moment() {
    let mut edit = Edit::new("bodycam");
    edit.media("m", "video", "tape", 2400.0, json!({}));
    let vocabulary = [
        "come", "on", "baby", "start", "us", "a", "medic", "right", "now", "in", "the", "backyard",
        "sir", "get", "out",
    ];
    let said: Vec<(&str, f64, f64)> = (0..8000_i32)
        .map(|at| {
            (
                vocabulary[usize::try_from(at * 7 % 15).unwrap()],
                f64::from(at) * 0.3,
                f64::from(at) * 0.3 + 0.25,
            )
        })
        .collect();
    for at in 0..1200_usize {
        let second = at * 2;
        let start = i64::try_from(second * 30).unwrap();
        edit.clip(
            "video",
            &format!("v{at}"),
            "v1",
            (start, 60),
            json!({ "media": "m", "source_in": second }),
        )
        .clip(
            "audio",
            &format!("a{at}"),
            "a1",
            (start, 60),
            json!({ "media": "m", "source_in": second }),
        );
        // Every third line has a word nobody says.
        let from = second * 10 / 3;
        let text: Vec<&str> = said[from..(from + 5).min(said.len())]
            .iter()
            .enumerate()
            .map(|(k, word)| {
                if k == 2 && second % 6 == 0 {
                    "zebra"
                } else {
                    word.0
                }
            })
            .collect();
        edit.clip(
            "text",
            &format!("t{at}"),
            if at % 2 == 0 { "v2" } else { "v3" },
            (start, 75),
            json!({ "text": text.join(" "), "name": "Subtitle · Officer" }),
        );
    }
    edit.says("m", &said);
    let project = edit.project();
    let started = std::time::Instant::now();
    let found = of_project(&project, &edit.heard);
    assert!(
        started.elapsed().as_secs_f64() < 5.0,
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        found
            .iter()
            .filter(|issue| kind_of(issue) == "text_not_said")
            .count(),
        400
    );
}

#[test]
fn a_transition_needs_a_change_in_the_picture_and_an_audible_effect() {
    let mut edit = Edit::new("bodycam");
    edit.clip("video", "left", "v1", (0, 300), json!({"media":"m1"}))
        .clip(
            "video",
            "right",
            "v1",
            (300, 300),
            json!({"media":"m1","source_in":10.0}),
        )
        .clip("solid", "fx", "v3", (295, 10), json!({"name":"Flash"}))
        .media("song", "audio", "music.wav", 120.0, json!({}))
        .clip("audio", "bed", "a1", (296, 304), json!({"media":"song"}))
        .media("hit", "audio", "hit.wav", 1.0, json!({}))
        .clip(
            "audio",
            "sound",
            "a2",
            (299, 18),
            json!({"media":"hit","volume_db":-80}),
        );
    assert_eq!(of(&edit.kinds("transition_without_cut"), "at"), [300]);
    assert_eq!(of(&edit.kinds("silent_transition"), "at"), [300]);
    edit.set("right", json!({"source_in":37.0}))
        .set("sound", json!({"volume_db":-6}));
    assert!(edit.kinds("transition_without_cut").is_empty());
    assert!(edit.kinds("silent_transition").is_empty());
    edit.clip(
        "video",
        "over",
        "v2",
        (190, 190),
        json!({"media":"m1","source_in":65.0}),
    );
    assert_eq!(edit.kinds("transition_without_cut").len(), 1);
    edit.set("over", json!({"start":300,"duration":1}));
    assert_eq!(of(&edit.kinds("transition_glitch"), "at"), [300]);
    edit.clip("audio", "double", "a2", (300, 18), json!({"media":"hit"}));
    assert_eq!(edit.kinds("transition_sound_glitch").len(), 1);
    edit.value["tracks"][2]["hidden"] = json!(true);
    assert!(edit.kinds("transition_glitch").is_empty());
    assert!(edit.kinds("transition_sound_glitch").is_empty());
}

#[test]
fn the_checks_keep_first_matches_in_small_and_large_unvalidated_plans() {
    for count in [0, 16] {
        let mut edit = Edit::new("bodycam");
        for i in 0..count {
            let id = format!("extra{i}");
            edit.media(&id, "audio", "voice.wav", 10.0, json!({}));
            edit.push("tracks", json!({"id":id,"kind":"audio"}), &Value::Null);
        }
        edit.media("m1", "audio", "other.wav", 5.0, json!({}));
        edit.push(
            "tracks",
            json!({"id":"v1","kind":"audio","muted":true,"hidden":true}),
            &Value::Null,
        );
        edit.clip(
            "video",
            "c",
            "v1",
            (0, 60),
            json!({"media":"m1","source_in":1.25,"speed":2.0}),
        );
        let project = edit.project();
        let view = super::view::View::new(&project);
        let clip = project.clip("c").unwrap();
        assert_eq!(view.media(clip).map(|m| m.name.as_str()), Some("f.mp4"));
        assert!(
            view.is_footage(clip) && view.visible(clip) && view.heard(clip) && view.on_base(clip)
        );
        assert_eq!(view.level(clip), 5 + count);
        assert_eq!(view.played(clip), (1.25, 5.25, 2.0));
        assert!(view.file("missing").is_none());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn planned_light_leaks_share_one_measured_file_and_keep_a_sound_per_cut() {
    use crate::checks::leaks;
    let home = tempfile::tempdir().unwrap();
    let app = crate::App::open(&crate::Config::new(home.path())).unwrap();
    let file = home.path().join("swoosh.wav");
    let samples = (0..38_400_u16)
        .map(|n| {
            let t = f32::from(n) / 48_000.;
            (1. - (t - 0.4).abs() * 2.5) * (t * 2600.).sin() * 0.2
        })
        .collect();
    std::fs::write(&file, crate::effect_sound::wav(&[samples])).unwrap();
    let mut edit = Edit::new("courtroom");
    edit.value["id"] = json!("p124-1");
    edit.value["tracks"][4]["muted"] = json!(true);
    edit.media(
        "sfx",
        "audio",
        "Swoosh Transition 28.wav.wav",
        0.8,
        json!({"path":file}),
    );
    let live = app.store.put(edit.project(), "test").unwrap();
    let run = |dry| {
        crate::mcp::call(
            &app,
            "apply_edit_plan",
            json!({"base_rev":live.rev,"dry_run":dry,"operations":[
                {"op":"transition","kind":"light_leak","at":120},
                {"op":"transition","kind":"light_leak","at":135},
                {"op":"transition","kind":"burn","at":220}
            ]}),
            Some(live.project.id.clone()),
            crate::mcp::Caller::in_app(),
        )
    };
    run(true).await.unwrap();
    assert_eq!(app.store.get(&live.project.id).unwrap().rev, live.rev);
    run(false).await.unwrap();
    let saved = app.store.get(&live.project.id).unwrap();
    let project = &saved.project;
    let audio: Vec<_> = project.clips.iter().filter(|c| c.is_audio()).collect();
    assert_eq!(audio.len(), 2);
    assert_ne!(audio[0].track, audio[1].track);
    let gain = leaks::gain(&file, 0.8).unwrap();
    for clip in &audio {
        assert_eq!(clip.audio_source(), Some(("sfx", 0., 1.)));
        assert!((f64::from(clip.volume_db()) - gain).abs() < 0.01);
    }
    assert_eq!(leaks::warning(project), None);
    let mut changed = (**project).clone();
    if let edit_core::ClipContent::Audio { volume_db, .. } =
        &mut changed.clip_mut(&audio[1].id).unwrap().content
    {
        *volume_db += 4.;
    }
    assert!(leaks::warning(&changed)
        .unwrap()
        .contains("Swoosh Transition 28"));
}

#[test]
fn the_whole_edit_is_checked_for_the_slowed_swoosh_and_missing_light_leak_sounds() {
    use super::{leaks, view::View};
    let mut edit = Edit::new("courtroom");
    edit.media("short", "audio", "Swoosh 04 - 02.wav", 0.180938, json!({}))
        .clip(
            "adjustment",
            "light",
            "v2",
            (659, 16),
            json!({"name":"Light leak"}),
        )
        .clip(
            "audio",
            "old",
            "a1",
            (660, 9),
            json!({"media":"short","volume_db":-14.8,"speed":0.6}),
        )
        .clip("audio", "normal", "a1", (1910, 5), json!({"media":"short"}))
        .clip(
            "audio",
            "other",
            "a1",
            (1920, 9),
            json!({"media":"short","speed":0.6}),
        )
        .clip(
            "adjustment",
            "hidden",
            "v3",
            (3010, 16),
            json!({"name":"Light leak"}),
        )
        .clip(
            "adjustment",
            "last",
            "v2",
            (60000, 16),
            json!({"name":"Light leak"}),
        );
    edit.value["tracks"][2]["hidden"] = json!(true);
    let project = edit.project();
    let issues = leaks::issues(&View::new(&project));
    let clips = |kind| {
        issues
            .iter()
            .filter(|i| kind_of(i) == kind)
            .map(|i| i["clip"].as_str().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(clips("slowed_swoosh"), ["old", "other"]);
    assert_eq!(clips("light_leak_sound"), ["light", "last"]);
    assert!(leaks::warning(&project).unwrap().contains("0:22"));
}

#[test]
fn typing_checks_start_with_the_text_including_hidden_muted_short_and_missing_clips() {
    use super::sounds;
    let mut edit = typing();
    edit.remove("snd");
    let missing = edit.kinds("typing_sound_missing");
    assert_eq!(of(&missing, "line"), [json!([100, 121])]);
    edit.value["tracks"][1]["hidden"] = json!(true);
    assert!(edit.kinds("typing_sound_missing").is_empty());

    let mut edit = typing();
    edit.set("snd", json!({"start":100,"duration":15}));
    assert_eq!(edit.kinds("typing_sound_missing").len(), 1);
    edit.set("snd", json!({"duration":21}));
    assert!(edit.kinds("typing_sound_missing").is_empty());
    edit.value["tracks"][3]["muted"] = json!(true);
    assert_eq!(edit.kinds("typing_sound_missing").len(), 1);
    edit.value["tracks"][3]["muted"] = json!(false);
    edit.set("snd", json!({"mutes":[{"from":0.6,"to":0.85}]}));
    assert_eq!(edit.kinds("typing_sound_missing").len(), 1);
    edit.set("snd", json!({"mutes":[],"source_in":3.5}));
    assert_eq!(edit.kinds("typing_sound_missing").len(), 1);
    edit.set("snd", json!({"source_in":0.3,"duration":21}));
    edit.set("line", json!({"duration":8}));
    let mut project = edit.project();
    assert_eq!(sounds::fit_typing(&mut project, &sounds::Waves::new()), 1);
    assert_eq!(project.clip("snd").unwrap().duration, 8);
}

#[test]
fn title_word_cues_keep_the_whole_sound_through_the_last_word_across_repeated_passes() {
    use super::sounds::{fit_typing, typing_off, Waves};
    // Nine short bursts in a rendered title. The longer pause separates two sounds.
    let words = [
        [0, 3],
        [16, 3],
        [28, 5],
        [46, 2],
        [50, 4],
        [58, 6],
        [75, 3],
        [99, 3],
        [109, 5],
    ];
    let timing =
        words.map(|[start, len]| [f64::from(start) / 30., f64::from(start + len - 1) / 30.]);
    let mut edit = Edit::new("courtroom");
    edit.media(
        "page",
        "video",
        "title",
        6.,
        json!({"effect":"title","has_audio":false,"typing":timing}),
    )
    .media("keys", "audio", "typewriter.wav", 4., json!({}))
    .clip("video", "card", "v2", (1303, 151), json!({"media":"page"}))
    .clip(
        "audio",
        "first",
        "a1",
        (1303, 78),
        json!({"media":"keys","source_in":0.3,"volume_db":-13,"fade_out":2}),
    )
    .clip(
        "audio",
        "last",
        "a1",
        (1402, 18),
        json!({"media":"keys","source_in":1.67,"volume_db":-13,"fade_out":2}),
    );
    let waves = Waves::from([("keys".into(), vec![80; 400])]);
    let mut project = edit.project();
    assert_eq!(fit_typing(&mut project, &waves), 1);
    assert_eq!(project.clips.len(), 3);
    let first = project.clip("first").unwrap();
    assert_eq!(
        (first.start, first.duration, first.volume_db()),
        (1303, 78, -13.)
    );
    let last = project.clip("last").unwrap();
    assert_eq!((last.start, last.duration), (1402, 15));
    assert_eq!(last.source_timing(), Some((1.67, 1.)));
    assert!(typing_off(&super::view::View::new(&project)).is_empty());
    assert_eq!(fit_typing(&mut project, &waves), 0);
    project.validate().unwrap();
    // A previous pass left fragments. Don't extend one over another. Report each uncovered word.
    edit.remove("last");
    edit.set("first", json!({"duration":3}));
    edit.clip("audio", "piece", "a1", (1319, 3), json!({"media":"keys"}));
    let mut fragments = edit.project();
    assert_eq!(fit_typing(&mut fragments, &waves), 0);
    assert_eq!(edit.kinds("typing_sound_missing").len(), 7);
}

/// #315: a title typed a word at a time, a sound cut to each, read as eight sounds out of time.
#[test]
fn a_sound_for_each_word_of_a_title_is_in_time() {
    let mut edit = typing();
    edit.remove("line").remove("snd");
    edit.media(
        "title",
        "video",
        "cutin-key-lines",
        10.0,
        json!({"effect":"cutin-key-lines","has_audio":false,"typing":[[1.0,1.06],[1.4,1.46],[1.7,1.76]]}),
    )
    .clip("video", "card", "v2", (0, 200), json!({"media":"title"}));
    for (id, start) in [("w1", 30), ("w2", 42), ("w3", 51)] {
        edit.clip(
            "audio",
            id,
            "a1",
            (start, 3),
            json!({"media":"tw","source_in":0.4,"name":"Title typing"}),
        );
    }
    assert!(edit.kinds("typing_sound_off").is_empty());
    assert!(edit.kinds("typing_sound_missing").is_empty());
    edit.set("w2", json!({"start":36}));
    assert_eq!(edit.kinds("typing_sound_off").len(), 1);
}

/// #310, #315: 47 and 39 swooshes were "mistimed" because the typewriter started beside them.
#[test]
fn typing_beside_a_transition_is_not_its_sound() {
    let mut edit = Edit::new("bodycam");
    edit.clip("video", "left", "v1", (0, 300), json!({"media":"m1"}))
        .clip(
            "video",
            "right",
            "v1",
            (300, 300),
            json!({"media":"m1","source_in":60.0}),
        )
        .clip("solid", "fx", "v3", (295, 10), json!({"name":"Light leak"}))
        .media(
            "keys",
            "audio",
            "Writing on keyboard Sound Effect [Typing].m4a",
            18.0,
            json!({"markers":[{"name":"hit","time":5.0}]}),
        )
        .clip(
            "audio",
            "typing",
            "a2",
            (305, 45),
            json!({"media":"keys","source_in":2.5}),
        );
    assert!(edit.kinds("transition_sound_glitch").is_empty());
    // Nor does it stand in for the swoosh that isn't there.
    assert_eq!(of(&edit.kinds("silent_transition"), "at"), [300]);
    edit.media(
        "swoosh",
        "audio",
        "Swoosh Transition 28.wav",
        0.8,
        json!({"markers":[{"name":"hit","time":0.4}]}),
    )
    .clip("audio", "sound", "a1", (288, 24), json!({"media":"swoosh"}));
    assert!(edit.kinds("silent_transition").is_empty());
    assert!(edit.kinds("transition_sound_glitch").is_empty());
    // The swoosh's own hit cut off is still told.
    edit.set("sound", json!({"duration":6}));
    assert_eq!(of(&edit.kinds("transition_sound_glitch"), "at"), [300]);
}

/// #310: captions drawn over the whole edit hid the cut under them from the check.
#[test]
fn a_cut_under_a_see_through_graphic_is_a_cut() {
    let mut edit = Edit::new("bodycam");
    edit.clip("video", "left", "v1", (0, 300), json!({"media":"m1"}))
        .clip(
            "video",
            "right",
            "v1",
            (300, 300),
            json!({"media":"m1","source_in":60.0}),
        )
        .clip("solid", "fx", "v3", (295, 10), json!({"name":"Light leak"}))
        .media(
            "words",
            "video",
            "intro-captions.mov",
            20.0,
            json!({"effect":"intro-captions"}),
        )
        .clip(
            "video",
            "captions",
            "v2",
            (0, 600),
            json!({"media":"words"}),
        );
    assert!(edit.kinds("transition_without_cut").is_empty());
    edit.set("right", json!({"source_in":10.0}));
    assert_eq!(of(&edit.kinds("transition_without_cut"), "at"), [300]);
    // A card coming in on it is a change of picture too, over shots too small to fill the frame.
    for shot in ["left", "right"] {
        edit.set(
            shot,
            json!({"transform":{"x":0.0,"y":0.0,"scale":0.8,"rotation":0.0}}),
        );
    }
    edit.set("captions", json!({"start":300,"duration":300}));
    assert!(edit.kinds("transition_without_cut").is_empty());
}
