//! Subtitles as the team sees them, on footage whose words are already heard (no network, no paid call): footage with
//! subtitles of its own burned in, the person's fixes kept, lines under faces, who says what.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice
)]

mod common;

use std::path::PathBuf;

use axum::http::StatusCode;
use common::{Client, Home};
use edit_core::{ClipContent, Project};
use edit_server::burned_subtitles::{self, Burned};
use edit_server::transcribe::{Transcript, Word};
use serde_json::{json, Value};

/// Lines said every 4 s from 2 s: [second, words].
const SAID: [(f64, &str); 9] = [
    (2.0, "That house is horrible."),
    (6.0, "Get out of the car now."),
    (10.0, "I did not do anything wrong"),
    (14.0, "Put your hands behind your back"),
    (18.0, "Where were you last night"),
    (22.0, "He told me to wait here"),
    (26.0, "You are under arrest today"),
    (30.0, "Can I call my mother please"),
    (34.0, "Watch your head getting in"),
];

/// Each line's words spread over its first two seconds, said by `voice`.
fn words(lines: &[(f64, &str)], voice: &str) -> Vec<Word> {
    lines
        .iter()
        .flat_map(|(at, line)| {
            let parts: Vec<&str> = line.split(' ').collect();
            let each = 2.0 / parts.len() as f64;
            parts
                .into_iter()
                .enumerate()
                .map(|(index, text)| {
                    let start = at + index as f64 * each;
                    Word {
                        speaker: Some(voice.to_owned()),
                        ..Word::new(text, start, start + each - 0.05)
                    }
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

fn transcript(words: Vec<Word>, people: &[(&str, &str, &str, &str)]) -> Transcript {
    let mut out = Transcript {
        model: "scribe_v2".into(),
        language: Some("eng".into()),
        words,
        voices: Some(edit_server::voices::MODEL.into()),
        ..Transcript::default()
    };
    for (voice, name, role, color) in people {
        out.speakers.insert((*voice).into(), (*name).into());
        out.roles.insert((*voice).into(), (*role).into());
        out.colors.insert((*voice).into(), (*color).into());
    }
    out
}

const OFFICER: (&str, &str, &str, &str) = ("speaker_0", "Officer", "officer", "#00e5c7");

struct Edit {
    client: Client,
    id: String,
    path: PathBuf,
    _home: Home,
}

/// A project with one 40 s file (1920×1080) on the timeline, picture and sound, its words heard.
async fn footage(heard: Transcript) -> Edit {
    // The engine keeps its first cache directory for the process. A sibling test finishing and
    // dropping its home must not delete the face samples while a subtitle is being placed.
    edit_engine::util::use_cache_dir(
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("subtitled-cache"),
    );
    let home = Home::new();
    let client = Client::open(&home);
    let id = client.new_project("Subtitled").await;
    let path = home.path().join("comp.mp4");
    std::fs::write(&path, "").unwrap();
    let file = client.app.media.paths(&path.to_string_lossy()).transcript;
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, heard.serialize()).unwrap();
    let media = json!({"id": "m", "name": "compilation", "path": path, "kind": "video", "duration": 40.0, "width": 1920, "height": 1080, "fps": 30.0, "has_audio": true});
    client
        .app
        .store
        .update(&id, "test", |project| {
            project.media = vec![serde_json::from_value(media).map_err(|error| error.to_string())?];
            let track = |kind| {
                project
                    .tracks
                    .iter()
                    .find(|track| track.kind == kind)
                    .map(|track| track.id.clone())
            };
            let video = track(edit_core::TrackKind::Video);
            let audio = track(edit_core::TrackKind::Audio);
            for clip in [
                json!({"id": "f", "track": video, "start": 0, "duration": 1200, "type": "video", "media": "m", "link": "l1"}),
                json!({"id": "a", "track": audio, "start": 0, "duration": 1200, "type": "audio", "media": "m", "link": "l1"}),
            ] {
                project.clips.push(serde_json::from_value(clip).map_err(|error| error.to_string())?);
            }
            Ok(())
        })
        .unwrap();
    Edit {
        client,
        id,
        path,
        _home: home,
    }
}

impl Edit {
    async fn tool(&self, name: &str, args: Value) -> (bool, String) {
        let answer = self
            .client
            .post(
                &format!("/mcp?project={}&by=edit", self.id),
                json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}}),
            )
            .await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
        let result = answer.json()["result"].clone();
        let said = result["content"][0]["text"].as_str().unwrap_or_default();
        (result["isError"] == json!(true), said.to_owned())
    }

    async fn ok(&self, name: &str, args: Value) -> String {
        let (failed, said) = self.tool(name, args).await;
        assert!(!failed, "{name} failed: {said}");
        said
    }

    /// The JSON a subtitle run answered.
    async fn run(&self, name: &str, args: Value) -> Value {
        let said = self.ok(name, args).await;
        serde_json::from_str(&said[said.find('{').unwrap()..]).unwrap()
    }

    fn project(&self) -> std::sync::Arc<Project> {
        self.client.app.store.get(&self.id).unwrap().project
    }

    /// Each subtitle: its start (seconds), end and words, in order.
    fn subtitles(&self) -> Vec<(f64, f64, String)> {
        let project = self.project();
        let mut out: Vec<(f64, f64, String)> = project
            .clips
            .iter()
            .filter(|clip| {
                clip.name
                    .as_deref()
                    .is_some_and(|name| name.starts_with("Subtitle"))
            })
            .filter_map(|clip| match &clip.content {
                ClipContent::Text { text, .. } => Some((
                    clip.start as f64 / 30.0,
                    clip.end() as f64 / 30.0,
                    text.clone(),
                )),
                _ => None,
            })
            .collect();
        out.sort_by(|a, b| a.0.total_cmp(&b.0));
        out
    }
}

fn burned() -> Burned {
    Burned {
        spans: vec![(0.0, 23.0)],
        band: [0.29, 0.84, 0.71, 0.91],
        lines: vec![
            "That house is horrible.".into(),
            "Get out of the car now.".into(),
        ],
        heard: Some(1.0),
    }
}

#[tokio::test]
async fn ours_are_left_off_footage_with_its_own_subtitles_and_laying_one_over_theirs_is_refused() {
    let edit = footage(transcript(words(&SAID, "speaker_0"), &[OFFICER])).await;
    burned_subtitles::know(&edit.path.to_string_lossy(), Some(burned()));
    let context = edit.run("get_edit_context", json!({})).await;
    assert!(
        context["media"][0].as_str().unwrap().contains("· burned-in subtitles at 0–23s of it, 84–91% down, 29–71% across (\"That house is horrible.\", \"Get out of the car now.\")"),
        "{}",
        context["media"][0]
    );
    assert_eq!(
        context["burned_subtitles"]["shown"],
        json!([{"media": "compilation", "clip": "f", "seconds": "0.0–23.0"}])
    );
    let left = edit.run("add_subtitles", json!({"start": 0})).await;
    assert_eq!(left["left_to_the_burned_in_subtitles"], json!(5), "{left}");
    assert_eq!(edit.subtitles().len(), 4, "{:?}", edit.subtitles());
    assert!(edit.subtitles().iter().all(|(start, ..)| *start >= 21.9));
    // One of ours laid over theirs by hand is refused in a line.
    let track = edit
        .project()
        .tracks
        .iter()
        .find(|track| track.subtitles)
        .unwrap()
        .id
        .clone();
    let (failed, said) = edit
        .tool("add_clip", json!({"clip": {"type": "text", "track": track, "start": 60, "duration": 60, "name": "Subtitle · Officer", "text": "That house is horrible."}}))
        .await;
    assert!(failed, "{said}");
    assert!(
        said.contains("The footage already has subtitles burned in there (\"compilation\" at 0–23s on the timeline), so ours stay off it."),
        "{said}"
    );
    // Covered: theirs blurred, stuck to the clip, and ours on it.
    let covered = edit
        .run("add_subtitles", json!({"start": 0, "burned_in": "cover"}))
        .await;
    assert_eq!(
        covered["burned_in_subtitles_covered"],
        json!(1),
        "{covered}"
    );
    assert_eq!(edit.subtitles().len(), 9);
    let covers = |project: &Project| {
        project
            .clips
            .iter()
            .filter(|clip| clip.name.as_deref() == Some("Burned-in cover · f"))
            .map(|clip| (clip.start, clip.duration))
            .collect::<Vec<_>>()
    };
    assert_eq!(covers(&edit.project()), vec![(0, 690)]);
    // Covered, they no longer clash: nothing said, and a re-run keeps ours and one cover.
    let context = edit.run("get_edit_context", json!({})).await;
    assert!(context.get("burned_subtitles").is_none());
    edit.run("add_subtitles", json!({"start": 0})).await;
    assert_eq!(edit.subtitles().len(), 9);
    assert_eq!(covers(&edit.project()).len(), 1);
    // repack_subtitles the same.
    edit.client
        .app
        .store
        .update(&edit.id, "test", |project| {
            project.clips.retain(|clip| {
                !clip
                    .name
                    .as_deref()
                    .is_some_and(|name| name.starts_with("Burned-in"))
            });
            Ok(())
        })
        .unwrap();
    let repacked = edit.run("repack_subtitles", json!({"faces": false})).await;
    assert_eq!(
        repacked["left_to_the_burned_in_subtitles"],
        json!(5),
        "{repacked}"
    );
    let repacked = edit
        .run(
            "repack_subtitles",
            json!({"faces": false, "burned_in": "cover"}),
        )
        .await;
    assert_eq!(
        repacked["burned_in_subtitles_covered"],
        json!(1),
        "{repacked}"
    );
    let (failed, said) = edit
        .tool("add_subtitles", json!({"burned_in": "hide"}))
        .await;
    assert!(
        failed && said.contains("burned_in is \"leave_off\""),
        "{said}"
    );
}

/// The finder on real footage, through the text reader this computer has.
#[tokio::test]
async fn subtitles_burned_into_real_footage_are_found_and_a_credit_is_not() {
    if common::ffmpeg().is_none() {
        return;
    }
    let edit = footage(transcript(words(&SAID, "speaker_0"), &[OFFICER])).await;
    let font = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../edit-render/fonts/Arimo-Bold.ttf"
    );
    let draw = |text: &str, from: f64, to: f64| {
        format!("drawtext=fontfile={font}:text='{text}':x=(w-text_w)/2:y=h*0.84:fontsize=24:fontcolor=white:borderw=2:bordercolor=black:enable='between(t,{from},{to})'")
    };
    let make = |name: &str, filters: Vec<String>, seconds: u32| {
        let path = edit.path.with_file_name(name);
        let made = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg(format!("testsrc2=size=640x360:rate=30:duration={seconds}"))
            .args([
                "-vf",
                &filters.join(","),
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&path)
            .status()
            .is_ok_and(|status| status.success());
        made.then_some(path)
    };
    let subtitled = make(
        "subtitled.mp4",
        SAID.iter()
            .map(|(at, words)| draw(words, *at, at + 3.9))
            .collect(),
        40,
    );
    let credited = make(
        "credit.mp4",
        vec![draw("Produced by Northside Studio", 0.0, 20.0)],
        20,
    );
    // An FFmpeg built without drawtext can't make them.
    let (Some(subtitled), Some(credited)) = (subtitled, credited) else {
        return;
    };
    let media = |path: &PathBuf, seconds: f64| -> edit_core::Media {
        serde_json::from_value(json!({"id": "x", "name": "x", "path": path, "kind": "video", "duration": seconds, "width": 640, "height": 360, "fps": 30.0})).unwrap()
    };
    let both = [media(&subtitled, 40.0), media(&credited, 20.0)];
    let left =
        burned_subtitles::ready(&edit.client.app, &both, std::time::Duration::from_secs(240)).await;
    assert!(left.is_empty(), "{left:?}");
    let found = burned_subtitles::of(&both[0])
        .unwrap()
        .expect("its subtitles are found");
    assert_eq!(found.spans.len(), 1, "{found:?}");
    assert!(
        found.spans[0].0 <= 3.0 && found.spans[0].1 >= 36.0,
        "{found:?}"
    );
    assert!(found.band[1] > 0.75 && found.band[3] < 0.97, "{found:?}");
    assert!(found.band[0] > 0.1 && found.band[2] < 0.9, "{found:?}");
    assert_eq!(burned_subtitles::of(&both[1]), Some(None));
}

/// The officer's line and the mother's, as the old tests have them.
fn two_people() -> Transcript {
    let word = |text: &str, start: f64, end: f64, voice: &str| Word {
        speaker: Some(voice.into()),
        ..Word::new(text, start, end)
    };
    transcript(
        vec![
            word("Stop", 1.0, 1.3, "speaker_0"),
            word("fucking", 1.35, 1.7, "speaker_0"),
            word("moving.", 1.75, 2.0, "speaker_0"),
            word("Okay.", 3.0, 3.3, "speaker_1"),
        ],
        &[
            OFFICER,
            ("speaker_1", "Jane (Mother)", "witness", "#e57e00"),
        ],
    )
}

impl Edit {
    /// The person's own save from the editor.
    fn by_hand(&self, change: impl FnOnce(&mut Project)) {
        self.client
            .app
            .store
            .update(&self.id, "ui-1", |project| {
                change(project);
                Ok(())
            })
            .unwrap();
    }

    fn texts(&self) -> Vec<String> {
        self.subtitles()
            .into_iter()
            .map(|(_, _, text)| text)
            .collect()
    }
}

/// The text of a text clip, to change.
fn text_mut(clip: &mut edit_core::Clip) -> Option<(&mut String, &mut edit_core::TextStyle)> {
    match &mut clip.content {
        ClipContent::Text { text, style, .. } => Some((text, style)),
        _ => None,
    }
}

const STARRED: &str = "Stop f****** moving.";

#[tokio::test]
async fn a_line_deleted_or_held_longer_by_hand_stays_that_way_whichever_tool_runs_again() {
    for tool in ["repack_subtitles", "add_subtitles"] {
        let edit = footage(two_people()).await;
        let args = || json!({"start": 0, "faces": false});
        edit.run(tool, args()).await;
        assert_eq!(edit.texts(), [STARRED, "Okay."]);
        let (start, end, _) = edit.subtitles()[0].clone();
        let longer = end + 0.4;
        edit.by_hand(|project| {
            project.clips.retain(
                |clip| !matches!(&clip.content, ClipContent::Text { text, .. } if text == "Okay."),
            );
        });
        edit.by_hand(|project| {
            for clip in &mut project.clips {
                if matches!(clip.content, ClipContent::Text { .. }) {
                    clip.duration = ((longer - start) * 30.0).round() as i64;
                }
            }
        });
        for _ in 0..2 {
            let summary = edit.run(tool, args()).await;
            assert_eq!(edit.texts(), [STARRED], "{tool}");
            assert!((edit.subtitles()[0].1 - longer).abs() < 0.02, "{tool}");
            assert_eq!(
                (
                    &summary["deleted_by_hand_left_out"],
                    &summary["holds_lengthened_by_hand_kept"]
                ),
                (&json!(1), &json!(1)),
                "{tool}: {summary}"
            );
        }
        // Nor does missing_only bring it back, nor the other tool.
        edit.run("add_subtitles", json!({"start": 0, "missing_only": true}))
            .await;
        edit.run("repack_subtitles", json!({"faces": false})).await;
        assert_eq!(edit.texts(), [STARRED], "{tool}");
        // Put back by hand, it's shown again on the next run.
        edit.by_hand(|project| {
            let mut back = project
                .clips
                .iter()
                .find(|clip| matches!(clip.content, ClipContent::Text { .. }))
                .unwrap()
                .clone();
            back.id = "back".into();
            (back.start, back.duration) = (94, 24);
            if let Some((text, _)) = text_mut(&mut back) {
                *text = "Okay.".into();
            }
            for clip in &mut project.clips {
                if matches!(clip.content, ClipContent::Text { .. }) {
                    clip.duration = clip.duration.min(94 - clip.start);
                }
            }
            project.clips.push(back);
        });
        edit.run(tool, args()).await;
        assert_eq!(edit.texts(), [STARRED, "Okay."], "{tool}");
    }
}

#[tokio::test]
async fn corrected_words_and_an_asked_for_font_survive_and_follow_the_speech_when_its_recut() {
    let edit = footage(two_people()).await;
    edit.run("add_subtitles", json!({"start": 0})).await;
    edit.by_hand(|project| {
        for clip in &mut project.clips {
            if let Some((text, style)) = text_mut(clip).filter(|(text, _)| *text == STARRED) {
                *text = "Stop moving now.".into();
                style.font = "Gabarito".into();
                style.weight = 700;
            }
        }
    });
    for tool in ["add_subtitles", "repack_subtitles"] {
        let summary = edit.run(tool, json!({"start": 0, "faces": false})).await;
        assert_eq!(summary["text_corrections_kept"], json!(1), "{summary}");
        let project = edit.project();
        let font = project.clips.iter().find_map(|clip| match &clip.content {
            ClipContent::Text { text, style, .. } if text == "Stop moving now." => {
                Some((style.font.clone(), style.weight))
            }
            _ => None,
        });
        assert_eq!(font, Some(("Gabarito".into(), 700)), "{tool}");
    }
    // The same speech three seconds later.
    edit.by_hand(|project| {
        for clip in &mut project.clips {
            if !matches!(clip.content, ClipContent::Text { .. }) {
                clip.start += 90;
            }
        }
    });
    edit.run("repack_subtitles", json!({"faces": false})).await;
    let moved = edit
        .subtitles()
        .into_iter()
        .find(|(_, _, text)| text == "Stop moving now.");
    assert!(moved.is_some_and(|(start, ..)| start >= 3.9));
    // Other speech where the correction was first made never gets its words.
    let other = edit.path.with_file_name("other.mp4");
    std::fs::write(&other, "").unwrap();
    let file = edit
        .client
        .app
        .media
        .paths(&other.to_string_lossy())
        .transcript;
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let said = transcript(words(&[(1.0, "Hello there.")], "speaker_0"), &[OFFICER]);
    std::fs::write(&file, said.serialize()).unwrap();
    edit.by_hand(|project| {
        let mut media = project.media[0].clone();
        media.id = "n".into();
        media.path = other.to_string_lossy().into_owned();
        project.media = vec![media];
        for clip in &mut project.clips {
            if let ClipContent::Video { media, .. } | ClipContent::Audio { media, .. } =
                &mut clip.content
            {
                *media = "n".into();
                clip.start = 0;
            }
        }
    });
    edit.run("repack_subtitles", json!({"faces": false})).await;
    assert_eq!(edit.texts(), ["Hello there."]);
}

#[tokio::test]
async fn a_rebuild_lists_the_lines_it_reworded_or_deleted_and_nothing_when_no_text_changed() {
    for tool in ["repack_subtitles", "add_subtitles"] {
        let edit = footage(two_people()).await;
        let track = edit
            .client
            .app
            .store
            .update(&edit.id, "test", |project| {
                let track = edit_server::subtitles::subtitles_track(project);
                for (id, start, text) in [
                    ("reworded", 30, "Stop fucking moving."),
                    ("deleted", 500, "No one said this."),
                ] {
                    project.clips.push(serde_json::from_value(json!({"id": id, "track": track, "start": start, "duration": 60, "type": "text", "name": "Subtitle · Officer", "text": text})).unwrap());
                }
                Ok(track)
            });
        assert!(track.is_ok());
        let args = || json!({"start": 0, "faces": false});
        let summary = edit.run(tool, args()).await;
        assert_eq!(
            summary["lines_changed"],
            json!({"count": 2, "lines": [
                {"clip": "reworded", "start": 30, "before": "Stop fucking moving.", "after": STARRED},
                {"clip": "deleted", "start": 500, "before": "No one said this.", "after": null},
            ]}),
            "{tool}"
        );
        let again = edit.run(tool, args()).await;
        assert!(again.get("lines_changed").is_none(), "{tool}: {again}");
    }
}

#[tokio::test]
async fn missing_only_fills_the_gaps_and_changes_nothing_already_there() {
    let edit = footage(two_people()).await;
    edit.run("add_subtitles", json!({"start": 0, "end": 2.8}))
        .await;
    assert_eq!(edit.texts().len(), 1);
    edit.client
        .app
        .store
        .update(&edit.id, "test", |project| {
            for clip in &mut project.clips {
                match &mut clip.content {
                    ClipContent::Text {
                        text, transform, ..
                    } => {
                        *text = "A deliberately corrected line.".into();
                        transform.y = -180.0;
                    }
                    ClipContent::Audio { mutes, .. } => {
                        *mutes = vec![edit_core::Mute { from: 8.0, to: 8.5 }];
                    }
                    _ => {}
                }
            }
            Ok(())
        })
        .unwrap();
    let before = edit.project();
    for _ in 0..2 {
        let summary = edit
            .run("add_subtitles", json!({"start": 0, "missing_only": true}))
            .await;
        assert_eq!(summary["missing_only"], json!(true));
        let after = edit.project();
        for clip in &before.clips {
            assert_eq!(after.clip(&clip.id), Some(clip));
        }
        assert_eq!(edit.texts(), ["A deliberately corrected line.", "Okay."]);
    }
}

#[tokio::test]
async fn one_line_relabelled_on_its_own_keeps_its_label_and_a_run_from_mid_line_makes_it_again_whole(
) {
    let edit = footage(transcript(
        words(
            &[
                (1.0, "Stop moving."),
                (6.0, "Get down."),
                (12.0, "Hands up."),
            ],
            "speaker_0",
        ),
        &[OFFICER],
    ))
    .await;
    edit.run("add_subtitles", json!({"start": 0})).await;
    edit.by_hand(|project| {
        for clip in &mut project.clips {
            if let Some((_, style)) = text_mut(clip).filter(|(text, _)| *text == "Get down.") {
                let label = style.label.as_mut().unwrap();
                label.text = "Female Sergeant:".into();
                label.color = edit_core::Rgba([1.0, 0.4, 0.8, 1.0]);
                // Someone else's now: a person's own lines are always in their colour.
                clip.person = None;
            }
        }
    });
    edit.run("add_subtitles", json!({"start": 1.5})).await;
    let project = edit.project();
    let mut labels: Vec<(i64, String, String)> = project
        .clips
        .iter()
        .filter_map(|clip| match &clip.content {
            ClipContent::Text { text, style, .. } => {
                Some((clip.start, text.clone(), style.label.as_ref()?.text.clone()))
            }
            _ => None,
        })
        .collect();
    labels.sort();
    let labels: Vec<(&str, &str)> = labels
        .iter()
        .map(|(_, text, label)| (text.as_str(), label.as_str()))
        .collect();
    assert_eq!(
        labels,
        [
            ("Stop moving.", "Officer:"),
            ("Get down.", "Female Sergeant:"),
            ("Hands up.", "Officer:")
        ]
    );
}

/// Two people questioned in a room, a line each every four seconds.
fn interview() -> Transcript {
    let mut said = Vec::new();
    for (n, (at, line)) in SAID.iter().enumerate() {
        let voice = if n % 2 == 0 { "speaker_0" } else { "speaker_1" };
        said.extend(words(&[(*at, line)], voice));
    }
    transcript(
        said,
        &[OFFICER, ("speaker_1", "Perez", "suspect", "#e57e00")],
    )
}

/// The question that comes before the faces', answered here with nothing to move.
const SPILLED: &str = "Claude opus putting spilled words back";

impl Edit {
    /// Real footage in place of the empty file.
    fn filmed(&self) -> bool {
        let made = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("color=c=gray:size=640x360:rate=10:duration=40")
            .args(["-c:v", "libx264", "-pix_fmt", "yuv420p"])
            .arg(&self.path)
            .status();
        // Its transcript is kept under the file as it is now.
        let heard = interview().serialize();
        let file = self
            .client
            .app
            .media
            .paths(&self.path.to_string_lossy())
            .transcript;
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, heard).unwrap();
        made.is_ok_and(|status| status.success())
    }

    /// Each subtitle's speaker, second and centre, in order.
    fn places(&self) -> Vec<(String, f64, f32, f32)> {
        let project = self.project();
        let mut clips: Vec<_> = project
            .clips
            .iter()
            .filter_map(|clip| match &clip.content {
                ClipContent::Text { transform, .. } => Some((
                    clip.name.clone()?,
                    clip.start as f64 / 30.0,
                    transform.x,
                    transform.y,
                )),
                _ => None,
            })
            .collect();
        clips.sort_by(|a, b| a.1.total_cmp(&b.1));
        clips
    }
}

#[tokio::test]
async fn an_interrogations_lines_sit_under_their_speakers_faces_and_the_seats_are_kept() {
    if common::ffmpeg().is_none() {
        return;
    }
    let edit = footage(interview()).await;
    assert!(edit.filmed());
    edit.client
        .app
        .asks
        .stand_in(std::sync::Arc::new(|question| {
            if question.label == SPILLED {
                return Ok(json!({"cuts": []}).to_string());
            }
            assert_eq!(question.label, "Claude opus placing the speakers");
            // Contact sheets of the stretch, then the still.
            assert!(question.images.len() >= 3);
            assert!(question.prompt.contains("- Officer\n- Perez"));
            Ok(json!({"people": [
                {"name": "Officer", "face": [200, 150, 400, 250]},
                {"name": "Perez", "face": [200, 700, 400, 800]},
            ]})
            .to_string())
        }));
    let summary = edit.run("repack_subtitles", json!({"overlap": true})).await;
    let places = edit.places();
    assert!(places.len() >= SAID.len(), "{places:?}");
    for (who, _, x, y) in &places {
        assert_eq!(*x > 0.0, who.ends_with("Perez"), "{places:?}");
        assert!(*y < 200.0, "{places:?}");
    }
    assert!(
        summary["speakers"][0].get("not_under_face").is_none(),
        "{summary}"
    );
    // Known from then on.
    edit.run("repack_subtitles", json!({"overlap": true})).await;
    let asked = edit.client.app.asks.asked();
    assert_eq!(
        asked.iter().filter(|asked| asked.label != SPILLED).count(),
        1
    );
    // With faces off, bottom middle.
    edit.run("repack_subtitles", json!({"overlap": true, "faces": false}))
        .await;
    assert!(edit
        .places()
        .iter()
        .all(|(_, _, x, y)| *x == 0.0 && (*y - 432.0).abs() < 1.0));
}

/// The faces "found" in the footage: the same ones at every half second.
fn faces_found(edit: &Edit, faces: &[[f32; 4]]) {
    let samples: std::collections::BTreeMap<String, Vec<[f32; 4]>> = (0..=90)
        .map(|index| (index.to_string(), faces.to_vec()))
        .collect();
    let dir = edit_engine::util::media_cache(&edit.path).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("faces-v1.json");
    std::fs::write(file, json!({"samples": samples}).to_string()).unwrap();
}

#[tokio::test]
async fn a_stretch_questioned_on_a_moving_camera_goes_under_the_face_and_the_rest_stays_bottom_middle(
) {
    if common::ffmpeg().is_none() {
        return;
    }
    let edit = footage(interview()).await;
    assert!(edit.filmed());
    faces_found(&edit, &[[0.70, 0.2, 0.80, 0.4]]);
    edit.client
        .app
        .asks
        .stand_in(std::sync::Arc::new(|question| {
            if question.label == SPILLED {
                return Ok(json!({"cuts": []}).to_string());
            }
            assert_eq!(question.label, "Claude opus following the speakers");
            let people = json!([{"name": "Perez", "face": [190, 690, 410, 810]}]);
            let stills: Vec<Value> = (0..question.images.len())
                .map(|still| json!({"still": still, "people": people}))
                .collect();
            Ok(json!({ "stills": stills }).to_string())
        }));
    let summary = edit
        .run(
            "repack_subtitles",
            json!({"interrogation": [[20, 40]], "burned_in": "leave_off"}),
        )
        .await;
    let stretch = &summary["interrogation"][0];
    assert_eq!(
        (&stretch["start"], &stretch["end"]),
        (&json!("20.00"), &json!("40.00"))
    );
    for (who, at, x, _) in edit.places() {
        let under = at >= 20.0 && who.ends_with("Perez");
        assert_eq!(x > 0.0, under, "{who} at {at}: {x}");
    }
    // The camera's wearer is named as the one whose lines aren't under a face.
    assert_eq!(stretch["speakers"][0]["name"], json!("Officer"));
    assert!(stretch["speakers"][0]["not_under_face"].is_number());
}

#[tokio::test]
async fn place_subtitles_moves_a_subtitled_videos_lines_off_faces_and_locks_an_edits() {
    let edit = footage(interview()).await;
    edit.run("add_subtitles", json!({"start": 0})).await;
    // A face low in the middle of the picture throughout; one line moved by hand.
    faces_found(&edit, &[[0.45, 0.75, 0.55, 0.95]]);
    edit.by_hand(|project| {
        let first = project
            .clips
            .iter_mut()
            .find(|clip| matches!(clip.content, ClipContent::Text { .. }));
        if let Some(ClipContent::Text { transform, .. }) = first.map(|clip| &mut clip.content) {
            transform.y = -300.0;
        }
    });
    let report: Value = serde_json::from_str(&edit.ok("place_subtitles", json!({})).await).unwrap();
    assert_eq!(report["moved_by_hand_left_alone"], json!(1), "{report}");
    assert_eq!(report["moved"], report["subtitles"], "{report}");
    assert_eq!(report["footage_not_analysed"], json!([]));
    let places = edit.places();
    assert!(
        places
            .iter()
            .skip(1)
            .all(|(_, _, x, y)| *x != 0.0 || *y < 0.0),
        "{places:?}"
    );
    // An edit's (with a script) are locked to the bottom middle, whatever is under them.
    edit.by_hand(|project| {
        project.script = Some(serde_json::from_value(json!({"title": "T", "blocks": []})).unwrap());
    });
    let said = edit.ok("place_subtitles", json!({})).await;
    assert!(said.contains("moved_back_to_bottom_middle"), "{said}");
    assert!(edit.places().iter().all(|(_, _, x, _)| *x == 0.0));
}

/// Words a quarter second each from `from`, said by `voice`.
fn run_on(text: &str, from: f64, voice: &str) -> Vec<Word> {
    text.split(' ')
        .enumerate()
        .map(|(index, text)| {
            let start = from + index as f64 * 0.2;
            Word {
                speaker: Some(voice.to_owned()),
                ..Word::new(text, start, start + 0.18)
            }
        })
        .collect()
}

#[tokio::test]
async fn a_word_that_spilled_across_speakers_is_put_back_and_asked_about_once() {
    let mut said = run_on(
        "That's the voice of the sergeant when investigators questioned",
        0.1,
        "reporter",
    );
    said.extend(run_on("him.", 1.95, "sergeant"));
    said.extend(run_on("I'm yelling the whole time.", 2.6, "sergeant"));
    let edit = footage(transcript(
        said,
        &[
            ("reporter", "Narrator", "narrator", "#ffffff"),
            ("sergeant", "Sergeant", "leader", "#3b82f6"),
        ],
    ))
    .await;
    edit.client.app.asks.stand_in(std::sync::Arc::new(|question| {
        if question.label != "Claude opus putting spilled words back" {
            return Err("not asked here".into());
        }
        assert!(question.prompt.contains("0 [0:00] Narrator: That's the voice"), "{}", question.prompt);
        Ok(json!({"cuts": [{"line": 0, "first": "That's the voice of the sergeant when investigators questioned him.", "second": "I'm yelling the whole time."}]}).to_string())
    }));
    let named = |edit: &Edit| {
        let project = edit.project();
        let mut out: Vec<(i64, String)> = project
            .clips
            .iter()
            .filter_map(|clip| match &clip.content {
                ClipContent::Text { text, .. } => Some((
                    clip.start,
                    format!("{}: {text}", clip.name.as_deref().unwrap_or_default()),
                )),
                _ => None,
            })
            .collect();
        out.sort();
        out.into_iter().map(|(_, text)| text).collect::<Vec<_>>()
    };
    // A subtitled video leaves the narrator out; "him." isn't the sergeant's.
    edit.ok("repack_subtitles", json!({"faces": false})).await;
    assert_eq!(
        named(&edit),
        ["Subtitle · Sergeant: I'm yelling the whole time."]
    );
    edit.ok("add_subtitles", json!({})).await;
    assert_eq!(
        named(&edit),
        ["Subtitle · Sergeant: I'm yelling the whole time."]
    );
    // A full edit (a voice-over of its own) shows the narrator's, with the word that's theirs.
    edit.client
        .app
        .store
        .update(&edit.id, "test", |project| {
            if let Some(sound) = project.clips.iter_mut().find(|clip| clip.id == "a") {
                sound.name = Some("Voice-over".into());
            }
            Ok(())
        })
        .unwrap();
    edit.ok("add_subtitles", json!({})).await;
    let shown = named(&edit);
    assert!(
        shown.contains(&"Subtitle · Narrator: questioned him.".to_owned()),
        "{shown:?}"
    );
    assert!(
        shown.contains(&"Subtitle · Sergeant: I'm yelling the whole time.".to_owned()),
        "{shown:?}"
    );
    let asked = edit.client.app.asks.asked();
    let spills = asked
        .iter()
        .filter(|question| question.label.contains("spilled"));
    assert_eq!(spills.count(), 1, "the answer is kept");
}

#[tokio::test]
async fn one_colour_per_person_and_a_relabel_never_merges_two_people_unasked() {
    let mut said = words(&[SAID[0], SAID[2]], "speaker_0");
    said.extend(words(&[SAID[1]], "speaker_1"));
    said.extend(words(&[SAID[3]], "speaker_2"));
    said.sort_by(|a, b| a.start.total_cmp(&b.start));
    let edit = footage(transcript(
        said,
        &[
            ("speaker_0", "Perez (Suspect)", "suspect", "#ffff00"),
            ("speaker_1", "Hale (Officer)", "officer", "#00e5c7"),
            ("speaker_2", "Voss (Officer)", "officer", "#00e5c7"),
        ],
    ))
    .await;
    let summary = edit.run("add_subtitles", json!({})).await;
    let people = summary["people"].as_array().unwrap();
    assert_eq!(people.len(), 3, "{summary}");
    let colours = |edit: &Edit| {
        let project = edit.project();
        let cast = project.people.iter();
        cast.map(|one| (one.label.clone(), one.color.clone()))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let cast = colours(&edit);
    assert_eq!(cast["Perez:"], "#ffff00");
    assert_ne!(
        cast["Hale:"], cast["Voss:"],
        "two officers talking together are told apart"
    );
    let context = edit.run("get_edit_context", json!({})).await;
    assert_eq!(
        context["speaker_line_counts"]["Perez:"],
        "2 lines #ffff00 (from Perez (Suspect))"
    );
    // One officer's label on the other's lines: refused, unless they're said to be one.
    let relabel = |merge: bool| json!({"label": "Voss:", "patch": {"style": {"label": {"text": "Hale:"}}}, "merge": merge});
    let (failed, said) = edit.tool("update_clips", relabel(false)).await;
    assert!(
        failed && said.contains("relabel would merge Voss: into Hale:; nothing changed."),
        "{said}"
    );
    let said = edit.ok("update_clips", relabel(true)).await;
    assert!(
        said.contains("people (each in their role's colour, or the one picked for them, everywhere; two share one only when their lines are never within 2 minutes of each other"),
        "{said}"
    );
    assert_eq!(colours(&edit).len(), 2);
    // A role given recolours all of theirs; a colour by hand goes back to the role's.
    edit.ok(
        "update_clips",
        json!({"person": "Perez", "role": "witness"}),
    )
    .await;
    assert_eq!(colours(&edit)["Perez:"], "#e57e00");
    let said = edit
        .ok(
            "update_clips",
            json!({"person": "Perez", "patch": {"style": {"label": {"color": [1, 1, 1, 1]}}}}),
        )
        .await;
    assert!(
        said.contains("A colour set by hand that isn't the person's role's goes back to it"),
        "{said}"
    );
    assert_eq!(colours(&edit)["Perez:"], "#e57e00");
    // A quote an edit plan lays takes its person's colour.
    let revision = edit.client.app.store.get(&edit.id).unwrap().rev;
    let track = edit.project().tracks[0].id.clone();
    edit.ok(
        "apply_edit_plan",
        json!({"base_rev": revision, "operations": [{"op": "add", "clip": {"type": "text", "track": track, "start": 1200, "duration": 60, "name": "Quote · Perez", "text": "I did not", "style": {"size": 60, "weight": 700, "color": [1, 1, 1, 1]}}}]}),
    )
    .await;
    let project = edit.project();
    let quote = project
        .clips
        .iter()
        .find(|clip| clip.name.as_deref() == Some("Quote · Perez"));
    let Some(ClipContent::Text { style, .. }) = quote.map(|clip| &clip.content) else {
        panic!("no quote");
    };
    assert_eq!(edit_server::captions_core::hex_of(style.color), "#e57e00");
}

#[tokio::test]
async fn a_files_bodycams_are_read_off_its_keyframes_every_sheet_in_its_place() {
    if common::ffmpeg().is_none() {
        return;
    }
    let edit = footage(transcript(Vec::new(), &[])).await;
    let long = edit.path.with_file_name("two-sheets.mp4");
    let made = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-f", "lavfi", "-i"])
        .arg("testsrc=size=160x120:rate=2:duration=700")
        .args(["-c:v", "libx264", "-g", "8", "-preset", "ultrafast"])
        .arg(&long)
        .status();
    assert!(made.unwrap().success());
    edit.client
        .app
        .asks
        .stand_in(std::sync::Arc::new(|question| {
            assert_eq!(question.label, "Claude opus reading the bodycams' IDs");
            assert_eq!(question.images.len(), 1);
            // The first sheet shows one camera, the second another.
            let whole = question.prompt.contains("has 120 tiles");
            let (count, id) = if whole {
                (120, "D01A45518")
            } else {
                (21, "D01A2379M")
            };
            let tiles: Vec<Value> = (0..count).map(|n| json!({"n": n, "id": id})).collect();
            Ok(json!({ "tiles": tiles }).to_string())
        }));
    let reading = edit_server::cameras::read(&edit.client.app, &long.to_string_lossy()).await;
    let reading = reading.unwrap();
    assert_eq!((reading.step, reading.ids.len()), (5.0, 141));
    assert_eq!(reading.ids[119], "D01A45518");
    assert_eq!(reading.ids[120], "D01A2379M");
    assert_eq!(reading.ids[140], "D01A2379M");
}
